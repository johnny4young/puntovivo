#!/usr/bin/env node
/**
 * Packaged-desktop smoke test (mirrors Lingua's smoke:desktop:packaged).
 *
 * Boots the PACKAGED Electron app and asserts it launches far enough to prove
 * the vite-externalized native modules (better-sqlite3, argon2), PDF.js worker,
 * and their runtime closure actually shipped in the bundle. This check was
 * missing when the packaged app silently lacked node_modules and could never
 * require('better-sqlite3') — a regression component/unit tests cannot catch.
 *
 * Usage:
 *   node scripts/run-desktop-smoke.mjs --against-packaged <dir|.app>
 *
 * Success = the app process starts, emits "electron runtime detected", reaches
 * the embedded-server start, and logs NO native/module load failure
 * (MODULE_NOT_FOUND / dlopen / NODE_MODULE_VERSION). The smoke injects an
 * ephemeral SQLCipher key so it never reads or writes the operator's OS
 * keychain; safeStorage behavior is covered by dedicated hermetic tests.
 *
 * @module scripts/run-desktop-smoke
 */
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, readdirSync, rmSync } from 'node:fs';
import { createServer } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { extractFile, listPackage } from '@electron/asar';
import { chromium } from '@playwright/test';
import {
  classifyElectronStdoutLine,
  createElectronStderrClassifier,
} from './electron-process-log-policy.mjs';
import { resolvePackagedBinary } from './lib/packaged-binary.mjs';
import {
  CREDENTIAL_BANNER,
  claimInstallation,
  createSmokeOwnerCredentials,
  settleRenderer,
  signBackIn,
  trackRendererRequests,
} from './lib/packaged-first-use-journey.mjs';

const APP_NAME = 'Puntovivo';
const TIMEOUT_MS = Number(process.env.PUNTOVIVO_SMOKE_TIMEOUT_MS) || 75_000;
const RENDERER_TIMEOUT_MS = Number(process.env.PUNTOVIVO_RENDERER_SMOKE_TIMEOUT_MS) || 90_000;
const VERIFY_RENDERER = process.argv.includes('--renderer');

const FORBIDDEN_PRODUCTION_MARKERS = [
  'e2e:request-app-quit',
  'e2e:simulate-downloaded-app-update',
  'e2e:evaluate-app-update-candidate',
  'e2e:was-app-update-restart-requested',
  'e2e:crash-server-worker',
  'e2e:exhaust-server-worker-heap',
  'PUNTOVIVO_SOAK',
];

const FATAL = [
  /Cannot find module/i,
  /MODULE_NOT_FOUND/,
  /ERR_DLOPEN_FAILED/,
  /NODE_MODULE_VERSION/,
  /dlopen\(/i,
  /was compiled against a different Node\.js version/i,
];
const LAUNCHED = /electron runtime detected/i;
const SERVER_ATTEMPT = /embedded server/i;
const SERVER_UP = /listening on|server (started|ready|listening)/i;
function fail(message) {
  console.error(`[desktop-smoke] FAIL: ${message}`);
  process.exit(1);
}

function findInput() {
  const idx = process.argv.indexOf('--against-packaged');
  if (idx === -1 || !process.argv[idx + 1]) {
    fail('pass --against-packaged <dir or .app>');
  }
  return path.resolve(process.argv[idx + 1]);
}

async function reserveLoopbackPort() {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      const port = typeof address === 'object' && address ? address.port : null;
      server.close(error => {
        if (error) reject(error);
        else if (port === null) reject(new Error('could not reserve a renderer smoke port'));
        else resolve(port);
      });
    });
  });
}

function redactSensitiveOutput(value) {
  return value
    .replace(/(\[Database\] Password:\s+)\S+/g, '$1[Redacted]')
    .replace(/(Installation code:\s+)\S+/g, '$1[Redacted]');
}

/** Shallow BFS for a dir (or file) whose basename matches, skipping into .app. */
/** Walk a dir (bounded) and report whether any *.node addon exists under it. */
function hasNodeAddon(dir) {
  if (!existsSync(dir)) return false;
  const queue = [dir];
  let depth = 0;
  while (queue.length && depth < 8) {
    const next = [];
    for (const d of queue) {
      let entries;
      try {
        entries = readdirSync(d, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const e of entries) {
        if (e.isFile() && e.name.endsWith('.node')) return true;
        if (e.isDirectory()) next.push(path.join(d, e.name));
      }
    }
    queue.length = 0;
    queue.push(...next);
    depth += 1;
  }
  return false;
}

/**
 * Definitive native-presence check (no display or OS key store needed): the
 * exact regression is plugin-vite stripping node_modules so the vite-external
 * natives never ship. Assert they are in app.asar and their .node is unpacked.
 */
function checkStructure(binary) {
  const resources =
    process.platform === 'darwin'
      ? path.join(path.dirname(path.dirname(binary)), 'Resources')
      : path.join(path.dirname(binary), 'resources');
  const asar = path.join(resources, 'app.asar');
  const unpacked = path.join(resources, 'app.asar.unpacked');
  if (!existsSync(asar)) fail(`app.asar not found at ${asar}`);

  // Use @electron/asar's public API rather than its CLI file layout. The v4
  // package renamed bin/asar.js to bin/asar.mjs; importing listPackage keeps
  // this smoke stable across that packaging-only change.
  const rawEntries = listPackage(asar, { isPack: false }).map(entry =>
    entry.replace(/\\/g, '/').replace(/^\/+/, '')
  );
  const entries = rawEntries.join('\n');
  // SQLite v13 resolves its target-specific Node-API prebuild directly and no
  // longer depends on the legacy `bindings` package. Requiring that obsolete
  // transitive dependency here would reject a healthy v13 package.
  for (const mod of ['better-sqlite3', 'argon2']) {
    if (!entries.includes(`node_modules/${mod}/`)) {
      fail(`app.asar is missing node_modules/${mod} (vite-externalized native not bundled)`);
    }
  }
  if (!entries.includes('.vite/build/pdf.worker.mjs')) {
    fail('app.asar is missing the bundled PDF.js worker');
  }
  if (!entries.includes('.vite/build/server-worker.cjs')) {
    fail('app.asar is missing the embedded server worker');
  }
  if (!entries.includes('.vite/build/backup-worker.cjs')) {
    fail('app.asar is missing the backup worker');
  }
  if (!hasNodeAddon(path.join(unpacked, 'node_modules', 'better-sqlite3'))) {
    fail('better_sqlite3.node was not unpacked into app.asar.unpacked');
  }
  const bundledCjs = rawEntries.filter(
    entry => entry.startsWith('.vite/') && entry.endsWith('.cjs')
  );
  if (bundledCjs.length === 0) {
    fail('app.asar contains no .vite/**/*.cjs bundles');
  }
  for (const entryPath of bundledCjs) {
    const content = extractFile(asar, entryPath).toString('utf8');
    for (const marker of FORBIDDEN_PRODUCTION_MARKERS) {
      if (content.includes(marker)) {
        fail(`packaged production app.asar leaked ${marker} in ${entryPath}`);
      }
    }
  }
  console.log(
    '[desktop-smoke] structure OK: native addons, server worker, PDF.js worker and production-only bundles are packaged'
  );
}

const input = findInput();
let binary;
try {
  binary = resolvePackagedBinary(input);
} catch (error) {
  fail(error.message);
}
checkStructure(binary);

if (process.argv.includes('--structure-only')) {
  console.log('[desktop-smoke] PASS (structure-only): natives and PDF.js worker are packaged');
  process.exit(0);
}

console.log(`[desktop-smoke] launching ${binary}`);

const userDataDir = mkdtempSync(path.join(os.tmpdir(), 'puntovivo-smoke-'));
const serverPort = await reserveLoopbackPort();
const rendererPort = VERIFY_RENDERER ? await reserveLoopbackPort() : null;
const childArgs = [`--user-data-dir=${userDataDir}`];
// Keep safeStorage isolated inside the disposable profile: macOS uses its mock
// keychain, Linux uses the unlocked gnome-keyring from run-linux-desktop-smoke,
// and Windows seals per-profile DPAPI state inside userDataDir.
if (process.platform === 'darwin') childArgs.push('--use-mock-keychain');
if (process.platform === 'linux') {
  childArgs.push('--password-store=gnome-libsecret', '--disable-gpu', '--disable-software-rasterizer');
}
if (rendererPort !== null) {
  childArgs.push(`--remote-debugging-port=${rendererPort}`, '--remote-debugging-address=127.0.0.1');
}
const child = spawn(binary, childArgs, {
  env: {
    ...process.env,
    ELECTRON_ENABLE_LOGGING: '1',
    ELECTRON_DISABLE_GPU: '1',
    // Negative security probe: production builds must ignore these env vars,
    // withhold every e2e:* preload method, and seal a real safeStorage envelope.
    PUNTOVIVO_E2E: '1',
    PUNTOVIVO_BIND_PORT: String(serverPort),
    PUNTOVIVO_DB_KEY: randomBytes(32).toString('hex'),
    // Update transport has separate contract tests. A --dir validation bundle
    // intentionally has no app-update.yml and must not perform network I/O.
    AUTO_UPDATE: 'false',
  },
  stdio: ['ignore', 'pipe', 'pipe'],
});

let output = '';
let stdoutOutput = '';
let stderrOutput = '';
const seen = { launched: false, serverAttempt: false, serverUp: false };
let done = false;
let completed = false;

function scan(chunk) {
  output += chunk;
  if (LAUNCHED.test(chunk)) seen.launched = true;
  if (SERVER_ATTEMPT.test(chunk)) seen.serverAttempt = true;
  if (SERVER_UP.test(chunk)) seen.serverUp = true;
  for (const re of FATAL) {
    if (re.test(chunk)) {
      finish(`native/module load failure: ${re}`);
      return;
    }
  }
  // Enough signal to call the runtime-only smoke. Renderer mode additionally
  // proves that the packaged web assets + preload bridge load, the first-use
  // claim creates an owner, and that owner signs back in to a data-backed route.
  if (seen.launched && seen.serverUp) {
    if (!VERIFY_RENDERER) {
      finish(null);
    }
  }
}

async function waitForRendererReadyTarget(endpoint) {
  const deadline = Date.now() + RENDERER_TIMEOUT_MS;
  while (Date.now() < deadline) {
    try {
      // The DevTools port becomes reachable before Electron finishes
      // initializing the sandboxed preload. Attaching during that gap can
      // produce binding.startupData=null in Electron's sandbox bundle even
      // though the real application later loads. Wait for the first-run route
      // and title so CDP observes a stable renderer instead of creating that
      // false, intermittent failure.
      const response = await fetch(`${endpoint}/json/list`, {
        signal: AbortSignal.timeout(500),
      });
      if (response.ok) {
        const targets = await response.json();
        if (
          Array.isArray(targets) &&
          targets.some(
            target =>
              target?.type === 'page' &&
              typeof target.url === 'string' &&
              target.url.startsWith('puntovivo-app:') &&
              target.url.includes('#/login') &&
              typeof target.title === 'string' &&
              target.title.length > 0
          )
        ) {
          return;
        }
      }
    } catch {
      // Electron has not exposed a fully initialized renderer yet.
    }
    await new Promise(resolve => setTimeout(resolve, 200));
  }
  throw new Error('timed out waiting for the packaged renderer to finish initialization');
}

async function verifyPackagedRenderer() {
  const endpoint = `http://127.0.0.1:${rendererPort}`;
  let rendererError = null;
  let page = null;
  try {
    await waitForRendererReadyTarget(endpoint);
    const browser = await chromium.connectOverCDP(endpoint);
    const context = browser.contexts()[0];
    if (!context) throw new Error('packaged renderer did not expose a browser context');
    page =
      context.pages().find(candidate => candidate.url().startsWith('puntovivo-app:')) ??
      context.pages()[0] ??
      (await context.waitForEvent('page', { timeout: RENDERER_TIMEOUT_MS }));
    // Count requests before driving anything, so shutdown can wait for them.
    const requests = trackRendererRequests(page);

    // A fresh packaged install has no owner, so the login route resolves to
    // the first-use setup form. The ordinary sign-in form renders briefly while
    // setup status loads, which is why its email field is not a readiness signal.
    await page.locator('#setup-businessName').waitFor({
      state: 'visible',
      timeout: RENDERER_TIMEOUT_MS,
    });
    const bridge = await page.evaluate(async () => ({
      electron: Boolean(window.electron),
      api: Boolean(window.api),
      serverUrl: await window.electron?.getServerUrl?.(),
      leakedE2eMethods: [
        'requestE2eAppQuit',
        'crashServerWorkerForE2e',
        'exhaustServerWorkerHeapForE2e',
        'simulateDownloadedAppUpdateForE2e',
        'evaluateAppUpdateCandidateForE2e',
        'wasAppUpdateRestartRequestedForE2e',
      ].filter(
        name =>
          typeof window.electron?.[name] !== 'undefined' ||
          typeof window.api?.[name] !== 'undefined'
      ),
    }));
    if (
      !bridge.electron ||
      !bridge.api ||
      !/^http:\/\/127\.0\.0\.1:\d+$/.test(bridge.serverUrl ?? '')
    ) {
      throw new Error(
        'packaged preload bridge is missing or returned an invalid embedded-server URL'
      );
    }
    if (bridge.leakedE2eMethods.length > 0) {
      throw new Error(
        `packaged production preload exposed E2E methods: ${bridge.leakedE2eMethods.join(', ')}`
      );
    }

    // The harness owns these credentials. Main injects the one-use setup
    // capability, so the claim also proves the trusted packaged-origin check.
    const owner = createSmokeOwnerCredentials();
    await claimInstallation(page, owner, { timeoutMs: 30_000 });
    await signBackIn(page, owner, { timeoutMs: 30_000 });
    if (page.url().includes('/company')) {
      const readinessTab = page.getByTestId('company-tab-readiness');
      await readinessTab.waitFor({ state: 'visible', timeout: 30_000 });
      if ((await readinessTab.getAttribute('aria-current')) !== 'page') {
        throw new Error('first-run company landing did not activate the readiness tab');
      }
    } else {
      await page
        .getByText(/today's sales|ventas de hoy/i)
        .first()
        .waitFor({ state: 'visible', timeout: 30_000 });
    }

    // Shut down only after the landing stops painting and loading; see settleRenderer.
    await settleRenderer(page, requests);
    console.log(
      '[desktop-smoke] renderer OK: preload bridge, first-use claim, owner sign-in, and data-backed landing'
    );
  } catch (error) {
    rendererError = `packaged renderer journey failed: ${error.message}`;
  }

  // Playwright exposes no public disconnect operation for a Browser returned
  // by connectOverCDP(). Browser.close() sends Browser.close to Electron and
  // tears down the GPU surface abruptly on headless Linux. Production builds
  // ship without e2e:* IPC, so Windows closes the single main window (with
  // closeToTray=false on a fresh profile, triggering window-all-closed ->
  // app.quit() before userDataDir cleanup) while macOS and Linux exit via the
  // owned-process SIGTERM path; child exit then closes the CDP transport.
  if (page && process.platform === 'win32') {
    try {
      await page.evaluate(() => window.close());
      finish(rendererError, { gracefulQuitRequested: true });
      return;
    } catch (error) {
      rendererError ??= `packaged graceful shutdown failed: ${error.message}`;
    }
  }
  finish(rendererError);
}

child.stdout.on('data', d => {
  const chunk = d.toString();
  stdoutOutput += chunk;
  scan(chunk);
});
child.stderr.on('data', d => {
  const chunk = d.toString();
  stderrOutput += chunk;
  scan(chunk);
});

const timer = setTimeout(
  () => finish('timed out before the app reached a boot milestone'),
  VERIFY_RENDERER ? RENDERER_TIMEOUT_MS : TIMEOUT_MS
);

// Do not attach until the packaged renderer has reached its stable first-run
// route. Electron exposes the DevTools port before its sandbox preload has
// startup data, and an eager CDP attach can intermittently trip that boundary.
if (VERIFY_RENDERER) {
  void verifyPackagedRenderer();
}

function removeUserDataBestEffort() {
  try {
    rmSync(userDataDir, {
      recursive: true,
      force: true,
      maxRetries: 10,
      retryDelay: 100,
    });
  } catch (error) {
    // Windows can keep Chromium profile files locked briefly after the parent
    // exits. Cleanup hygiene must not turn a valid runtime smoke into a false
    // failure; the runner will also reclaim its temporary directory.
    console.warn(
      `[desktop-smoke] WARN: could not remove temporary profile ${userDataDir}: ${error.message}`
    );
  }
}

function complete(error) {
  if (completed) return;
  completed = true;
  const sealedKeyEnvelopePath = path.join(userDataDir, 'data', '.dbkey.enc');
  const createdSealedKeyEnvelope = existsSync(sealedKeyEnvelopePath);
  removeUserDataBestEffort();
  if (!error && !createdSealedKeyEnvelope) {
    error =
      'packaged production build did not create a safeStorage envelope (.dbkey.enc); decoy PUNTOVIVO_DB_KEY may have been honored';
  }
  // A packaged first run must never print a credential. This fails even a
  // journey that otherwise passed, in both smoke modes.
  if (!error && CREDENTIAL_BANNER.test(output)) {
    error = 'packaged process printed a credential banner to its output';
  }
  if (!error) {
    // One classifier for the whole run, so a benign diagnostic that repeats
    // past its limit fails the smoke instead of hiding a persistent failure.
    const stderrClassifier = createElectronStderrClassifier();
    const unexpectedOutput = [
      ...stdoutOutput
        .split(/\r?\n/)
        .filter(line => classifyElectronStdoutLine(line) === 'unexpected'),
      ...stderrOutput
        .split(/\r?\n/)
        .filter(line => stderrClassifier.classify(line) === 'unexpected'),
    ];
    if (unexpectedOutput.length > 0) {
      const repeated = stderrClassifier
        .exceededLimits()
        .map(
          ({ description, count, limit }) =>
            `${description} appeared ${count} times; a benign run logs at most ${limit}`
        );
      error =
        `packaged process emitted unexpected warning/error output:\n` +
        redactSensitiveOutput([...repeated, ...unexpectedOutput.slice(-25)].join('\n'));
    }
  }
  if (error) {
    console.error('[desktop-smoke] --- captured output (tail) ---');
    console.error(redactSensitiveOutput(output).split('\n').slice(-25).join('\n'));
    console.error(`[desktop-smoke] FAIL: ${error}`);
    process.exit(1);
  }
  const mode = VERIFY_RENDERER ? 'renderer journey completed' : 'server up';
  console.log(`[desktop-smoke] PASS: app launched, natives loaded, ${mode}`);
  process.exit(0);
}

function finish(error, { gracefulQuitRequested = false } = {}) {
  if (done) return;
  done = true;
  clearTimeout(timer);

  if (child.exitCode !== null || child.signalCode !== null) {
    complete(error);
    return;
  }

  // Wait for Electron to release its profile before cleanup. This matters on
  // Windows, where deleting the directory immediately after child.kill() can
  // throw EPERM while Chromium helpers still hold files open.
  const forceTimer = setTimeout(() => {
    child.kill('SIGKILL');
    const cleanupTimer = setTimeout(() => complete(error), 1_000);
    cleanupTimer.unref();
  }, 5_000);
  forceTimer.unref();
  child.once('exit', () => {
    clearTimeout(forceTimer);
    complete(error);
  });

  // The test-only preload IPC has already scheduled app.quit(), which drains
  // the embedded server and SQLite through the production lifecycle. Sending
  // SIGTERM here would create a second competing shutdown and surface OS/GPU
  // teardown errors after a successful journey.
  if (gracefulQuitRequested) return;

  try {
    if (!child.kill('SIGTERM')) complete(error);
  } catch {
    complete(error);
  }
}

child.on('error', err => finish(`failed to spawn: ${err.message}`));
child.on('exit', (code, signal) => {
  if (done) return;
  finish(`app exited early (code=${code} signal=${signal}) before a boot milestone`);
});
