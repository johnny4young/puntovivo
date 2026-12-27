/**
 * Standalone Server Entry Point
 *
 * Run the Puntovivo server as a standalone process (for development or web deployment).
 *
 * Usage:
 * npm run dev        - Development with hot reload
 * npm run start      - Production
 *
 * Environment variables:
 * PUNTOVIVO_AUTHORITY_MODE   - device_local | site_hub | hub_client (default: device_local; )
 * PUNTOVIVO_BIND_HOST        - Bind host (preferred; falls back to HOST). Default: 127.0.0.1
 * PUNTOVIVO_BIND_PORT        - Bind port (preferred; falls back to PORT). Default: 8090
 * PUNTOVIVO_HUB_URL          - Hub URL when authorityMode=hub_client ( plumbing)
 * PUNTOVIVO_SITE_ID          - Operator-supplied site identifier
 * PUNTOVIVO_DEVICE_ID        - Operator-supplied device identifier
 * PUNTOVIVO_ALLOWED_LAN_ORIGINS - CSV of CORS origins for site_hub LAN bind
 * PORT               - Legacy alias for PUNTOVIVO_BIND_PORT (default: 8090)
 * HOST               - Legacy alias for PUNTOVIVO_BIND_HOST (default: 127.0.0.1)
 * DATABASE_URL       - SQLite database path (default: ./data/local.db)
 * PUNTOVIVO_DB_KEY   - Required outside development/test; 64-char hex SQLCipher key
 * PUNTOVIVO_EXTERNAL_ORDER_KEY - Optional 64-hex-character connector wrapping key (DB encryption remains required in production)
 * JWT_SECRET         - JWT signing secret (auto-generated if not set)
 * PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS - Optional SQLite writer-lock wait override
 * VERBOSE            - Enable verbose logging (default: false)
 * ANTHROPIC_API_KEY  - Required for AI features ( onwards). See
 * `.env.example` for the full list.
 *
 * `.env` (at repo root) is auto-loaded via `./loadEnv.ts` — that import
 * MUST stay first so its side effect runs before any module that
 * reads `process.env.*` at evaluation time.
 *
 * @module standalone
 */

// MUST be the first import: side-effect module that runs
// `process.loadEnvFile()` for the standard `.env` locations before
// any downstream module evaluates and reads env vars.
import './loadEnv.js';

import { createServer, createModuleLogger } from './index.js';
import { captureProcessCrash, flushServerTelemetry } from './observability/index.js';
import { warnIfNodeBelowFloor } from './config/node-floor.js';
import { resolveRuntimeConfig } from './config/runtime.js';
import { resolveStandaloneEncryptionKey } from './config/standalone-database.js';
import { createGracefulShutdownHandler } from './lifecycle/gracefulShutdown.js';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const log = createModuleLogger('standalone');

/**
 * Operator-facing banner text. Kept on `process.stdout.write` instead of
 * the pino stream on purpose — it is one-shot CLI UX, not structured
 * telemetry, so turning it into NDJSON would destroy readability at the
 * command line and does not help any log aggregator downstream.
 */
function banner(line: string = ''): void {
  process.stdout.write(`${line}\n`);
}

function parseOptionalBusyTimeoutMs(value: string | undefined): number | undefined {
  if (value === undefined || value.trim() === '') {
    return undefined;
  }
  const parsed = Number.parseInt(value, 10);
  if (!Number.isInteger(parsed) || parsed < 0 || parsed > 60_000) {
    throw new Error('PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS must be an integer from 0 to 60000');
  }
  return parsed;
}

async function main(): Promise<void> {
  banner('==========================================');
  banner('  Puntovivo Server - Standalone Mode');
  banner('==========================================');
  banner();

  try {
    warnIfNodeBelowFloor();
    // Resolve every fail-closed boot option inside this boundary so bad
    // production encryption, authority, and timeout configuration all reach
    // the same actionable fatal startup path.
    const runtime = resolveRuntimeConfig({ env: process.env });
    const dbPath = process.env.DATABASE_URL || join(__dirname, '..', 'data', 'local.db');
    const jwtSecret = process.env.JWT_SECRET;
    const verbose = process.env.VERBOSE === 'true' || process.env.NODE_ENV === 'development';
    const encryptionKey = resolveStandaloneEncryptionKey(process.env);
    const sqliteBusyTimeoutMs = parseOptionalBusyTimeoutMs(
      process.env.PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS
    );
    const server = await createServer({
      dbPath,
      seedData: false,
      port: runtime.bindPort,
      host: runtime.bindHost,
      jwtSecret,
      verbose,
      runtime,
      // Node populates `npm_package_version` when launched
      // via `npm run start` / `npm run dev`. Falls through to
      // `'unknown'` inside createServer when this is undefined (e.g.
      // a direct standalone entry-point invocation).
      appVersion: process.env.npm_package_version,
      encryptionKey,
      externalOrderSecretKey: process.env.PUNTOVIVO_EXTERNAL_ORDER_KEY,
      sqliteBusyTimeoutMs,
    });

    const shutdown = createGracefulShutdownHandler({
      close: server.close,
      log,
      exit: code => process.exit(code),
    });

    process.on('SIGINT', () => {
      void shutdown('SIGINT');
    });
    process.on('SIGTERM', () => {
      void shutdown('SIGTERM');
    });
    // forward both crash classes to the telemetry sink
    // (tenant-less app diagnostics, live only when the operator set
    // PUNTOVIVO_SENTRY_DSN; see docs/OBSERVABILITY.md consent layers)
    // and give the SDK a bounded flush window before the existing
    // graceful shutdown exits the process. flushServerTelemetry never
    // rejects and resolves within its timeout, so the shutdown can
    // never be wedged by a dead transport. Unlike the Electron main
    // (which logs rejections without exiting — a POS terminal must
    // not die over one), the standalone keeps its pre-existing
    // shutdown-on-rejection stance: it runs under a supervisor
    // (systemd / pm2 / tsx watch) where fail-fast plus restart is
    // the safer contract for a site_hub.
    process.on('unhandledRejection', reason => {
      log.fatal({ err: reason }, 'unhandled rejection');
      captureProcessCrash(reason, {
        source: 'standalone-server',
        kind: 'unhandledRejection',
      });
      void flushServerTelemetry().finally(() => {
        void shutdown('unhandledRejection');
      });
    });
    process.on('uncaughtException', err => {
      log.fatal({ err }, 'uncaught exception');
      captureProcessCrash(err, {
        source: 'standalone-server',
        kind: 'uncaughtException',
      });
      void flushServerTelemetry().finally(() => {
        void shutdown('uncaughtException');
      });
    });

    // Start server
    const address = await server.listen();

    banner();
    banner(`[Server] ✓ Server started at ${address}`);
    banner(`[Server] ✓ Database: ${dbPath}`);
    banner(`[Server] ✓ Authority mode: ${runtime.authorityMode}`);
    banner();
    banner('  API Surfaces:');
    banner(`  - tRPC:        ${address}/api/trpc`);
    banner(`  - Health:      ${address}/api/health (compatibility endpoint)`);
    banner(`  - Realtime:    ${address}/api/realtime/subscribe`);
    banner();
    const token = server.getSetupToken();
    if (token) {
      // This is an administrative secret handoff, not telemetry. Supervisors
      // capturing stdout must protect it as a credential until setup completes.
      banner('  First use: open Puntovivo on this computer to create your business.');
      banner(`  Installation code: ${token}`);
      banner('  Keep this code private. It expires on setup completion or server restart.');
      banner();
    }
    banner('  Press Ctrl+C to stop');
    banner('==========================================');
  } catch (err) {
    log.fatal({ err }, 'server failed to start');
    process.exit(1);
  }
}

void main();
