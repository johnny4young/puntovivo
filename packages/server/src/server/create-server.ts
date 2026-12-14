import {
  createInstallationSetup,
  type InstallationSetupController,
} from '../services/installation/setup.js';
import { createLocalOwnerRecovery } from '../services/installation/owner-recovery.js';
import { resolveExternalOrderWrappingKey } from '../config/external-order-key.js';
/**
 * Puntovivo server lifecycle orchestrator.
 *
 * `createServer` resolves the boot config, opens the DB, builds the
 * Fastify instance, registers the HTTP plugin/security stack and the
 * background workers in the boot-critical order, and returns the
 * `PuntovivoServer` handle (listen / close / getUrl). The per-concern
 * blocks live in the sibling `server/*` modules; this file is the
 * ordered wiring + the listen-time runtime-port refresh closure.
 *
 * @module server/create-server
 */

import type Database from 'better-sqlite3';
import Fastify, { type FastifyBaseLogger } from 'fastify';
import { fastifyTRPCPlugin } from '@trpc/server/adapters/fastify';
import {
  clearActiveRuntimeConfig,
  setActiveRuntimeConfig,
  type RuntimeConfig,
} from '../config/runtime.js';
import { closeDatabase, type DatabaseInstance, initDatabase } from '../db/index.js';
import { createQueryPlannerMaintenance } from '../db/query-planner-maintenance.js';
import {
  countActiveDevices,
  fingerprintDbPath,
  getCurrentSchemaVersion,
} from '../lib/runtimeMetadata.js';
import { createModuleLogger, rootLogger } from '../logging/logger.js';
import { initServerTelemetryAdapter } from '../observability/index.js';
import { warmCacheFromDb } from '../security/loginRateLimit.js';
import { releaseAbandonedReservations } from '../services/idempotency/idempotencyService.js';
import { TRANSACTIONAL_COMPLETION_REQUIRED_KINDS } from '../trpc/middleware/commandEnvelope.js';
import { warmUpPasswordSecurity } from '../security/passwords.js';
import { warmUpStaffPinSecurity } from '../security/staffPins.js';
import { startProcedureRateLimitSweeper } from '../trpc/middleware/procedureRateLimit.js';
import { createContext } from '../trpc/context.js';
import { classifyExpectedTrpcControlFlow } from '../trpc/expected-errors.js';
import { appRouter } from '../trpc/router.js';
import { resolveServerConfig } from './config.js';
import {
  SERVER_BODY_LIMIT_BYTES,
  SERVER_HEADERS_TIMEOUT_MS,
  SERVER_KEEP_ALIVE_TIMEOUT_MS,
  SERVER_REQUEST_TIMEOUT_MS,
  SERVER_SOCKET_TIMEOUT_MS,
} from './constants.js';
import { registerHttpPlugins } from './plugins.js';
import { registerDayCloseArtifactRoutes } from './routes/day-close-artifacts.js';
import { rethrowAfterLifecycleCleanup, ServerLifecycleOwner } from './lifecycle-owner.js';
import type { PuntovivoServer, ServerOptions } from './types.js';
import { registerWorkers } from './workers.js';
import { configureExternalOrderSecretKey } from '../services/external-orders/secret-box.js';
import { configureWebhookSecretKey } from '../services/events/secret-box.js';
import { configureWebPushKey } from '../services/push/key-store.js';
import { stopOwnerPush } from '../services/push/notify.js';
import { configureAuditAnchor } from '../services/audit-anchor.js';
import { assertAuditAnchorHeadsTrusted } from '../services/audit-logs.js';
import { configurePharmacyEvidenceKey } from '../services/pharmacy/evidence-box.js';
import { resolvePharmacyEvidenceKey } from '../services/pharmacy/keyring.js';
import { finishBarcodeMigration } from '../services/products/barcode-migration.js';

/** Reverse-proxy hops between a client and this server in the hosted shape. */
export const SITE_HUB_TRUSTED_PROXY_HOPS = 1;

/**
 * How much of `X-Forwarded-For` this deployment may believe.
 *
 * Only a `site_hub` legitimately sits behind a reverse proxy; on the
 * `device_local` loopback the renderer could otherwise inject a spoofed
 * `X-Forwarded-For` and dodge the IP-keyed rate-limit buckets.
 *
 * The hosted case was `true`, which means "trust every proxy in the chain".
 * Fastify then resolves `request.ip` to the LEFTMOST forwarded entry — the one
 * the client itself supplied — so any caller could pick its own IP and the
 * IP-keyed buckets stopped existing. That holds even behind a correctly
 * configured proxy, because nginx's `$proxy_add_x_forwarded_for` APPENDS to
 * whatever header arrived rather than replacing it.
 *
 * A hop count fixes it: with one trusted hop, `request.ip` is the address the
 * immediate proxy observed, and anything the client prepended is ignored.
 *
 * Raising this requires knowing the real topology, and the two errors are not
 * symmetric. Too low collapses every client onto the proxy's own address, so
 * legitimate users share one bucket — noisy, but closed. Too high hands the
 * client its own IP again and reopens this hole. Err low.
 *
 * The email bucket in `security/loginRateLimit` is independent of this and kept
 * brute force against a single account capped throughout; what the boolean
 * left unbounded was spraying horizontally across many accounts.
 */
export function resolveTrustProxy(
  authorityMode: string
): false | ((address: string, hop: number) => boolean) {
  if (authorityMode !== 'site_hub') return false;
  // proxy-addr walks [socketAddress, ...forwardedReversed] and keeps stepping
  // left while this returns true. Trusting only hop 0 stops at the address our
  // own proxy observed, which is the first entry the client could not forge.
  return (_address: string, hop: number) => hop < SITE_HUB_TRUSTED_PROXY_HOPS;
}

/**
 * Create and configure the Puntovivo server
 */
export async function createServer(options: ServerOptions): Promise<PuntovivoServer> {
  const owner = new ServerLifecycleOwner();
  try {
    return await createOwnedServer(options, owner);
  } catch (error) {
    return await rethrowAfterLifecycleCleanup(owner, error, 'Server bootstrap failed');
  }
}

async function createOwnedServer(
  options: ServerOptions,
  owner: ServerLifecycleOwner
): Promise<PuntovivoServer> {
  const {
    dbPath,
    verbose = false,
    migrationsFolder,
    appVersion = 'unknown',
    seedData = true,
  } = options;

  // Resolve the pre-Fastify configuration (verbose-prod guard, JWT
  // secret, Authority Node runtime + bind host/port, site_hub LAN
  // hardening, effective CORS) without publishing process-global state.
  const { jwtSecret, resolvedRuntime, bindHost, bindPort, effectiveCorsOrigins } =
    resolveServerConfig(options);

  // Acquire the process-global DB before publishing any other singleton. A
  // duplicate/refused boot must not overwrite and then clear the runtime or
  // webhook key that belong to the already-running server.
  const db = await initDatabase({
    dbPath,
    runMigrations: true,
    seedData,
    verbose,
    migrationsFolder,
    appVersion,
    encryptionKey: options.encryptionKey,
    sqliteBusyTimeoutMs: options.sqliteBusyTimeoutMs,
    // Migration audit rows are only chained on this connection, so no other startup
    // step may fail in between. The duplicate-boot refusal runs before these hooks.
    beforeMigrations: candidate => {
      configureAuditAnchor({
        source: options.auditAnchorKey ?? options.encryptionKey,
        store: options.auditAnchorStore,
      });
      owner.defer('audit anchor key', () => configureAuditAnchor({}));
      assertAuditAnchorHeadsTrusted(candidate);
    },
    afterMigrations: candidate => {
      assertAuditAnchorHeadsTrusted(candidate);
      finishBarcodeMigration(candidate);
    },
  });
  owner.defer('database connection', closeDatabase);
  setActiveRuntimeConfig(resolvedRuntime);
  owner.defer('active runtime configuration', clearActiveRuntimeConfig);
  configureWebhookSecretKey(options.webhookSecretKey ?? options.encryptionKey);
  owner.defer('webhook secret key', () => configureWebhookSecretKey(undefined));
  configureWebPushKey(options.encryptionKey);
  owner.defer('web push key', () => configureWebPushKey(undefined));
  owner.defer('web push deliveries', stopOwnerPush);
  configureExternalOrderSecretKey(
    resolveExternalOrderWrappingKey({
      dedicated: options.externalOrderSecretKey,
      databaseKey: options.encryptionKey,
      webhookKey: options.webhookSecretKey,
    })
  );
  owner.defer('external order secret key', () => configureExternalOrderSecretKey(undefined));
  configurePharmacyEvidenceKey(resolvePharmacyEvidenceKey(db, options.pharmacyEvidenceKey));
  owner.defer('pharmacy evidence key', () => configurePharmacyEvidenceKey(undefined));
  const installationSetup = createInstallationSetup(db);
  owner.defer('installation setup capability', () => installationSetup.dispose());
  const localOwnerRecovery = createLocalOwnerRecovery(db);

  // prime the loginRateLimit in-memory cache from the persisted
  // `login_attempts` table so the first post-restart check hits the cache
  // instead of paying a DB round-trip. `warmCacheFromDb` is safe to call
  // against an adopted DB missing migration 0006 (no-op + warn).
  warmCacheFromDb(db);
  // A process that died mid-command left these behind. For these kinds the
  // business rows commit with the key, so none of them did; a retry may run.
  releaseAbandonedReservations(db, TRANSACTIONAL_COMPLETION_REQUIRED_KINDS);

  // A running Argon2 hash cannot be cancelled, and one that settles during
  // Electron teardown aborts the process, so close waits for the warm-up.
  let timingEqualizerWarmUp: Promise<void> = Promise.resolve();
  let skipRemainingWarmUp = false;
  owner.defer('timing equalizer warm-up', () => {
    skipRemainingWarmUp = true;
    return timingEqualizerWarmUp;
  });

  // schedule the periodic sweep of the in-memory rate-limit
  // bucket map so a long-running Electron session (or hub) does not
  // accumulate entries indefinitely. The handle is released via the
  // server's onClose hook below so tests do not leak timers.
  const stopRateLimitSweep = startProcedureRateLimitSweeper();
  owner.defer('procedure rate-limit sweeper', stopRateLimitSweep);

  // Fastify adopts the shared pino rootLogger so HTTP request
  // logs and application logs share one NDJSON stream with the same
  // redact config. Kept behind the existing `verbose` toggle so
  // production stays silent (matching the pre- posture) while
  // dev/test runs get structured HTTP logs that automatically mask
  // credentials. App-level logging via createModuleLogger is always on
  // regardless of this flag.
  // Fastify 5.8 split the `logger` option into two:
  // - `logger`: accepts booleans and plain-object config only
  // - `loggerInstance`: accepts a pre-constructed logger (pino, etc.)
  // Passing a pino instance to `logger` now throws
  // `FST_ERR_LOG_INVALID_LOGGER_CONFIG`. Keep `logger: false` as the
  // disabled-logging signal and use `loggerInstance` for the verbose
  // path so fastify/lib/logger-factory.js routes through
  // createPinoLogger({ logger: rootLogger, ... }) as intended.
  // Cast the pino instance to FastifyBaseLogger so the resulting
  // FastifyInstance keeps the default logger type — otherwise TS widens
  // it to `PuntovivoLogger` (our pino subtype carrying `msgPrefix`) and
  // collides with the `FastifyInstance` surface declared on
  // `PuntovivoServer`. pino.Logger implements the full FastifyBaseLogger
  // contract, so the cast is safe at runtime.
  const fastifyLoggerOption = verbose
    ? { loggerInstance: rootLogger as unknown as FastifyBaseLogger }
    : { logger: false as const };
  const app = Fastify({
    ...fastifyLoggerOption,
    // uploads invoice photos through tRPC. The OCR service caps
    // decoded documents at 10 MB; JSON/base64 transport needs ~4/3 overhead
    // plus a small data-URL prefix allowance, otherwise Fastify rejects
    // valid OCR inputs before Zod can return the localized error code.
    bodyLimit: SERVER_BODY_LIMIT_BYTES,
    // tRPC batch URLs encode comma-separated procedure names as a single route param.
    // The default limit (100) is too short for multi-procedure batches on this router.
    // Use routerOptions per Fastify v5 API (top-level maxParamLength is deprecated).
    routerOptions: {
      maxParamLength: 1024,
    },
    trustProxy: resolveTrustProxy(resolvedRuntime.authorityMode),
  });
  owner.defer('Fastify application', () => app.close());
  const plannerMaintenance = createQueryPlannerMaintenance(
    (db as unknown as { $client: Database.Database }).$client
  );
  owner.defer('query planner maintenance', () => plannerMaintenance.stop());
  app.addHook('onRequest', async () => plannerMaintenance.noteActivity());
  app.addHook('onResponse', async () => plannerMaintenance.noteActivity());
  app.server.keepAliveTimeout = SERVER_KEEP_ALIVE_TIMEOUT_MS;
  app.server.headersTimeout = SERVER_HEADERS_TIMEOUT_MS;
  app.server.requestTimeout = SERVER_REQUEST_TIMEOUT_MS;
  app.server.setTimeout(SERVER_SOCKET_TIMEOUT_MS);

  // wire the centralized telemetry adapter (Sentry /
  // GlitchTip) when the operator provisioned PUNTOVIVO_SENTRY_DSN.
  // Without the DSN this is a single env read — the SDK is never
  // imported and the noopSink stays active. The adapter never
  // throws, so a malformed DSN can never block a boot (a telemetry
  // failure must never block a sale — same stance as ).
  await initServerTelemetryAdapter({ appVersion });

  // Register the HTTP plugin + security-hook stack (helmet -> cors ->
  // cookie -> jwt -> request-logger hook -> CSRF hook -> rate-limit ->
  // SSE) in the boot-critical order.
  await registerHttpPlugins(app, {
    effectiveCorsOrigins,
    jwtSecret,
    authorityMode: resolvedRuntime.authorityMode,
  });

  // Decorate request with database instance
  app.decorate('db', db);
  app.decorate('installationSetup', installationSetup);

  // binary evidence bypasses JSON/tRPC to avoid base64 bloat,
  // but keeps the same live access-token, tenant, and role checks.
  await registerDayCloseArtifactRoutes(app);

  // Register tRPC
  const trpcLog = createModuleLogger('trpc');
  await app.register(fastifyTRPCPlugin, {
    prefix: '/api/trpc',
    trpcOptions: {
      router: appRouter,
      createContext,
      // The web client routes only payload-heavy read procedures through
      // tRPC's POST query transport. This never permits a mutation over GET;
      // the override is accepted exclusively when the request itself is POST.
      allowMethodOverride: true,
      // `path?: string | undefined` matches the trpc plugin
      // contract under `exactOptionalPropertyTypes`.
      onError({
        path,
        error,
        req,
      }: {
        path?: string | undefined;
        error: unknown;
        req: { cookies?: Record<string, unknown> | undefined };
      }) {
        if (classifyExpectedTrpcControlFlow(path, error, req)) {
          return;
        }
        trpcLog.error({ path: path ?? 'unknown', err: error }, 'tRPC procedure error');
      },
    },
  });

  // fingerprint the dbPath once at boot. The endpoint
  // re-reads schema version + active device count on every request
  // (cheap point queries), but the fingerprint is deterministic so
  // there is no need to recompute it.
  const dbPathFingerprint = fingerprintDbPath(dbPath);

  // Keep the legacy health endpoint as a compatibility surface while
  // `health.check` on `/api/trpc` remains the canonical health procedure.
  // extends the body with Authority Node identity fields so
  // an operator running `curl /api/health` against a hub can verify
  // the boot mode + active device count + DB lineage without logging
  // in. None of the new fields carry secrets — the dbPath fingerprint
  // is a SHA-256 truncation, not the raw path.
  app.get('/api/health', async (_request, reply) => {
    reply.header('x-puntovivo-compat', 'legacy-health');
    return {
      status: 'ok',
      timestamp: new Date().toISOString(),
      compatibility: true,
      canonicalProcedure: 'health.check',
      canonicalPath: '/api/trpc/health.check',
      authorityMode: resolvedRuntime.authorityMode,
      appVersion,
      dbSchemaVersion: getCurrentSchemaVersion(db),
      dbPathFingerprint,
      activeDeviceCount: countActiveDevices(db),
    };
  });

  // initialize from the resolved bind host/port so the
  // pre-listen `getUrl()` matches what the server will bind to. The
  // legacy options destructure (`host`, `port`) only matches when the
  // caller did NOT pass an explicit `runtime`; when they did, the
  // runtime config is the source of truth.
  let serverUrl = `http://${bindHost}:${bindPort}`;

  // Boot the outbox + cleanup worker daemons and wire their onClose
  // teardown (fiscal, rate-limit sweep, hardware, payment, login cleanup,
  // data retention). The periodic timers arm inside listen() below.
  const {
    fiscalWorker,
    hardwareWorker,
    paymentWorker,
    webhookWorker,
    operationalAlertWorker,
    kitchenWorker,
    loginAttemptsCleanup,
    dataRetentionCleanup,
  } = registerWorkers(app, db);

  const serverLog = createModuleLogger('server');
  return {
    app,
    db,
    fiscalWorker,
    hardwareWorker,
    paymentWorker,
    webhookWorker,
    operationalAlertWorker,
    kitchenWorker,
    loginAttemptsCleanup,
    dataRetentionCleanup,
    listen: async () => {
      try {
        const address = await app.listen({ port: bindPort, host: bindHost });
        serverUrl = address;
        // Two 64 MiB Argon2 hashes used to hold boot. Login and PIN checks
        // await these same memoised promises on every branch, so warming
        // them here keeps their timing equal. One at a time bounds memory.
        timingEqualizerWarmUp = warmUpPasswordSecurity()
          .then(() => (skipRemainingWarmUp ? undefined : warmUpStaffPinSecurity()))
          .catch((error: unknown) =>
            serverLog.error({ err: error }, 'timing equalizer warm-up failed')
          );
        // when callers pass `port: 0` / `bindPort: 0` to let
        // the OS assign a random port, the resolved runtime captured
        // before listen reads `bindPort: 0`. After listen the actual
        // port is known via Fastify's address — refresh the singleton
        // so `getActiveRuntimeConfig()` (read by the diagnostics
        // manifest) reflects the listening port instead of the
        // requested-zero placeholder.
        const actualAddress = app.server.address();
        if (
          actualAddress &&
          typeof actualAddress === 'object' &&
          typeof actualAddress.port === 'number'
        ) {
          const refreshed: RuntimeConfig = {
            ...resolvedRuntime,
            bindPort: actualAddress.port,
          };
          setActiveRuntimeConfig(refreshed);
        }
        plannerMaintenance.start();
        fiscalWorker.start();
        hardwareWorker.start();
        paymentWorker.start();
        webhookWorker.start();
        operationalAlertWorker.start();
        kitchenWorker.start();
        // sweep stale login_attempts rows on a 1 h cadence;
        // the boot-time `tickOnce` runs the first pass synchronously so
        // a freshly-restarted POS that accumulated rows during downtime
        // clears them immediately.
        (loginAttemptsCleanup as { start: () => void }).start();
        try {
          loginAttemptsCleanup.tickOnce();
        } catch (err) {
          serverLog.warn(
            { err: err instanceof Error ? { message: err.message } : err },
            'login_attempts cleanup boot tick failed; will retry next interval'
          );
        }
        dataRetentionCleanup.start();
        void dataRetentionCleanup.tickOnce().catch(err => {
          serverLog.warn(
            { err: err instanceof Error ? { message: err.message } : err },
            'data-retention cleanup boot tick failed; will retry next interval'
          );
        });
        // kick the boot catch-up sweep after the timers
        // are armed so a long-offline POS reconciles missed statement
        // windows before the first regular Timer B tick fires.
        void paymentWorker.catchUpOnBoot().catch(err => {
          serverLog.warn(
            { err: err instanceof Error ? { message: err.message } : err },
            'payment catch-up boot sweep failed; will retry on the scheduled interval'
          );
        });
        serverLog.info(
          {
            address,
            authorityMode: resolvedRuntime.authorityMode,
            bindHost: resolvedRuntime.bindHost,
            bindPort:
              actualAddress && typeof actualAddress === 'object'
                ? actualAddress.port
                : resolvedRuntime.bindPort,
          },
          'server listening'
        );
        return address;
      } catch (error) {
        return await rethrowAfterLifecycleCleanup(owner, error, 'Server listen failed');
      }
    },
    close: async () => {
      await owner.dispose();
    },
    getUrl: () => serverUrl,
    getSetupToken: installationSetup.getToken,
    localOwnerRecovery,
  };
}

// Type augmentations for Fastify
declare module 'fastify' {
  interface FastifyInstance {
    db: DatabaseInstance;
    installationSetup: InstallationSetupController;
  }
}
