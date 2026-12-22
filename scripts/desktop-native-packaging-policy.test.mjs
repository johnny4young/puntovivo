import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { mkdtemp, mkdir, writeFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createRequire } from 'node:module';
import { test } from 'node:test';

const desktopPackage = JSON.parse(
  readFileSync(new URL('../apps/desktop/package.json', import.meta.url), 'utf8')
);
const manualWorkflow = readFileSync(
  new URL('../.github/workflows/build-desktop.yml', import.meta.url),
  'utf8'
);
const releaseWorkflow = readFileSync(
  new URL('../.github/workflows/release.yml', import.meta.url),
  'utf8'
);
const nativeRuntimeScript = readFileSync(
  new URL('./ensure-native-runtime.mjs', import.meta.url),
  'utf8'
);
const builderConfig = readFileSync(
  new URL('../apps/desktop/electron-builder.yml', import.meta.url),
  'utf8'
);
const webViteConfig = readFileSync(new URL('../apps/web/vite.config.ts', import.meta.url), 'utf8');

test('packaging workflows run the workspace electron-builder through pnpm, not npx', () => {
  // npx under Node 26.14 on Windows resolved pnpm's bin shim against the
  // package dir and loaded apps/electron-builder/cli.js, failing the release.
  for (const workflow of [releaseWorkflow, manualWorkflow]) {
    assert.doesNotMatch(workflow, /npx electron-builder/);
  }
  assert.equal(releaseWorkflow.match(/pnpm exec electron-builder --/g)?.length, 3);
});

test('electron-builder packages the exact runtime the workspace develops against', () => {
  // electron-builder does not read node_modules/electron: it downloads its
  // own runtime from the explicit electronVersion key. That key and the
  // electron devDependency are two independent edits, and nothing else
  // cross-checks them — a forgotten yml bump would package the OLD runtime
  // around code built and tested against the new one, with every other gate
  // green. The full-build path never runs the Ensure Electron runtime step
  // (it is gated on validate_only), so this assertion is the only guard.
  // Compare against the INSTALLED version, not the declared spec: the devDep
  // is a caret range, so after a pnpm update the lockfile can resolve a newer
  // patch than the spec's floor. What the workspace develops and tests
  // against is whatever node_modules/electron resolves — that is the version
  // the yml must package.
  const desktopRequire = createRequire(new URL('../apps/desktop/package.json', import.meta.url));
  const installedVersion = desktopRequire('electron/package.json').version;
  const builderVersion = builderConfig.match(/^electronVersion: (\S+)$/m)?.[1];
  assert.equal(
    builderVersion,
    installedVersion,
    `electron-builder.yml pins electronVersion ${builderVersion} but the installed electron is ${installedVersion}; bump both together`
  );
});

test('local packaging prepares Electron native modules before electron-builder', () => {
  for (const scriptName of [
    'package:desktop',
    'make:desktop',
    'package:desktop:e2e',
    'make:desktop:e2e',
  ]) {
    const script = desktopPackage.scripts[scriptName];
    const nativeIndex = script.indexOf('pnpm run native:ensure:electron');
    const builderIndex = script.indexOf('electron-builder');

    assert.ok(nativeIndex >= 0, `${scriptName} must prepare Electron native modules`);
    assert.ok(builderIndex > nativeIndex, `${scriptName} must prepare natives before packaging`);
  }
  const e2eBuilderConfig = readFileSync(
    new URL('../apps/desktop/electron-builder.e2e.yml', import.meta.url),
    'utf8'
  );
  assert.match(e2eBuilderConfig, /^extends: \.\/electron-builder\.yml$/m);
  assert.match(e2eBuilderConfig, /^publish: null$/m);
  assert.match(e2eBuilderConfig, /^artifactName: .*-e2e\.\$\{ext\}$/m);
  assert.match(e2eBuilderConfig, /^ {2}output: out-builder-e2e$/m);
});

test('direct workflow packaging prepares Electron native modules', () => {
  assert.match(
    manualWorkflow,
    /run prebuild:desktop\s+pnpm --filter @puntovivo\/desktop run native:ensure:electron\s+pnpm --filter @puntovivo\/desktop exec electron-builder --mac/
  );
  assert.match(
    releaseWorkflow,
    /- name: Verify Electron native modules\s+run: pnpm --filter @puntovivo\/desktop run native:ensure:electron[\s\S]*- name: Package desktop app \(macOS\)/
  );
});

test('release packaging runs the full target-runtime smoke', () => {
  assert.doesNotMatch(releaseWorkflow, /run-desktop-smoke\.mjs[^\n]*--structure-only/);
  assert.match(
    releaseWorkflow,
    /xvfb-run -a dbus-run-session -- node scripts\/run-linux-desktop-smoke\.mjs --against-packaged apps\/desktop\/out-builder/
  );
  assert.match(
    releaseWorkflow,
    /if: matrix\.platform != 'linux'\s+run: \|\s+node scripts\/run-desktop-smoke\.mjs --against-packaged apps\/desktop\/out-builder\s+node scripts\/run-desktop-smoke\.mjs --against-packaged apps\/desktop\/out-builder --renderer/
  );
  assert.doesNotMatch(releaseWorkflow, /dbus-run-session -- xvfb-run/);
  assert.match(releaseWorkflow, /python3-dbus python3-gi gnome-keyring/);
  assert.doesNotMatch(releaseWorkflow, /uses:\s+pnpm\/action-setup/);
  assert.equal(
    (
      releaseWorkflow.match(
        /npm install --global "pnpm@\$pnpmVersion" --ignore-scripts --no-audit --no-fund/g
      ) ?? []
    ).length,
    3
  );
});

test('packaged renderer carries its preload and file-relative web assets', () => {
  assert.match(builderConfig, /- \.vite\/preload\/\*\*/);
  assert.match(webViteConfig, /base: mode === 'production' \? '\.\/' : '\/'/);
});

test('packaged migrations carry the journal and SQL but no Drizzle snapshots', () => {
  // About 119 MB of drizzle-kit snapshots shipped twice: in app.asar and in
  // Resources/migrations. The packaged runtime reads only the latter.
  assert.match(builderConfig, /^ {2}- '!\.vite\/build\/migrations\/\*\*'$/m);
  assert.match(
    builderConfig,
    /from: \.\.\/\.\.\/packages\/server\/dist\/db\/migrations\n {4}to: migrations\n(?: {4}#.*\n)* {4}filter:\n {6}- '\*\*\/\*'\n {6}- '!meta\/\*_snapshot\.json'/
  );
  const mainBuild = readFileSync(new URL('./build-electron-main.mjs', import.meta.url), 'utf8');
  assert.match(mainBuild, /filter: isRuntimeMigrationFile,/);
  assert.match(mainBuild, /path === `meta\$\{sep\}_journal\.json`/);
  assert.match(mainBuild, /\(!path\.includes\(sep\) && path\.endsWith\('\.sql'\)\)/);
});

test('packaging prunes non-target bundled SQLite prebuilds', () => {
  // The hook path must stay inside apps/desktop: electron-builder rejects
  // relative hook paths above its detected workspace root, and on Windows
  // that detection falls back to the project dir (observed on the manual
  // build-desktop run of 2026-08-19, where macOS and Linux packaged fine
  // and only Windows refused the ../../ path).
  assert.match(builderConfig, /^afterPack: \.\/scripts\/prune-native-prebuilds\.mjs$/m);
  const wrapper = readFileSync(
    new URL('../apps/desktop/scripts/prune-native-prebuilds.mjs', import.meta.url),
    'utf8'
  );
  assert.match(
    wrapper,
    /export \{ default \} from '\.\.\/\.\.\/\.\.\/scripts\/prune-native-prebuilds\.mjs';/,
    'the desktop wrapper must re-export the repo-root prune hook'
  );
  assert.match(builderConfig, /asarUnpack:\s+- '\*\*\/\*\.node'/u);
});

test('macOS packaging declares the supported OS floor and pinned release host', () => {
  assert.match(builderConfig, /^\s+minimumSystemVersion: '15\.0'$/m);
  assert.match(releaseWorkflow, /- os: macos-26\s+platform: mac/);
  assert.doesNotMatch(releaseWorkflow, /- os: macos-latest\s+platform: mac/);
});

test('Linux package metadata associates the launcher with the running window', () => {
  assert.equal(desktopPackage.desktopName, 'Puntovivo.desktop');
  assert.doesNotMatch(builderConfig, /^\s+desktopName:/m);
  assert.match(builderConfig, /^\s+syncDesktopName: true$/m);
  assert.match(builderConfig, /^\s+category: Office$/m);
});

test('Electron native preparation verifies Node-API without rebuilding SQLite', () => {
  assert.doesNotMatch(nativeRuntimeScript, /electron-rebuild|node-gyp|native-binaries/u);
  assert.match(nativeRuntimeScript, /ELECTRON_RUN_AS_NODE: '1'/u);
  assert.match(nativeRuntimeScript, /prebuilds/u);
  assert.match(nativeRuntimeScript, /verifyNativeRuntime/u);
  assert.equal(
    desktopPackage.scripts['native:ensure:electron'],
    'pnpm run electron:ensure:binary && node ../../scripts/ensure-native-runtime.mjs electron',
    'a clean checkout must install the lazy Electron runtime before probing SQLite under it'
  );
  assert.equal(
    desktopPackage.scripts.rebuild,
    'pnpm run native:ensure:electron',
    'the compatibility command must verify the shared Node-API binary without rebuilding it'
  );
});

test(
  'Forge selects no native rebuild candidates, even when a binding is present',
  { timeout: 15000 },
  async () => {
    const { default: forgeConfig } = await import('../apps/desktop/forge.config.js');
    assert.deepEqual(forgeConfig.rebuildConfig.onlyModules, []);
    const desktopRequire = createRequire(new URL('../apps/desktop/package.json', import.meta.url));
    const { rebuild } = await import(pathToFileURL(desktopRequire.resolve('@electron/rebuild')));
    const root = await mkdtemp(join(tmpdir(), 'puntovivo-forge-selection-'));
    try {
      const dependency = join(root, 'node_modules', 'native-fixture');
      await mkdir(dependency, { recursive: true });
      await writeFile(
        join(root, 'package.json'),
        JSON.stringify({ dependencies: { 'native-fixture': '1.0.0' } })
      );
      await writeFile(
        join(dependency, 'package.json'),
        JSON.stringify({ name: 'native-fixture', version: '1.0.0' })
      );
      await writeFile(join(dependency, 'binding.gyp'), '{}');
      const options = { buildPath: root, projectRootPath: root, electronVersion: '45.2.3' };
      // Positive control stops at enumeration, before any compilation/download.
      const stop = new Error('stop after positive-control native enumeration');
      const unguarded = rebuild(options);
      unguarded.lifecycle.on('modules-found', paths => {
        assert.deepEqual(paths, ['native-fixture']);
        throw stop;
      });
      await assert.rejects(unguarded, error => error === stop);
      const guarded = rebuild({ ...options, ...forgeConfig.rebuildConfig });
      let observed;
      guarded.lifecycle.on('modules-found', paths => {
        observed = paths;
      });
      await guarded;
      assert.deepEqual(observed, []);
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
);

test('builder retains verified Node-API binaries rather than entering its rebuild path', async () => {
  assert.match(builderConfig, /^npmRebuild: false$/m);
  assert.match(builderConfig, /^nodeGypRebuild: false$/m);
  const rootRequire = createRequire(import.meta.url);
  const builderRequire = createRequire(rootRequire.resolve('electron-builder'));
  const { Packager } = builderRequire('app-builder-lib/out/packager.js');
  const stop = new Error('rebuild path entered');
  const context = {
    options: {},
    appInfo: { type: 'module' },
    framework: { isNpmRebuildRequired: true, version: '45.2.3' },
    config: { npmRebuild: false, nodeGypRebuild: false },
    getWorkspaceRoot: async () => {
      throw stop;
    },
  };
  await Packager.prototype.installAppDependencies.call(context, { nodeName: process.platform }, 0);
  // A missing guard reaches the installer boundary; stop before any mutation.
  context.config = {};
  await assert.rejects(
    Packager.prototype.installAppDependencies.call(context, { nodeName: process.platform }, 0),
    error => error === stop
  );
});
