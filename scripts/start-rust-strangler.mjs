/**
 * Strangler Fig runtime launcher: starts Fastify on an internal loopback port
 * (running migrations, seeding, background workers, and unported routes) and
 * fronts it with the native Rust `pv-trpc` server on the public API port.
 *
 * Environment variables:
 * - `PUNTOVIVO_BIND_HOST` (default `127.0.0.1`)
 * - `PUNTOVIVO_BIND_PORT` (default `8090`, public front-door owned by `pv-trpc`)
 * - `PUNTOVIVO_FASTIFY_PORT` (default `frontDoorPort + 1`, internal upstream)
 * - `PUNTOVIVO_RS_BIN` (default `rust/target/debug/pv-trpc`)
 * - `PUNTOVIVO_FASTIFY_DEV_WATCH` (`1` to run `dev` watch mode instead of `dev:once`)
 * - `DATABASE_URL`, `PUNTOVIVO_DB_KEY`, `JWT_SECRET` (generated if unset)
 */
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { parseEnv } from 'node:util';
import { resolvePnpmInvocation } from './lib/pnpm-command.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..');

// Mirror packages/server/src/loadEnv.ts so pv-trpc sees the same .env keys as Fastify.
for (const envFile of [
  path.join(repoRoot, 'packages', 'server', '.env'),
  path.join(repoRoot, '.env'),
  path.resolve(process.cwd(), '.env'),
]) {
  if (!existsSync(envFile)) continue;
  try {
    for (const [key, value] of Object.entries(parseEnv(readFileSync(envFile, 'utf8')))) {
      const existing = process.env[key];
      if (existing === undefined || existing === '') {
        process.env[key] = value;
      }
    }
    break;
  } catch {
    // Keep booting if an optional .env file cannot be parsed.
  }
}
const isWindows = process.platform === 'win32';
const pnpmEntry = process.env.npm_execpath?.trim() || (isWindows ? 'pnpm.cmd' : 'pnpm');
const pnpmInvocation = resolvePnpmInvocation(pnpmEntry);

// `localhost` can resolve to ::1 for one process and 127.0.0.1 for the other.
const requestedHost = process.env.PUNTOVIVO_BIND_HOST?.trim() || '127.0.0.1';
const bindHost = requestedHost === 'localhost' ? '127.0.0.1' : requestedHost;
const internalLoopbackHost = bindHost === '::1' || bindHost === '[::1]' ? '::1' : '127.0.0.1';
const internalLoopbackUrlHost = internalLoopbackHost === '::1' ? '[::1]' : internalLoopbackHost;
const frontDoorPort = Number.parseInt(process.env.PUNTOVIVO_BIND_PORT ?? '8090', 10);
if (!Number.isInteger(frontDoorPort) || frontDoorPort < 1 || frontDoorPort > 65534) {
  console.error(`[rust-strangler] Invalid PUNTOVIVO_BIND_PORT: ${process.env.PUNTOVIVO_BIND_PORT}`);
  process.exit(1);
}
const fastifyPort = Number.parseInt(
  process.env.PUNTOVIVO_FASTIFY_PORT ?? String(frontDoorPort + 1),
  10
);
if (
  !Number.isInteger(fastifyPort) ||
  fastifyPort < 1 ||
  fastifyPort > 65535 ||
  fastifyPort === frontDoorPort
) {
  console.error(`[rust-strangler] Invalid PUNTOVIVO_FASTIFY_PORT: ${fastifyPort}`);
  process.exit(1);
}

const defaultBinName = isWindows ? 'pv-trpc.exe' : 'pv-trpc';
const rustBin = path.resolve(
  repoRoot,
  process.env.PUNTOVIVO_RS_BIN?.trim() || path.join('rust', 'target', 'debug', defaultBinName)
);
if (!existsSync(rustBin)) {
  console.error(
    `[rust-strangler] Missing pv-trpc binary at ${rustBin}. Build it with: cargo build --manifest-path rust/Cargo.toml --bin pv-trpc`
  );
  process.exit(1);
}

const serverDir = path.join(repoRoot, 'packages', 'server');
const rawDbPath = process.env.PUNTOVIVO_DB_PATH?.trim();
const rawDatabaseUrl = process.env.DATABASE_URL?.trim();
const dbPath = rawDbPath
  ? path.resolve(repoRoot, rawDbPath)
  : rawDatabaseUrl
    ? path.resolve(serverDir, rawDatabaseUrl)
    : path.join(serverDir, 'data', 'local.db');
const jwtSecret = process.env.JWT_SECRET?.trim() || randomBytes(32).toString('base64');
const internalPublishToken =
  process.env.PUNTOVIVO_INTERNAL_PUBLISH_TOKEN?.trim() || randomBytes(24).toString('hex');
const fastifyUpstreamUrl = `http://${internalLoopbackUrlHost}:${fastifyPort}`;
const rustPublishUrl = `http://${internalLoopbackUrlHost}:${frontDoorPort}/api/internal/realtime/publish`;
const fastifyScript = process.env.PUNTOVIVO_FASTIFY_DEV_WATCH === '1' ? 'dev' : 'dev:once';

if (!['127.0.0.1', '0.0.0.0', '::', '[::]', '::1', '[::1]'].includes(bindHost)) {
  console.warn(
    `[rust-strangler] ${bindHost} does not answer on loopback, so Fastify cannot forward realtime events. Bind 0.0.0.0 to keep them.`
  );
}

const children = [];
let shuttingDown = false;

function log(message) {
  console.log(`[rust-strangler] ${message}`);
}

async function stopChild(child) {
  if (!child || child.exitCode !== null) {
    return;
  }
  if (isWindows) {
    spawnSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' });
    return;
  }
  try {
    process.kill(-child.pid, 'SIGTERM');
  } catch (error) {
    if (error?.code !== 'ESRCH') {
      throw error;
    }
    return;
  }
  await delay(400);
  try {
    process.kill(-child.pid, 0);
    process.kill(-child.pid, 'SIGKILL');
  } catch {
    // Already exited.
  }
}

async function shutdown(exitCode = 0) {
  if (shuttingDown) {
    return;
  }
  shuttingDown = true;
  await Promise.allSettled(children.map(stopChild));
  process.exit(exitCode);
}

process.on('SIGINT', () => void shutdown(0));
process.on('SIGTERM', () => void shutdown(0));

async function waitForHealth(url, timeoutMs = 45_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (shuttingDown) {
      throw new Error('Shutting down while waiting for health');
    }
    try {
      const response = await fetch(url);
      if (response.ok) {
        return;
      }
    } catch {
      // Retry until ready.
    }
    await delay(250);
  }
  throw new Error(`Timed out waiting for ${url}`);
}

const fastifyEnv = {
  ...process.env,
  DATABASE_URL: dbPath,
  JWT_SECRET: jwtSecret,
  PUNTOVIVO_BIND_HOST: internalLoopbackHost,
  PUNTOVIVO_BIND_PORT: String(fastifyPort),
  PORT: String(fastifyPort),
  PUNTOVIVO_SSE_PUBLISH_URL: rustPublishUrl,
  PUNTOVIVO_INTERNAL_PUBLISH_TOKEN: internalPublishToken,
};

log(`Starting upstream Fastify (${fastifyScript}) on ${fastifyUpstreamUrl}`);
const fastifyChild = spawn(
  pnpmInvocation.command,
  [...pnpmInvocation.argsPrefix, '--filter', '@puntovivo/server', 'run', fastifyScript],
  {
    cwd: repoRoot,
    env: fastifyEnv,
    stdio: 'inherit',
    detached: !isWindows,
    shell: pnpmInvocation.shell,
  }
);
children.push(fastifyChild);
fastifyChild.on('exit', (code, signal) => {
  if (shuttingDown) return;
  log(`Upstream Fastify exited (${signal ?? code ?? 1})`);
  void shutdown(code ?? 1);
});

try {
  await waitForHealth(`${fastifyUpstreamUrl}/api/health`);
} catch (error) {
  console.error(`[rust-strangler] ${error instanceof Error ? error.message : String(error)}`);
  await shutdown(1);
}

const rustEnv = {
  ...process.env,
  PUNTOVIVO_RS_HOST: bindHost,
  PUNTOVIVO_RS_PORT: String(frontDoorPort),
  PUNTOVIVO_DB_PATH: dbPath,
  DATABASE_URL: dbPath,
  JWT_SECRET: jwtSecret,
  PUNTOVIVO_FASTIFY_UPSTREAM: fastifyUpstreamUrl,
  PUNTOVIVO_INTERNAL_PUBLISH_TOKEN: internalPublishToken,
};

log(
  `Starting Rust pv-trpc front-door on http://${bindHost}:${frontDoorPort} -> ${fastifyUpstreamUrl}`
);
const rustChild = spawn(rustBin, [], {
  cwd: repoRoot,
  env: rustEnv,
  stdio: 'inherit',
  detached: !isWindows,
});
children.push(rustChild);
rustChild.on('exit', (code, signal) => {
  if (shuttingDown) return;
  log(`Rust pv-trpc exited (${signal ?? code ?? 1})`);
  void shutdown(code ?? 1);
});

await new Promise(() => {});
