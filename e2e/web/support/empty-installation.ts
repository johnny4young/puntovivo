import { test as base, expect } from '@playwright/test';
import { fork, spawn, type ChildProcess } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { existsSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import net from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { describeEmptyInstallationForwardingFailure } from './empty-installation-diagnostics.js';

/** Test-owned server with no business identities; its capability never enters a public API. */
interface EmptyInstallation {
  databasePath: string;
  token: string;
  apiUrl: string;
  usingRustFrontDoor: boolean;
}

async function allocateFreeLoopbackPort(): Promise<number> {
  return await new Promise<number>((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.once('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      if (!addr || typeof addr === 'string') {
        srv.close(() => reject(new Error('Could not allocate loopback port')));
        return;
      }
      const { port } = addr;
      srv.close(err => (err ? reject(err) : resolve(port)));
    });
  });
}

async function waitForHealth(url: string, timeoutMs = 30_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const resp = await fetch(url);
      if (resp.ok) return;
    } catch {
      // Retry until ready.
    }
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${url}`);
}

export const test = base.extend<{ installation: EmptyInstallation }>({
  installation: async ({ page }, use, testInfo) => {
    const rustBinRaw = process.env.PUNTOVIVO_RS_BIN?.trim();
    const rustBin = rustBinRaw ? path.resolve(process.cwd(), rustBinRaw) : null;
    if (rustBin && !existsSync(rustBin)) {
      throw new Error(`PUNTOVIVO_RS_BIN points to a missing pv-trpc binary: ${rustBin}`);
    }
    const useRust = rustBin !== null;
    const directory = await mkdtemp(path.join(tmpdir(), 'puntovivo-ui-installation-'));
    const databasePath = path.join(directory, 'local.db');
    const sharedJwtSecret = randomBytes(32).toString('base64');
    const sharedAuditAnchor = randomBytes(32).toString('hex');
    const sharedPublishToken = randomBytes(24).toString('hex');
    const rustPort = useRust ? await allocateFreeLoopbackPort() : null;
    const webPort = process.env.PUNTOVIVO_E2E_WEB_PORT?.trim() || '5173';
    const corsOrigins = [
      'http://localhost:3000',
      'http://127.0.0.1:3000',
      'http://localhost:5173',
      'http://127.0.0.1:5173',
      `http://localhost:${webPort}`,
      `http://127.0.0.1:${webPort}`,
    ].join(',');

    const child = fork(path.resolve('e2e/shared/installation-server.mjs'), [databasePath], {
      env: {
        ...process.env,
        NODE_ENV: 'test',
        PUNTOVIVO_E2E: '1',
        JWT_SECRET: sharedJwtSecret,
        PUNTOVIVO_AUDIT_ANCHOR_KEY: sharedAuditAnchor,
        CORS_ORIGIN: corsOrigins,
        ...(useRust && rustPort
          ? {
              PUNTOVIVO_INTERNAL_PUBLISH_TOKEN: sharedPublishToken,
              PUNTOVIVO_SSE_PUBLISH_URL: `http://127.0.0.1:${rustPort}/api/internal/realtime/publish`,
            }
          : {}),
        // Match both existing E2E runners: this accelerated business journey
        // is not a load test. Production/default throttle tests stay separate.
        PUNTOVIVO_GLOBAL_RATE_LIMIT_MAX: '10000',
        PUNTOVIVO_LOG_LEVEL: 'warn',
        PUNTOVIVO_SUPPRESS_CREDENTIAL_BANNER: 'true',
      },
      // Nothing reads stdout; a pipe would fill and block the server's
      // synchronous NDJSON logger mid-journey.
      stdio: ['ignore', 'ignore', 'pipe', 'ipc'],
    });
    // Server stderr is failure evidence, but retaining its text would let a
    // Playwright assertion print credentials or request details on failure.
    let stderrBytes = 0;
    child.stderr?.on('data', chunk => {
      stderrBytes += Buffer.byteLength(chunk);
    });
    const exited = once(child, 'exit');
    let rustChild: ChildProcess | null = null;
    let rustExited: Promise<unknown[]> | null = null;
    let completed = false;
    try {
      const ready = await new Promise<{ url: string; token: string }>((resolve, reject) => {
        const timeout = setTimeout(
          () => reject(new Error('Empty installation did not start')),
          30_000
        );
        child.once('error', error => {
          clearTimeout(timeout);
          reject(error);
        });
        child.once('exit', code => {
          clearTimeout(timeout);
          reject(new Error(`Empty installation exited: ${code}`));
        });
        child.once('message', message => {
          clearTimeout(timeout);
          resolve(message as { url: string; token: string });
        });
      });

      let targetUrl = ready.url;
      if (useRust && rustBin && rustPort) {
        targetUrl = `http://127.0.0.1:${rustPort}`;
        rustChild = spawn(rustBin, [], {
          cwd: process.cwd(),
          env: {
            ...process.env,
            PUNTOVIVO_RS_HOST: '127.0.0.1',
            PUNTOVIVO_RS_PORT: String(rustPort),
            PUNTOVIVO_DB_PATH: databasePath,
            DATABASE_URL: databasePath,
            JWT_SECRET: sharedJwtSecret,
            PUNTOVIVO_AUDIT_ANCHOR_KEY: sharedAuditAnchor,
            PUNTOVIVO_FASTIFY_UPSTREAM: ready.url,
            PUNTOVIVO_INTERNAL_PUBLISH_TOKEN: sharedPublishToken,
            PUNTOVIVO_GLOBAL_RATE_LIMIT_MAX: '10000',
            CORS_ORIGIN: corsOrigins,
            RUST_LOG: 'warn',
          },
          stdio: ['ignore', 'ignore', 'pipe'],
        });
        rustExited = once(rustChild, 'exit');
        rustChild.stderr?.on('data', chunk => {
          stderrBytes += Buffer.byteLength(chunk);
        });
        await waitForHealth(`${targetUrl}/api/health`);
      }

      // Real browser requests reach the isolated server (or Rust Strangler front-door).
      // No API response or business identity is fabricated by this forwarding seam.
      await page.route('**/api/**', async route => {
        const original = new URL(route.request().url());
        const originalHeaders = await route.request().allHeaders();
        // Playwright's route.fetch() shares BrowserContext's cookie jar and stores
        // Set-Cookie even when the page fetched with credentials: 'omit' (telemetry),
        // which would overwrite the active session's v1 CSRF cookie with a pre-login token.
        if (!originalHeaders.cookie && original.pathname.includes('observability.reportWebVital')) {
          const resp = await fetch(`${targetUrl}${original.pathname}${original.search}`, {
            method: route.request().method(),
            headers: originalHeaders,
            body: route.request().postDataBuffer() ?? undefined,
          });
          const body = Buffer.from(await resp.arrayBuffer());
          const headers: Record<string, string> = {};
          resp.headers.forEach((value, key) => {
            if (key.toLowerCase() !== 'set-cookie') headers[key] = value;
          });
          await route.fulfill({ status: resp.status, headers, body });
          return;
        }
        // Preserve cookie absence: route.fetch has a different cookie jar from
        // the browser, including when telemetry explicitly omits credentials.
        let response;
        try {
          response = await route.fetch({
            url: `${targetUrl}${original.pathname}${original.search}`,
            headers: { ...originalHeaders, cookie: originalHeaders.cookie ?? '' },
          });
        } catch (error) {
          // Playwright's raw route.fetch error prints request headers, which
          // include the synthetic installation's refresh cookie. Fail the
          // test unchanged, but report only safe transport/process metadata.
          throw new Error(
            describeEmptyInstallationForwardingFailure({
              method: route.request().method(),
              requestUrl: route.request().url(),
              error,
              childExitCode: child.exitCode,
              childSignalCode: child.signalCode,
              childConnected: child.connected,
              stderrBytes,
            })
          );
        }
        await route.fulfill({ response });
      });
      await use({
        databasePath,
        token: ready.token,
        apiUrl: targetUrl,
        usingRustFrontDoor: useRust,
      });
      expect(stderrBytes, 'the isolated server must not write to stderr').toBe(0);
      completed = true;
    } finally {
      await page.unrouteAll({ behavior: 'wait' });
      let forcedExit = false;
      const deadline = setTimeout(() => {
        forcedExit = true;
        rustChild?.kill('SIGKILL');
        child.kill('SIGKILL');
      }, 5_000);
      try {
        if (rustChild && rustChild.exitCode === null) {
          rustChild.kill('SIGTERM');
        }
        if (rustExited) {
          await rustExited;
        }
        if (child.connected) child.send('close');
        else if (child.exitCode === null) child.kill('SIGTERM');
        await exited;
      } finally {
        clearTimeout(deadline);
        if (completed && testInfo.status === testInfo.expectedStatus && !forcedExit) {
          await rm(directory, { recursive: true, force: true });
        } else {
          testInfo.annotations.push({
            type: 'diagnostic',
            description: `Empty installation retained at ${directory}`,
          });
        }
      }
      expect(forcedExit, 'the owned fixture server must shut down gracefully').toBe(false);
    }
  },
});

export { expect };
