# Environment Configuration

**Language:** English · [Español](./es/ENVIRONMENT_CONFIGURATION.md)

## Overview

Puntovivo reads configuration from two places:

- root `.env` for server and desktop-oriented runtime settings
- `apps/web/.env` for Vite-bundled web settings

Examples live in:

- [.env.example](../.env.example)
- [apps/web/.env.example](../apps/web/.env.example)

## Root Environment Variables

These affect the Fastify server, the embedded desktop runtime, or both.

### Server runtime

| Variable                           | Default                                                                          | Purpose                                                                                                                                                                                                                                                                                                                                                          |
| ---------------------------------- | -------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_AUTHORITY_MODE`         | `device_local`                                                                   | Authority Node mode per ADR-0008. One of `device_local`, `site_hub`, `hub_client`. Invalid values fail the boot.                                                                                                                                                                                                                                                 |
| `PUNTOVIVO_BIND_HOST`              | `127.0.0.1`                                                                      | Bind host for the embedded Fastify server. Takes precedence over `HOST`.                                                                                                                                                                                                                                                                                         |
| `PUNTOVIVO_BIND_PORT`              | `8090`                                                                           | Bind port for the embedded Fastify server. Takes precedence over `PORT`.                                                                                                                                                                                                                                                                                         |
| `PUNTOVIVO_HUB_URL`                | unset                                                                            | Required hub URL when `PUNTOVIVO_AUTHORITY_MODE=hub_client`. Electron main owns renewable authentication and proxies only `/api/*` requests to this fixed destination. Packaged clients require HTTPS; development accepts HTTP only for `localhost`, `127.0.0.1`, or `::1`. Missing, malformed, credential-bearing, or insecure LAN URLs fail the desktop boot. |
| `PUNTOVIVO_SITE_ID`                | unset                                                                            | Operator-supplied site identifier; null falls back to a DB lookup. On a `hub_client` the hub pairs the terminal to this site, only when an administrator signs in on it or a valid pairing code is sent; after changing it, sign in with a pairing code for the new site.                                                                                        |
| `PUNTOVIVO_DEVICE_ID`              | unset                                                                            | Operator-supplied device identifier; null falls back to `device-id.txt`.                                                                                                                                                                                                                                                                                         |
| `PUNTOVIVO_ALLOWED_LAN_ORIGINS`    | unset                                                                            | Comma-separated CORS origins accepted in `site_hub` mode. Store Hub server boot requires at least one explicit origin.                                                                                                                                                                                                                                           |
| `PORT`                             | `8090`                                                                           | Legacy alias for `PUNTOVIVO_BIND_PORT`. Still honored when the new var is unset, so existing standalone deployments keep working without changes.                                                                                                                                                                                                                |
| `HOST`                             | `127.0.0.1`                                                                      | Legacy alias for `PUNTOVIVO_BIND_HOST`. Same compatibility note as `PORT`.                                                                                                                                                                                                                                                                                       |
| `DATABASE_URL`                     | internal default                                                                 | SQLite database path for standalone mode                                                                                                                                                                                                                                                                                                                         |
| `PUNTOVIVO_DB_KEY`                 | unset in development/test; **required otherwise**                                | Standalone SQLCipher key as exactly 64 hexadecimal characters (32 raw bytes). Production-like startup fails before opening SQLite when the key is missing or malformed. Store it in the deployment secret manager; never commit or log it. Generate with `openssl rand -hex 32`.                                                                                 |
| `PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS` | `5000`                                                                           | Optional SQLite writer-lock wait override. Use only for high-contention dev/test harnesses that intentionally share one local DB.                                                                                                                                                                                                                                |
| `JWT_SECRET`                       | generated at runtime in `device_local`; **REQUIRED strong secret** in `site_hub` | JWT signing secret. Store Hub mode refuses to boot unless this is an explicit 32+ character non-placeholder value with at least 8 unique characters, because auto-generated or weak secrets reset/break cashier sessions or weaken LAN tokens. See [`ARCHITECTURE.md`](./ARCHITECTURE.md#sync-and-authority-node).                                               |
| `PUNTOVIVO_EXTERNAL_ORDER_KEY`     | unset                                                                            | Optional wrapping key for external-order connector credentials: exactly 64 hexadecimal characters. When unset, the server reuses its existing encryption key.                                                                                                                                                                                                    |
| `NODE_ENV`                         | unset                                                                            | Standard Node runtime marker. Read together with `PUNTOVIVO_RUNTIME_ENV`.                                                                                                                                                                                                                                                                                        |
| `PUNTOVIVO_RUNTIME_ENV`            | set by the launcher when both markers are unset                                  | Runtime marker: `development`, `test` or `production`. Decides whether an unkeyed database, fixed development credentials and test hooks are allowed.                                                                                                                                                                                                            |

The standalone server reads these via the shared resolver in:
[config/runtime.ts](../packages/server/src/config/runtime.ts)
and the boot sites in
[standalone-development.ts](../packages/server/src/standalone-development.ts),
[standalone-production.ts](../packages/server/src/standalone-production.ts),
[standalone.ts](../packages/server/src/standalone.ts), and
[apps/desktop/src/main/index.ts](../apps/desktop/src/main/index.ts).

### Logging

| Variable                       | Default                                 | Purpose                                                                                                                     |
| ------------------------------ | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `VERBOSE`                      | `false`                                 | `true` enables request-level server logging. The standalone server also enables it when `NODE_ENV=development`.             |
| `PUNTOVIVO_LOG_LEVEL`          | `info` in production, `debug` otherwise | Log level: `trace`, `debug`, `info`, `warn`, `error` or `fatal`.                                                            |
| `PUNTOVIVO_ALLOW_VERBOSE_PROD` | unset                                   | Set to `1` to allow verbose logging when `NODE_ENV=production`. Without it the server refuses to start in that combination. |

### Rate limits

The global limit applies per IP to every HTTP route. The bucket limits apply to
tRPC calls; `auth.*` procedures keep their own fixed limits. Values must be
positive integers; anything else keeps the default.

| Variable                                     | Default | Purpose                                                                               |
| -------------------------------------------- | ------- | ------------------------------------------------------------------------------------- |
| `PUNTOVIVO_GLOBAL_RATE_LIMIT_MAX`            | `100`   | Requests per minute per IP across all routes.                                         |
| `PUNTOVIVO_RATE_LIMIT_SALES_WRITE_MAX`       | `240`   | Sales mutations per window, per tenant, site and user.                                |
| `PUNTOVIVO_RATE_LIMIT_SALES_WRITE_WINDOW_MS` | `60000` | Window of the sales-write bucket, in milliseconds.                                    |
| `PUNTOVIVO_RATE_LIMIT_WRITE_MAX`             | `120`   | Other mutations per window, per tenant and user.                                      |
| `PUNTOVIVO_RATE_LIMIT_WRITE_WINDOW_MS`       | `60000` | Window of the write bucket, in milliseconds.                                          |
| `PUNTOVIVO_RATE_LIMIT_READ_MAX`              | `600`   | Queries per window, per tenant and user.                                              |
| `PUNTOVIVO_RATE_LIMIT_READ_WINDOW_MS`        | `60000` | Window of the read bucket, in milliseconds.                                           |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_MAX`            | `60`    | Unauthenticated calls per window, per IP.                                             |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_WINDOW_MS`      | `60000` | Window of the public bucket, in milliseconds.                                         |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_API_MAX`        | `120`   | `publicApi.*` calls per window, per tenant and IP. No procedure uses this bucket yet. |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_API_WINDOW_MS`  | `60000` | Window of the public-API bucket, in milliseconds.                                     |

### AI providers

| Variable                                        | Default                  | Purpose                                                                                                                                                                                                                                                   |
| ----------------------------------------------- | ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ANTHROPIC_API_KEY`                             | unset                    | Enables the Anthropic provider.                                                                                                                                                                                                                           |
| `OPENAI_API_KEY`                                | unset                    | Enables the OpenAI provider.                                                                                                                                                                                                                              |
| `OLLAMA_BASE_URL`                               | `http://localhost:11434` | Base URL of the Ollama server. Puntovivo only permits local Ollama models (refuses `:cloud`/`-cloud` tags, remote aliases in `/api/tags`, and models absent from `/api/tags`); consider setting `OLLAMA_NO_CLOUD=1` on the Ollama daemon when applicable. |
| `AWS_REGION`                                    | `us-east-1`              | Region used to price Textract invoice OCR. `AWS_DEFAULT_REGION` is read when this is unset.                                                                                                                                                               |
| `PUNTOVIVO_TEXTRACT_ANALYZE_EXPENSE_PRICES_USD` | unset                    | JSON map from AWS region to USD per page. Textract invoice OCR is refused until the current region has a positive price.                                                                                                                                  |

### Telemetry

| Variable                              | Default | Purpose                                                                            |
| ------------------------------------- | ------- | ---------------------------------------------------------------------------------- |
| `PUNTOVIVO_SENTRY_DSN`                | unset   | Sentry or GlitchTip DSN for server and desktop error reports. Unset sends nothing. |
| `PUNTOVIVO_SENTRY_TRACES_SAMPLE_RATE` | `0`     | Fraction of server spans sent, from `0` to `1`. Invalid values fall back to `0`.   |

The web build has its own telemetry variables, listed under Web Environment
Variables. See [Observability](./OBSERVABILITY.md#configuration).

### Desktop / Electron runtime

| Variable                             | Default                 | Purpose                                                                                                                                                                               |
| ------------------------------------ | ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `WEB_DEV_SERVER_URL`                 | `http://localhost:3000` | Renderer URL in desktop development mode. Must be a loopback host (`localhost`, `127.0.0.1` or `[::1]`); from any other host the window loads but every desktop IPC call is rejected. |
| `PUNTOVIVO_OPEN_DEVTOOLS`            | unset                   | `true` opens DevTools at startup. Ignored in packaged builds.                                                                                                                         |
| `PUNTOVIVO_SERVER_WORKER_MAX_OLD_MB` | `384`                   | Old-generation heap cap, in MB, for the embedded server worker.                                                                                                                       |

### Updates

| Variable                        | Default                       | Purpose                                                                                                   |
| ------------------------------- | ----------------------------- | --------------------------------------------------------------------------------------------------------- |
| `AUTO_UPDATE`                   | enabled unless set to `false` | Enables the desktop updater.                                                                              |
| `PUNTOVIVO_UPDATE_REPO_PRIVATE` | unset                         | `true` switches the updater to notify-only: it reports a new release and the user downloads it manually.  |
| `PUNTOVIVO_UPDATE_TOKEN`        | unset                         | Optional read-only GitHub token for the notify-only release check. `GH_TOKEN` is read when this is unset. |

The staged percentage and the version floor are release controls, not
environment variables. See [Update chain](./SECURITY.md#update-chain).

### Recovery

| Variable                       | Default | Purpose                                                                                                                          |
| ------------------------------ | ------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_EMERGENCY_RECOVERY` | unset   | Must be `1` for the emergency recovery command to issue a code. See [Forgotten passwords](./LOGIN_GUIDE.md#forgotten-passwords). |

### Development and end-to-end tests

| Variable                               | Default                   | Purpose                                                                                                                                                                |
| -------------------------------------- | ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_DEV_ADMIN_PASSWORD`         | fixed development default | Password of the admin seeded into a new development or test database. Read once, at seed time. See [DEV-SEED.md](./DEV-SEED.md#fixture-accounts-and-tenant-isolation). |
| `PUNTOVIVO_E2E`                        | unset                     | Set to `1` by the Playwright suites to enable test-only hooks. Published desktop builds ignore it.                                                                     |
| `PUNTOVIVO_E2E_BUILD`                  | `0`                       | Build-time only: `scripts/build-electron-main.mjs --e2e` sets it to compile the test and soak hooks in. Other builds force `0`.                                        |
| `PUNTOVIVO_E2E_UPDATER`                | unset                     | With `PUNTOVIVO_E2E=1` in an E2E test build, `1` lets the desktop suite simulate a downloaded update.                                                                  |
| `PUNTOVIVO_E2E_API_ORIGIN`             | `http://localhost:8090`   | API origin used by the web Playwright suite.                                                                                                                           |
| `PUNTOVIVO_SUPPRESS_CREDENTIAL_BANNER` | unset                     | `true` hides the first-run credential banner in captured test output.                                                                                                  |

The seed inputs `SEED_PRESET`, `SEED_RESET`, `SEED_COUNTRY` and `SEED_TARGET`
are described in [DEV-SEED.md](./DEV-SEED.md). The soak and recovery-rehearsal
scripts set their own `PUNTOVIVO_SOAK*` and `REHEARSAL_*` variables; do not set
them by hand.

## Web Environment Variables

These are bundled by Vite and must be present as `VITE_*`.

| Variable                            | Default                                 | Purpose                                                                      |
| ----------------------------------- | --------------------------------------- | ---------------------------------------------------------------------------- |
| `VITE_API_URL`                      | `http://localhost:8090`                 | Base server URL used by the tRPC client                                      |
| `VITE_WEB_VITALS_SAMPLE_RATE`       | `0.1` in production, `1` in development | Fraction of page loads that report Web Vitals, from `0` to `1`.              |
| `VITE_TASK_MEASUREMENT_SAMPLE_RATE` | `0.1` in production, `1` in development | Fraction of task attempts measured, from `0` to `1`.                         |
| `VITE_PUNTOVIVO_SENTRY_DSN`         | unset                                   | Sentry or GlitchTip DSN for renderer error reports. Unset ships no SDK code. |

Relevant file:
[trpc.ts](../apps/web/src/lib/trpc.ts)

## Common Setups

### Local desktop development

```bash
pnpm install --frozen-lockfile
pnpm --filter @puntovivo/desktop run native:ensure:electron
pnpm run dev:desktop
```

If the native check fails, see
[Troubleshooting](./TROUBLESHOOTING.md#1-native-module-fails-to-load).

### Local web + standalone server

```bash
pnpm run dev:web-stack
```

### Custom backend port

```bash
# root .env
PORT=9000

# apps/web/.env
VITE_API_URL=http://localhost:9000
```

## Important Behavior

### Vite variables are build-time

Changes to `apps/web/.env` require restarting the web dev server or rebuilding the web bundle.

### Server variables are runtime

Changes to root/server variables only require restarting the relevant process.

### Standalone database encryption fails closed

The standalone process permits an unkeyed file-backed database only when all
declared environment markers (`NODE_ENV`, `PUNTOVIVO_RUNTIME_ENV`) are explicitly `development` or `test`. An unset
runtime is production-like and fails closed. The `dev` package command marks an
otherwise-unset runtime as development; the `start` command marks it as
production. Neither launcher overrides an operator-provided marker. Any other
value — including `production`, `staging`, an unknown marker, or a conflict
where one marker says production — requires a valid `PUNTOVIVO_DB_KEY`.

Missing-key startup exits before SQLite is opened with:

```text
PUNTOVIVO_DB_KEY is required for standalone startup outside development/test. Set a 64-character hexadecimal SQLCipher key; refusing to create or open a cleartext production database.
```

Malformed keys are also rejected before the database connection. The runtime
does not generate, downgrade, or silently replace a production key. Keep the
key in the deployment secret manager and back it up separately from the
encrypted database. An existing cleartext standalone database is not silently
converted by setting a key. No automatic standalone conversion is provided;
perform and rehearse an offline migration on a verified copy before switching
that deployment to production.

### The standalone server uses the machine's Node.js

At startup the standalone server compares the installed Node.js with
`engines.node` in `packages/server/package.json`. When the version does not meet
it, the server logs a warning and keeps running. Upgrade Node.js and restart the
server. The desktop app is not affected: it uses Electron's own runtime.

### Desktop mode still uses embedded Fastify

In desktop mode, the backend runs on a worker thread inside the Electron
process; no separate server process is started.
The web bundle still needs the correct `VITE_API_URL` during renderer development and build.

## Verification

```bash
curl http://localhost:8090/api/health
curl http://localhost:8090/api/trpc/health.check
```

If you changed ports, update the URL accordingly.
