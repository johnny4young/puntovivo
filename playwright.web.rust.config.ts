import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { defineConfig, devices } from '@playwright/test';
import { assertWebE2eEnvCanUsePlaintextFixture } from './scripts/web-e2e-env.mjs';
import {
  DEFAULT_E2E_API_ORIGIN,
  resolveE2eApiOrigin,
  resolveE2eWebOrigin,
} from './e2e/web/support/api-origin.ts';

if (process.env.NO_COLOR !== undefined) {
  delete process.env.NO_COLOR;
  process.env.FORCE_COLOR ??= '0';
}

process.env.PLAYWRIGHT_BROWSERS_PATH ??= path.join(process.cwd(), '.playwright-browsers');
process.env.PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS ??= '15000';
// Clean-install specs run on Fastify when this is unset.
if (!process.env.PUNTOVIVO_RS_BIN?.trim()) {
  const binName = process.platform === 'win32' ? 'pv-trpc.exe' : 'pv-trpc';
  process.env.PUNTOVIVO_RS_BIN = path.join('rust', 'target', 'debug', binName);
}
assertWebE2eEnvCanUsePlaintextFixture(process.cwd());
delete process.env.PUNTOVIVO_DB_KEY;

const apiOrigin = resolveE2eApiOrigin(process.env.PUNTOVIVO_E2E_API_ORIGIN, DEFAULT_E2E_API_ORIGIN);
const apiPort = new URL(apiOrigin).port;
const webPort = process.env.PUNTOVIVO_E2E_WEB_PORT?.trim() || '5173';
const webOriginUrl = new URL(resolveE2eWebOrigin(apiOrigin));
webOriginUrl.port = webPort;
const webOrigin = webOriginUrl.origin;
const webHost = webOriginUrl.hostname;
process.env.PUNTOVIVO_E2E_API_ORIGIN = apiOrigin;
const e2eDbPath = path.resolve(process.cwd(), 'packages/server/data/local.db');

const webServerEnv = Object.fromEntries(
  Object.entries({
    ...process.env,
    DATABASE_URL: e2eDbPath,
    PUNTOVIVO_DB_PATH: e2eDbPath,
    NODE_ENV: 'development',
    PUNTOVIVO_RUNTIME_ENV: 'development',
    PUNTOVIVO_AUTHORITY_MODE: 'device_local',
    PUNTOVIVO_BIND_HOST: '127.0.0.1',
    PUNTOVIVO_BIND_PORT: apiPort,
    CORS_ORIGIN: `http://localhost:3000,http://localhost:5173,http://127.0.0.1:3000,http://127.0.0.1:5173,${webOrigin},http://127.0.0.1:${webPort}`,
    PUNTOVIVO_E2E: '1',
    PUNTOVIVO_EXTERNAL_ORDER_KEY: randomBytes(32).toString('hex'),
    PUNTOVIVO_GLOBAL_RATE_LIMIT_MAX: '10000',
  }).filter((entry): entry is [string, string] => typeof entry[1] === 'string')
);

export default defineConfig({
  testDir: './e2e/web',
  fullyParallel: true,
  workers: 1,
  globalSetup: './e2e/web/global-setup.ts',
  outputDir: 'test-results/playwright-web-rust',
  reporter: [['list'], ['html', { open: 'never', outputFolder: 'playwright-report/web-rust' }]],
  timeout: 60_000,
  retries: 0,
  expect: {
    timeout: 10_000,
  },
  use: {
    baseURL: webOrigin,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    video: 'retain-on-failure',
  },
  projects: [
    {
      name: 'chromium',
      use: {
        ...devices['Desktop Chrome'],
      },
    },
  ],
  webServer: [
    {
      command: 'node scripts/start-rust-strangler.mjs',
      env: webServerEnv,
      url: `http://127.0.0.1:${apiPort}/api/health`,
      reuseExistingServer: false,
      gracefulShutdown: { signal: 'SIGTERM', timeout: 3_000 },
      timeout: 120_000,
    },
    {
      command: `pnpm --filter @puntovivo/web exec vite --host ${webHost} --port ${webPort} --strictPort`,
      env: {
        VITE_API_URL: apiOrigin,
        NODE_ENV: 'development',
        PUNTOVIVO_RUNTIME_ENV: 'development',
      },
      url: `${webOrigin}/login`,
      reuseExistingServer: false,
      gracefulShutdown: { signal: 'SIGTERM', timeout: 2_000 },
      timeout: 120_000,
    },
  ],
});
