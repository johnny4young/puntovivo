import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

// First-owner web/Electron journeys prove the behavior. This portable copy
// contract prevents the helper from recommending a nonexistent default login.
test('setup guidance distinguishes first ownership from an explicitly seeded demo', () => {
  const script = readFileSync(new URL('./check-setup.sh', import.meta.url), 'utf8');
  assert.match(script, /A new installation has no default administrator or password/);
  assert.match(script, /create the business and its owner/);
  assert.match(script, /private installation code from the local server startup output/);
  assert.match(script, /Electron: complete setup in the main application window/);
  assert.match(script, /Existing installations: sign in with an account already created/);
  assert.match(script, /Explicit demo\/test seeds are separate/);
  assert.doesNotMatch(script, /admin@localhost|Admin123!Dev|Default Login:/);
});

const repoRoot = new URL('..', import.meta.url);
const scriptPath = new URL('./check-setup.sh', import.meta.url).pathname;
const rootManifest = readFileSync(new URL('package.json', repoRoot), 'utf8');
const nodeRange = JSON.parse(rootManifest).engines.node;
const floorVersion = nodeRange.replace(/^>=/, 'v');

// Runs the diagnostic in a scratch checkout with node -v, pnpm and curl stubbed
// out, so the outcome depends only on the files each case lays down.
function runCheckSetup({
  electron = 'absent',
  nativeOk = true,
  nodeVersion = floorVersion,
  manifest = rootManifest,
}) {
  const dir = mkdtempSync(join(tmpdir(), 'check-setup-'));
  try {
    const bin = join(dir, 'bin');
    mkdirSync(bin);
    mkdirSync(join(dir, 'scripts'));
    mkdirSync(join(dir, 'node_modules', 'electron', 'dist'), { recursive: true });
    const stub = (name, body) => {
      writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`);
      chmodSync(join(bin, name), 0o755);
    };
    writeFileSync(join(dir, 'package.json'), manifest);
    stub(
      'node',
      `[ "$1" = "-v" ] && { echo '${nodeVersion}'; exit 0; }\nexec "${process.execPath}" "$@"`
    );
    stub('pnpm', '[ "$1" = "-v" ] && echo 11.7.0; exit 0');
    stub('curl', 'exit 7');
    writeFileSync(
      join(dir, 'scripts', 'ensure-native-runtime.mjs'),
      `process.exit(${nativeOk ? 0 : 1});\n`
    );
    if (electron !== 'absent') {
      writeFileSync(join(dir, 'node_modules', 'electron', 'path.txt'), 'electron');
    }
    if (electron === 'installed') {
      writeFileSync(join(dir, 'node_modules', 'electron', 'dist', 'electron'), '');
    }
    const result = spawnSync('bash', [scriptPath], {
      cwd: dir,
      encoding: 'utf8',
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    });
    return {
      status: result.status,
      failures: result.stdout.match(/^✗.*$/gm) ?? [],
      nodeLines: result.stdout.match(/^[✓⚠✗] .*Node\.js.*$/gmu) ?? [],
      stdout: result.stdout,
    };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const posixOnly = { skip: process.platform === 'win32' && 'bash diagnostic' };

test('a fresh install with nothing launched yet passes with informational notes', posixOnly, () => {
  const run = runCheckSetup({ electron: 'absent' });
  assert.deepEqual(run.failures, []);
  assert.equal(run.status, 0);
  assert.match(run.stdout, /ℹ Electron runtime not prepared yet/);
  assert.match(run.stdout, /ℹ Backend server not running/);
  assert.match(run.stdout, /ℹ Frontend server not running/);
});

test('a prepared Electron runtime is reported as installed', posixOnly, () => {
  const run = runCheckSetup({ electron: 'installed' });
  assert.equal(run.status, 0);
  assert.match(run.stdout, /✓ Electron runtime installed/);
});

test('path.txt without its executable is a failure', posixOnly, () => {
  const run = runCheckSetup({ electron: 'broken' });
  assert.equal(run.status, 1);
  assert.match(run.failures.join('\n'), /Electron runtime incomplete/);
});

test('an unusable SQLite binding fails the diagnostic', posixOnly, () => {
  const run = runCheckSetup({ electron: 'absent', nativeOk: false });
  assert.equal(run.status, 1);
  assert.match(run.failures.join('\n'), /better-sqlite3/);
});

for (const nodeVersion of [
  'v26.15.0',
  'v26.9.0',
  'v26.15.1-rc.1',
  'v27.0.0-alpha.0.3.0',
  'not-a-version',
]) {
  test(`Node ${nodeVersion} fails the diagnostic`, posixOnly, () => {
    const run = runCheckSetup({ nodeVersion });
    assert.equal(run.nodeLines.length, 1);
    assert.match(run.nodeLines[0], /^✗/);
    assert.ok(run.nodeLines[0].includes(nodeVersion));
    assert.equal(run.status, 1);
    assert.match(run.stdout, /Quick Start Commands/);
  });
}

test('a manifest without a Node floor fails instead of passing unchecked', posixOnly, () => {
  const run = runCheckSetup({ manifest: '{}\n' });
  assert.equal(run.nodeLines.length, 1);
  assert.match(run.nodeLines[0], /^✗/);
  assert.equal(run.status, 1);
});

for (const nodeVersion of ['v26.15.1', 'v26.16.0', 'v27.0.0']) {
  test(`Node ${nodeVersion} meets the floor`, posixOnly, () => {
    const run = runCheckSetup({ nodeVersion });
    assert.deepEqual(run.nodeLines, [`✓ Node.js: ${nodeVersion}`]);
    assert.equal(run.status, 0);
  });
}

test('an older Node major warns without failing the diagnostic', posixOnly, () => {
  const run = runCheckSetup({ nodeVersion: 'v24.24.0' });
  assert.equal(run.nodeLines.length, 1);
  assert.match(run.nodeLines[0], /^⚠.*v24\.24\.0/);
  assert.deepEqual(run.failures, []);
  assert.equal(run.status, 0);
});

test('every manifest, setup guide and badge declares the root Node floor', () => {
  const read = path => readFileSync(new URL(path, repoRoot), 'utf8');
  const manifests = execFileSync('git', ['ls-files', '*package.json'], {
    cwd: repoRoot,
    encoding: 'utf8',
  })
    .trim()
    .split('\n');
  const declared = manifests
    .map(path => [path, JSON.parse(read(path)).engines?.node])
    .filter(([, range]) => range !== undefined);
  assert.ok(declared.length >= 5, `only ${declared.length} manifests declare engines.node`);
  for (const [path, range] of declared) {
    assert.equal(range, nodeRange, `${path} must declare the root Node floor`);
  }
  for (const doc of ['README.md', 'README.en.md', 'CONTRIBUTING.md', 'CONTRIBUTING.en.md']) {
    assert.ok(read(doc).includes(`Node.js \`${nodeRange}\``), `${doc} must name ${nodeRange}`);
  }
  for (const doc of ['README.md', 'README.en.md']) {
    const badge = `badge/node-${encodeURIComponent(nodeRange)}-`;
    assert.ok(read(doc).includes(badge), `${doc} badge must name ${nodeRange}`);
  }
});

test('setup guides name the pnpm version pinned in packageManager', () => {
  const read = path => readFileSync(new URL(path, repoRoot), 'utf8');
  const version = JSON.parse(read('package.json')).packageManager.replace(/^pnpm@/, '');
  for (const doc of ['README.md', 'README.en.md', 'CONTRIBUTING.md', 'CONTRIBUTING.en.md']) {
    assert.ok(read(doc).includes(`pnpm \`${version}\``), `${doc} must name pnpm ${version}`);
  }
});
