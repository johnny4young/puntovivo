import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const smoke = readFileSync(new URL('./run-desktop-smoke.mjs', import.meta.url), 'utf8');
const linuxSmoke = readFileSync(new URL('./run-linux-desktop-smoke.mjs', import.meta.url), 'utf8');
const linuxPortal = readFileSync(new URL('./linux-smoke-portal.py', import.meta.url), 'utf8');

test('packaged runtime smoke waits for Electron before cleaning its profile', () => {
  assert.match(smoke, /import \{ extractFile, listPackage \} from '@electron\/asar'/);
  assert.match(smoke, /listPackage\(asar, \{ isPack: false \}\)/);
  assert.match(smoke, /extractFile\(asar, entryPath\)/);
  assert.match(smoke, /FORBIDDEN_PRODUCTION_MARKERS/);
  assert.doesNotMatch(smoke, /@electron.*asar.*bin.*asar\.(?:js|mjs)/);
  assert.match(smoke, /child\.once\('exit', \(\) => \{/);
  assert.match(smoke, /child\.kill\('SIGTERM'\)/);
  assert.match(smoke, /child\.kill\('SIGKILL'\)/);
  assert.match(smoke, /maxRetries: 10/);
  assert.match(smoke, /retryDelay: 100/);
  assert.match(smoke, /WARN: could not remove temporary profile/);
  assert.match(smoke, /for \(const mod of \['better-sqlite3', 'argon2'\]\)/);
  assert.doesNotMatch(smoke, /\['better-sqlite3', 'argon2', 'bindings'\]/);
});

test('packaged renderer smoke proves the preload bridge and a data-backed login', () => {
  assert.match(smoke, /--renderer/);
  assert.match(smoke, /--remote-debugging-address=127\.0\.0\.1/);
  assert.match(smoke, /chromium\.connectOverCDP/);
  assert.match(smoke, /waitForRendererReadyTarget/);
  assert.match(smoke, /\/json\/list/);
  assert.match(smoke, /target\.url\.includes\('#\/login'\)/);
  assert.doesNotMatch(smoke, /\/json\/version/);
  assert.match(smoke, /AbortSignal\.timeout\(500\)/);
  assert.match(smoke, /PUNTOVIVO_E2E: '1'/);
  assert.match(smoke, /PUNTOVIVO_BIND_PORT: String\(serverPort\)/);
  assert.match(smoke, /classifyElectronStdoutLine/);
  // Stderr goes through one run classifier so bounded diagnostics are counted
  // across the whole process run; the stateless per-line call would accept a
  // repeated diagnostic without limit.
  assert.match(smoke, /const stderrClassifier = createElectronStderrClassifier\(\);/);
  assert.match(smoke, /stderrClassifier\.classify\(line\) === 'unexpected'/);
  assert.match(smoke, /stderrClassifier\s*\.exceededLimits\(\)/);
  assert.doesNotMatch(smoke, /classifyElectronStderrLine\(/);
  assert.match(smoke, /packaged process emitted unexpected warning\/error output/);
  assert.match(smoke, /PUNTOVIVO_DB_KEY: randomBytes\(32\)\.toString\('hex'\)/);
  assert.match(smoke, /AUTO_UPDATE: 'false'/);
  assert.match(smoke, /--use-mock-keychain/);
  assert.match(smoke, /--password-store=gnome-libsecret/);
  assert.doesNotMatch(smoke, /--password-store=basic/);
  assert.match(smoke, /--disable-gpu/);
  assert.match(smoke, /\.dbkey\.enc/);
  assert.match(smoke, /leakedE2eMethods/);
  assert.doesNotMatch(smoke, /KEY_STORE_GATED|keyGated/);
  assert.match(smoke, /Boolean\(window\.electron\)/);
  assert.match(smoke, /Boolean\(window\.api\)/);
  // First use is an installation claim with harness-chosen credentials: no
  // seeded administrator exists, and nothing is read from process output.
  assert.doesNotMatch(smoke, /admin@localhost/);
  assert.doesNotMatch(smoke, /waitForFirstRunPassword|Password:\\s\+\(/);
  assert.match(smoke, /from '\.\/lib\/packaged-first-use-journey\.mjs'/);
  assert.match(smoke, /const owner = createSmokeOwnerCredentials\(\)/);
  assert.match(smoke, /CREDENTIAL_BANNER\.test\(output\)/);
  assert.match(smoke, /today's sales\|ventas de hoy/);
  assert.match(smoke, /company-tab-readiness/);
  assert.match(smoke, /aria-current/);
  assert.match(smoke, /\\\[Database\\\] Password:/);
  assert.match(smoke, /Installation code:/);
  assert.match(smoke, /\[Redacted\]/);

  const rendererJourney = smoke.slice(
    smoke.indexOf('async function verifyPackagedRenderer()'),
    smoke.indexOf("child.stdout.on('data'")
  );
  assert.doesNotMatch(
    rendererJourney,
    /browser(?:\?|\.)\.close\(/,
    'closing a connected CDP Browser shuts down the remote Electron process'
  );
  assert.match(rendererJourney, /exit then closes the CDP transport/);
  assert.doesNotMatch(rendererJourney, /window\.electron\?\.requestE2eAppQuit\?\.\(\)/);
  assert.match(rendererJourney, /page && process\.platform === 'win32'/);
  assert.match(rendererJourney, /window\.close\(\)/);
  assert.match(rendererJourney, /gracefulQuitRequested: true/);
  const inOrder = [
    'const requests = trackRendererRequests(page)',
    "page.locator('#setup-businessName')",
    'leakedE2eMethods',
    'claimInstallation(page, owner',
    'signBackIn(page, owner',
    'company-tab-readiness',
    'settleRenderer(page, requests)',
    'renderer OK',
    'window.close()',
  ].map(marker => rendererJourney.indexOf(marker));
  assert.ok(
    inOrder.every(
      (position, index) => position !== -1 && (index === 0 || position > inOrder[index - 1])
    ),
    'track requests before driving, claim, sign back in, check the landing, then settle before any shutdown'
  );
  assert.ok(
    rendererJourney.lastIndexOf('finish(rendererError)') >
      rendererJourney.indexOf('chromium.connectOverCDP'),
    'the owned Electron child must remain the sole shutdown authority'
  );
  assert.match(smoke, /if \(gracefulQuitRequested\) return/);
});

test('Linux smoke supplies a deterministic portal instead of filtering its diagnostics', () => {
  assert.match(linuxSmoke, /spawn\('gnome-keyring-daemon', \['--unlock', '--components=secrets'\]/);
  assert.match(linuxSmoke, /await unlockKeyring\(\)/);
  assert.match(linuxSmoke, /spawn\('python3', \[portalScript\]/);
  assert.match(linuxSmoke, /await verifyPortalContract\(\)/);
  assert.match(linuxSmoke, /--verify-contract/);
  assert.match(linuxSmoke, /await runSmoke\(packagedPath, false, keyringEnv\)/);
  assert.match(linuxSmoke, /await runSmoke\(packagedPath, true, keyringEnv\)/);
  assert.match(linuxSmoke, /Linux smoke portal emitted unexpected stderr output/);
  assert.doesNotMatch(linuxSmoke, /warning.*allow|ignore.*warning|suppress/i);

  assert.match(linuxPortal, /org\.freedesktop\.host\.portal\.Registry/);
  assert.match(linuxPortal, /org\.freedesktop\.portal\.Settings/);
  assert.match(linuxPortal, /org\.freedesktop\.portal\.FileChooser/);
  assert.match(linuxPortal, /@dbus\.service\.method/);
  assert.match(linuxPortal, /sender_keyword="sender"/);
  assert.match(linuxPortal, /dbus\.UInt32\(0, variant_level=2\)/);
  assert.match(linuxPortal, /color_scheme\.variant_level != 2/);
  assert.match(linuxPortal, /read_all_color_scheme\.variant_level != 1/);
  assert.match(linuxPortal, /settings_version\.variant_level != 1/);
  assert.doesNotMatch(linuxPortal, /FLATPAK_SANDBOX_DIR|SNAP/);
});
