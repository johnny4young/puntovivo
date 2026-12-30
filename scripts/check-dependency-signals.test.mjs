import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import path from 'node:path';

import { isExactRegistryOverride, validateReviewWindow } from './lib/exact-override-policy.mjs';
import {
  EXACT_VERSION,
  parseWorkspacePackageExtensionSelectors,
  parseWorkspacePackageExtensionTargets,
  readWorkspaceSection,
} from './lib/workspace-manifest.mjs';

const require = createRequire(import.meta.url);
const workspaceManifest = readFileSync(new URL('../pnpm-workspace.yaml', import.meta.url), 'utf8');
const lockfile = readFileSync(new URL('../pnpm-lock.yaml', import.meta.url), 'utf8');
const dataTableSource = readFileSync(
  new URL('../apps/web/src/components/tables/DataTable.tsx', import.meta.url),
  'utf8'
);
const readJson = url => JSON.parse(readFileSync(url, 'utf8'));

// One patched floor per accepted major; an unlisted major fails until reviewed.
// Maintainer advisories set these, because pnpm audit misses several of them.
const PATCHED_FLOORS = {
  'brace-expansion': ['5.0.13'],
  'cross-spawn': ['7.1.1'],
  dompurify: ['3.5.0'],
  'fast-uri': ['3.1.9', '4.2.3'],
  glob: ['15.0.15'],
  'ip-address': ['10.7.4'],
  'js-yaml': ['4.3.3'],
  // Its default entry bundles brace-expansion, so this floor covers that copy too.
  minimatch: ['11.0.31'],
  'path-scurry': ['4.1.8'],
  tar: ['8.2.3'],
  undici: ['6.29.2', '7.30.4', '8.14.1'],
  ws: ['8.23.4'],
};

// Recheck the maintainer advisories before moving these dates; nothing else
// notices a floor that a newer advisory left behind.
const FLOOR_REVIEW = {
  category: 'security-floor',
  reviewedOn: '2026-12-24',
  reviewBy: '2027-01-23',
};

function isPatched(name, version) {
  if (!/^\d+\.\d+\.\d+$/u.test(version)) return false;
  const [major, minor, patch] = version.split('.').map(Number);
  return PATCHED_FLOORS[name].some(floor => {
    const [floorMajor, floorMinor, floorPatch] = floor.split('.').map(Number);
    return (
      major === floorMajor && (minor > floorMinor || (minor === floorMinor && patch >= floorPatch))
    );
  });
}

test('dependency policy replaces deprecations instead of suppressing warnings', () => {
  assert.doesNotMatch(workspaceManifest, /^allowedDeprecatedVersions:/m);
  assert.doesNotMatch(lockfile, /^\s+deprecated:/m);
  assert.match(workspaceManifest, /^\s+'app-builder-lib>plist': '3\.1\.1'$/m);
  // The version moves whenever upstream patches xmldom, so assert the
  // invariant instead of the literal: an exact pin must exist, and the
  // same-day-release waiver must name the very version that pin selects.
  // A stale waiver silently drops the age exemption for the pin in force.
  const xmldomPin = workspaceManifest.match(/^\s+'plist>@xmldom\/xmldom': '([\d.]+)'$/m);
  assert.ok(xmldomPin, 'expected an exact plist>@xmldom/xmldom override');
  assert.match(
    workspaceManifest,
    new RegExp(`^\\s+- '@xmldom/xmldom@${xmldomPin[1].replaceAll('.', '\\.')}'$`, 'm')
  );
});

test('desktop tooling no longer retains the retired proxy, cache and glob graph', () => {
  for (const name of [
    'global-agent',
    'got',
    'http-cache-semantics',
    'cacheable-request',
    'braces',
    'fast-glob',
  ]) {
    assert.doesNotMatch(lockfile, new RegExp(`^ {2}'?${name}@`, 'm'), name);
  }
  assert.doesNotMatch(workspaceManifest, /file:packages\/boolean-compat/);
});

test('deprecated lodash.isequal consumers receive a maintained equivalent call shape', () => {
  const isEqual = require('lodash.isequal');
  assert.equal(typeof isEqual, 'function');
  assert.equal(isEqual({ files: ['update.zip'] }, { files: ['update.zip'] }), true);
  assert.equal(isEqual(['sku', 'price'], ['sku', 'stock']), false);
});

test('drizzle legacy loader alias receives the audited esbuild floor', () => {
  const loaderRequire = createRequire(require.resolve('@esbuild-kit/esm-loader/package.json'));
  const esbuildPackage = loaderRequire('esbuild/package.json');

  assert.equal(esbuildPackage.version, '0.28.1');
  assert.doesNotMatch(lockfile, /^\s{2}esbuild@0\.27\.\d+:$/m);
});

test('both accessibility gates run the same axe rule engine', () => {
  // The web unit suites load axe-core directly; the browser sweep loads it
  // through the axe-core bundled inside @axe-core/playwright. Both gates share
  // one acceptance criterion, so they must resolve the same engine version:
  // a newer root axe-core alone would let a violation caught at unit level go
  // unseen by the sweep that exercises the real DOM. This invariant used to
  // live only as prose in private planning and silently broke when a
  // dependency group bumped root axe-core without its Playwright wrapper.
  // Resolve from the web workspace, because that is the package whose unit
  // suites actually load the engine — the root copy is only the type source
  // for the E2E helper and could diverge from apps/web without being what
  // runs. The wrapper's exports map does not expose ./package.json, so the
  // nested require is anchored at its exported entry instead; resolution then
  // walks up from the wrapper's own directory, exactly as its runtime import
  // would.
  const webRequire = createRequire(new URL('../apps/web/package.json', import.meta.url));
  const webAxe = webRequire('axe-core/package.json');
  const rootAxe = require('axe-core/package.json');
  const wrapperRequire = createRequire(require.resolve('@axe-core/playwright'));
  const wrapperAxe = wrapperRequire('axe-core/package.json');

  assert.equal(
    wrapperAxe.version,
    webAxe.version,
    `@axe-core/playwright bundles axe-core ${wrapperAxe.version} but the web unit suites run ${webAxe.version}; upgrade both together`
  );
  // The root copy supplies the E2E helper's result types; keep it on the same
  // engine so the sweep's types and runtime never split again.
  assert.equal(
    rootAxe.version,
    webAxe.version,
    `root axe-core ${rootAxe.version} diverges from the web workspace ${webAxe.version}`
  );
});

test('Sentry Node no longer depends on the deprecated OpenTelemetry tracing SDK', () => {
  // Resolve from the server workspace rather than the root copy hoisted for Lighthouse.
  const serverRequire = createRequire(new URL('../packages/server/package.json', import.meta.url));
  assert.match(serverRequire('@sentry/node/package.json').version, /^11\./);
  assert.doesNotMatch(lockfile, /@opentelemetry\/sdk-trace-base@/);
  assert.doesNotMatch(workspaceManifest, /'@sentry\/node@/);
});

// A selector that pins a version stops applying, silently, as soon as that
// package moves: electron-builder 26.16.1 with the old app-builder-lib@26.15.3
// selector dropped the optional electron-builder-squirrel-windows peer meta
// behind a generic peer warning. A versionless selector applies to every
// version and cannot go stale, and a pinned one must name a version the lockfile
// resolves. Lockfile keys are exact, so a range cannot be checked against them
// and is rejected with a message that says so rather than a misleading one.
function assertExtensionSelectorApplies(selector) {
  const [, name, version] = selector.match(/^((?:@[^/@\s]+\/)?[^@\s]+)(?:@(.+))?$/u) ?? [];
  assert.ok(name, `${selector} is not a package selector`);
  if (version === undefined) return;
  assert.match(
    version,
    EXACT_VERSION,
    `${selector} names a version range; pin one exact version or drop the version`
  );
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  assert.match(
    lockfile,
    new RegExp(`^ {2}'?${escaped}'?:$`, 'm'),
    `${selector} is not a resolved package, so its extension no longer applies`
  );
}

test('the packageExtensions reader fails loudly on any spelling it cannot check', () => {
  // A selector the reader skipped would silently stop being checked, so every
  // spelling pnpm accepts must parse and every other shape must throw.
  assert.deepEqual(
    parseWorkspacePackageExtensionSelectors(
      [
        'packageExtensions:',
        "  'a@1.0.0':",
        '    dependencies:',
        '# a column-0 comment inside the block',
        '  "b@2.0.0": # a trailing comment',
        '    dependencies:',
        '  c@3.0.0:  ',
        '    dependencies:',
        'overrides:',
        '  d@4.0.0: 4.0.1',
      ].join('\r\n')
    ),
    ['a@1.0.0', 'b@2.0.0', 'c@3.0.0']
  );
  for (const entry of [
    "  'a@1.0.0': { dependencies: { b: 1.0.0 } }",
    "  'a@1.0.0': inline",
    '   a@1.0.0:',
  ]) {
    assert.throws(
      () => parseWorkspacePackageExtensionSelectors(`packageExtensions:\n${entry}\n`),
      /Unsupported packageExtensions syntax/,
      entry
    );
  }
  assert.throws(
    () => parseWorkspacePackageExtensionSelectors("packageExtensions:\n  'a@1.0.0':\n  a@1.0.0:\n"),
    /Duplicate packageExtensions selector a@1\.0\.0/
  );
});

test('every package extension selector keeps applying to the installed package', () => {
  assert.doesNotThrow(() => assertExtensionSelectorApplies('app-builder-lib'));
  assert.doesNotThrow(() => assertExtensionSelectorApplies('@sentry/node'));
  for (const range of ['app-builder-lib@26.x', 'app-builder-lib@^26.16.1', '@sentry/node@>=10']) {
    assert.throws(() => assertExtensionSelectorApplies(range), /names a version range/, range);
  }
  assert.throws(
    () => assertExtensionSelectorApplies('@puntovivo/never-installed@1.0.0'),
    /is not a resolved package/
  );
  const selectors = parseWorkspacePackageExtensionSelectors(workspaceManifest);
  assert.ok(selectors.length > 0, 'expected packageExtensions selectors');
  for (const selector of selectors) assertExtensionSelectorApplies(selector);
});

test('electron-builder unlocks its signing keychain with the keychain password', () => {
  // electron-builder 26.15.3 through 26.16.0 passed the p12 import password to
  // security set-key-partition-list for the throwaway keychain it creates with a
  // random password. The macOS 26.6 runner image rejects that, which failed the
  // signed mac release job of v1.14.0 and again of v1.14.1. Only a signed release
  // reaches this call, so pin the behavior here, where a bump that regresses it
  // fails CI instead of the next release.
  const macCodeSign = readFileSync(
    path.join(
      path.dirname(require.resolve('app-builder-lib/package.json')),
      'out/codeSign/macCodeSign.js'
    ),
    'utf8'
  );
  const calls = macCodeSign.match(/\[\s*["']set-key-partition-list["'][^\]]*\]/g) ?? [];
  assert.ok(calls.length > 0, 'expected app-builder-lib to call security set-key-partition-list');
  for (const call of calls) {
    assert.match(call, /["']-k["'],\s*keychainPassword,/, call);
  }
});

test('native install uses the bundled Node-API SQLite contract', () => {
  const packageJsonPath = require.resolve('better-sqlite3/package.json');
  const packageJson = JSON.parse(readFileSync(packageJsonPath, 'utf8'));
  const packageDir = path.dirname(packageJsonPath);

  assert.equal(packageJson.name, 'better-sqlite3-multiple-ciphers');
  assert.equal(packageJson.version, '13.0.3');
  assert.equal(packageJson.gypfile, false);
  assert.equal(packageJson.dependencies['node-addon-api'], '^8.0.0');
  assert.equal(packageJson.dependencies['prebuild-install'], undefined);
  assert.doesNotMatch(workspaceManifest, /^\s+prebuild-install:/m);
  assert.match(workspaceManifest, /^\s+better-sqlite3-multiple-ciphers: false$/m);
  for (const target of [
    'darwin-arm64',
    'darwin-x64',
    'linux-arm64',
    'linux-x64',
    'linuxmusl-arm64',
    'linuxmusl-x64',
    'win32-arm64',
    'win32-x64',
  ]) {
    assert.ok(readFileSync(path.join(packageDir, 'prebuilds', `${target}.node`)).byteLength > 0);
  }
});

test('React 19 virtualizer batches lifecycle updates without flushSync', () => {
  const packageJson = require('@tanstack/react-virtual/package.json');

  assert.equal(packageJson.version, '3.15.4');
  assert.doesNotMatch(workspaceManifest, /^\s+'@tanstack\/react-virtual': '3\.14\.8'$/m);
  assert.match(dataTableSource, /useFlushSync:\s*false/);
});

test('TypeScript 7 compiler stays isolated from the TypeScript 6 tooling API', () => {
  const manifests = [
    new URL('../package.json', import.meta.url),
    new URL('../apps/web/package.json', import.meta.url),
    new URL('../packages/server/package.json', import.meta.url),
    new URL('../apps/desktop/package.json', import.meta.url),
  ].map(readJson);
  for (const manifest of manifests) {
    assert.equal(manifest.devDependencies['@typescript/native'], 'npm:typescript@^7.0.2');
    assert.equal(manifest.devDependencies.typescript, 'npm:@typescript/typescript6@^6.0.2');
  }

  const nativePackagePath = require.resolve('@typescript/native/package.json');
  const nativePackage = readJson(nativePackagePath);
  const compatibilityPackage = require('typescript/package.json');
  const typescriptEslintPackage = require('typescript-eslint/package.json');
  const compiler = path.join(path.dirname(nativePackagePath), nativePackage.bin.tsc);
  const version = spawnSync(process.execPath, [compiler, '--version'], { encoding: 'utf8' });

  assert.equal(nativePackage.name, 'typescript');
  assert.equal(nativePackage.version, '7.0.2');
  assert.equal(version.status, 0, version.stderr);
  assert.match(version.stdout, /^Version 7\.0\.2\s*$/);
  assert.equal(compatibilityPackage.name, '@typescript/typescript6');
  assert.equal(compatibilityPackage.version, '6.0.2');
  assert.equal(typeof require('typescript').createProgram, 'function');
  assert.equal(typescriptEslintPackage.version, '8.77.0');
  assert.equal(typescriptEslintPackage.peerDependencies.typescript, '>=4.8.4 <6.1.0');
});

test('receipt editor dependencies share one CodeMirror state class identity', () => {
  const state = require('@codemirror/state');
  for (const owner of [
    '@uiw/react-codemirror',
    '@codemirror/search',
    '@codemirror/theme-one-dark',
    '@codemirror/commands',
    '@codemirror/autocomplete',
    '@codemirror/lint',
    '@codemirror/language',
  ]) {
    // Separate compatible copies still break extension instanceof checks.
    const ownerRequire = createRequire(require.resolve(owner));
    assert.equal(ownerRequire('@codemirror/state').EditorState, state.EditorState, owner);
    assert.equal(ownerRequire('@codemirror/state').Facet, state.Facet, owner);
  }
});

test('Vitest 5 and its coverage provider share the reviewed Vite and Node contract', () => {
  for (const workspace of ['apps/web', 'packages/server']) {
    const ownerRequire = createRequire(
      new URL('../' + workspace + '/package.json', import.meta.url)
    );
    const manifest = readJson(new URL('../' + workspace + '/package.json', import.meta.url));
    const runner = ownerRequire('vitest/package.json');
    const coverage = ownerRequire('@vitest/coverage-v8/package.json');
    const vite = ownerRequire('vite/package.json');
    assert.equal(manifest.devDependencies.vitest, '^5.1.2');
    assert.equal(manifest.devDependencies['@vitest/coverage-v8'], '^5.1.2');
    assert.equal(runner.version, '5.1.2');
    assert.equal(coverage.version, runner.version);
    assert.equal(coverage.peerDependencies.vitest, runner.version);
    assert.equal(vite.version, '8.4.5');
    // Node 24 remains a supported execution target, even with Node 26 declarations.
    assert.equal(runner.engines.node, '^22.12.0 || ^24.0.0 || >=26.0.0');
    assert.equal(runner.peerDependencies.vite, '^6.4.0 || ^7.0.0 || ^8.0.0');
    assert.equal(ownerRequire('@types/node/package.json').version, '26.6.12');
  }
});

// Resolve from the consuming package, not the hoisted root: the schema
// compiler and AJV use different supported fast-uri major lines.
for (const owner of ['fast-json-stringify', 'ajv']) {
  test(owner + ' normalizes percent-encoded host case before URI comparison', () => {
    const ownerRequire = createRequire(require.resolve(owner));
    const uri = ownerRequire('fast-uri');
    assert.equal(uri.parse('//%41.com').host, 'a.com');
    assert.equal(uri.equal('//%41.com', '//a.com'), true);
    assert.equal(uri.equal('//a.com', '//b.com'), false);
  });
}

test('the rate limiter subnet dependency rejects cross-family allowlist matches', () => {
  const rateLimitRequire = createRequire(require.resolve('@fastify/rate-limit'));
  const { Address4, Address6 } = rateLimitRequire('ip-address');
  const cases = [
    [new Address6('a00::1'), new Address4('10.0.0.0/8')],
    [new Address4('32.0.0.1'), new Address6('2000::/3')],
  ];
  for (const [address, subnet] of cases) {
    assert.equal(address.isInSubnet(subnet), false);
    assert.equal(address.isHostInSubnet(subnet), false);
  }
  // Positive controls keep a fail-closed regression from passing by simply
  // disabling all subnet matches.
  assert.equal(new Address4('10.1.2.3').isInSubnet(new Address4('10.0.0.0/8')), true);
  assert.equal(new Address6('2001:db8::1').isInSubnet(new Address6('2001:db8::/32')), true);
});

test('los consumidores HTTP usan un undici corregido dentro de su línea mayor', () => {
  const owners = [
    ['app-builder-lib', 7],
    ['node-gyp', 6],
    ['@ai-sdk/provider-utils', 7],
    ['jsdom', 8],
  ];
  for (const [owner, major] of owners) {
    const ownerRequire = createRequire(require.resolve(owner + '/package.json'));
    const { version } = ownerRequire('undici/package.json');
    assert.equal(Number(version.split('.')[0]), major, owner);
    assert.ok(isPatched('undici', version), `${owner} resolves undici ${version}`);
  }
});

// Only the packages section lists resolved versions; the lockfile's overrides
// header repeats selectors such as glob@>=9.0.0 <15.0.15.
const lockedPackages = readWorkspaceSection(lockfile, 'packages');
for (const name of Object.keys(PATCHED_FLOORS)) {
  test(`el lockfile mantiene ${name} en su piso corregido o por encima`, () => {
    const key = new RegExp(`^ {2}'?${name}@(.+?)'?:$`, 'u');
    const versions = lockedPackages.flatMap(line => line.match(key)?.[1] ?? []);
    assert.ok(versions.length > 0, `${name} left the lockfile; drop its floor`);
    assert.deepEqual(
      versions.filter(version => !isPatched(name, version)),
      []
    );
  });
}

test('los pisos corregidos tienen una revisión vigente y fallan al vencer', () => {
  const check = now => validateReviewWindow(FLOOR_REVIEW, 'Patched floors review', now);
  assert.doesNotThrow(() => check());
  const expired = new Date(Date.parse(`${FLOOR_REVIEW.reviewBy}T00:00:00Z`) + 24 * 60 * 60 * 1000);
  assert.throws(() => check(expired), /Patched floors review expired/);
});

test('los pisos corregidos rechazan prereleases, líneas mayores no revisadas y versiones previas', () => {
  for (const version of [
    '7.30.3',
    '7.29.9',
    '8.14.1-rc.1',
    '9.0.0',
    'https://example.test/u.tgz',
  ]) {
    assert.equal(isPatched('undici', version), false, version);
  }
  for (const version of ['6.29.2', '7.30.4', '7.31.0', '8.14.1']) {
    assert.equal(isPatched('undici', version), true, version);
  }
});

test('packageExtensions declara rangos para que ningún pin exacto evada la política', () => {
  const read = line => parseWorkspacePackageExtensionTargets(`packageExtensions:\n  a:\n${line}\n`);
  for (const value of ["'7.30.1'", '7.30.1 # note', '"npm:undici@7.30.1"']) {
    assert.ok(
      read(`    dependencies:\n      undici: ${value}`).some(isExactRegistryOverride),
      value
    );
  }
  assert.throws(
    () => read('    dependencies: { undici: 7.30.1 }'),
    /Unsupported packageExtensions/
  );
  assert.deepEqual(
    parseWorkspacePackageExtensionTargets(workspaceManifest).filter(isExactRegistryOverride),
    []
  );
});

for (const hook of [
  'beforeSanitizeElements',
  'uponSanitizeElement',
  'afterSanitizeElements',
  'afterSanitizeAttributes',
]) {
  test('PDF sanitizer neutralizes detached descendants from ' + hook, () => {
    const pdfRequire = createRequire(require.resolve('jspdf'));
    const { JSDOM } = require('jsdom');
    const window = new JSDOM('<!doctype html><body></body>').window;
    try {
      const purify = pdfRequire('dompurify')(window);
      const root = window.document.createElement('div');
      const wrapper = window.document.createElement('section');
      const image = window.document.createElement('img');
      // No resource URL or script execution: inspect the retained attribute
      // through the original reference even after its parent is detached.
      image.setAttribute('onerror', 'void 0');
      wrapper.append(image);
      root.append(wrapper);
      window.document.body.append(root);
      purify.addHook(hook, node => {
        if (node === wrapper) wrapper.remove();
      });
      purify.sanitize(root, { IN_PLACE: true });
      assert.equal(wrapper.isConnected, false);
      assert.equal(image.hasAttribute('onerror'), false);
    } finally {
      window.close();
    }
  });
}

test('glob brace parsing treats excessive nesting as literal without stack exhaustion', () => {
  // minimatch bundles its own brace-expansion, so only its API runs that copy.
  const { braceExpand: expand } = require('minimatch');
  const depth = 6_000;
  const pattern = '{'.repeat(depth) + 'a,b' + '}'.repeat(depth);
  // Upstream deliberately treats over-depth input as literal instead of
  // recursing or throwing; ordinary nesting must still expand normally.
  assert.deepEqual(expand(pattern), [pattern]);
  assert.deepEqual(expand('{{a,b}}'), ['{a}', '{b}']);
  assert.deepEqual(expand('report-{en,es}.pdf'), ['report-en.pdf', 'report-es.pdf']);
});

test('glob brace parsing processes long comma groups without stack exhaustion', () => {
  const { braceExpand: expand } = require('minimatch');
  const count = 8_000;
  assert.deepEqual(expand('{' + '{a},'.repeat(count) + 'b}'), [...Array(count).fill('{a}'), 'b']);
});

test('the Sentry upload filter still works with the pinned glob', () => {
  // It hands glob's Ignore a bare path object, which glob 15.0.16 and later reject.
  const serverRequire = createRequire(new URL('../packages/server/package.json', import.meta.url));
  const sentryRequire = createRequire(serverRequire.resolve('@sentry/node'));
  const core = path.dirname(sentryRequire.resolve('@sentry/bundler-plugins/core'));
  const { createUploadFilter } = require(path.join(core, 'upload-filter.js'));
  const uploads = createUploadFilter({
    sourcemaps: { assets: ['**/*.map'], ignore: ['vendor/**'] },
  });
  assert.equal(uploads('dist/app.js.map'), true);
  assert.equal(uploads('vendor/lib.js.map'), false);
  assert.equal(uploads('dist/app.js'), false);
});

test('Electron development and production packaging share the reviewed patched runtime', () => {
  const desktop = readJson(new URL('../apps/desktop/package.json', import.meta.url));
  const builder = readFileSync(
    new URL('../apps/desktop/electron-builder.yml', import.meta.url),
    'utf8'
  );
  const version = require('electron/package.json').version;
  assert.equal(version, '45.8.2');
  assert.equal(desktop.devDependencies.electron, version);
  assert.equal(builder.match(/^electronVersion:\s*(\S+)$/m)?.[1], version);
  // No Electron release may bypass the age policy; a literal old version here
  // would let the next exact pin slip into minimumReleaseAgeExclude unnoticed.
  assert.doesNotMatch(workspaceManifest, /^\s+- '?electron@/m);
});

test('glob brace rewrite work is bounded while ordinary patterns still expand', () => {
  const { braceExpand: expand } = require('minimatch');
  const pattern = '{a}' + '}'.repeat(2_000) + ',z}';
  assert.deepEqual(expand(pattern), [pattern]);
  assert.deepEqual(expand('{a},b}'), ['a}', 'b']);
});

test('la expansión de llaves limita el trabajo total de los grupos anidados repetidos', () => {
  const { braceExpand: expand } = require('minimatch');
  // Without the step limit this blocks for tens of seconds and then expands,
  // so the literal result proves the limit without timing it.
  const pattern = '{'.repeat(1_000) + '{a,b,c}'.repeat(9) + '}'.repeat(1_000);
  assert.deepEqual(expand(pattern), [pattern]);
});
