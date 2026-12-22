import assert from 'node:assert/strict';
import test from 'node:test';

import viteMainConfig from '../apps/desktop/vite.main.config.ts';
import vitePreloadConfig from '../apps/desktop/vite.preload.config.ts';
import { findE2eBuildMarkers } from './lib/e2e-build-markers.mjs';

function withE2eBuildEnv(value, fn) {
  const prev = process.env.PUNTOVIVO_E2E_BUILD;
  if (value === undefined) delete process.env.PUNTOVIVO_E2E_BUILD;
  else process.env.PUNTOVIVO_E2E_BUILD = value;
  try {
    return fn();
  } finally {
    if (prev === undefined) delete process.env.PUNTOVIVO_E2E_BUILD;
    else process.env.PUNTOVIVO_E2E_BUILD = prev;
  }
}

test('Electron main config targets the Node platform in Rolldown', () => {
  assert.equal(typeof viteMainConfig, 'function');

  const config = withE2eBuildEnv(undefined, () =>
    viteMainConfig({
      command: 'build',
      isPreview: false,
      isSsrBuild: true,
      mode: 'production',
    })
  );

  assert.equal(config.build?.rolldownOptions?.platform, 'node');
  assert.equal(config.build?.rolldownOptions?.output?.entryFileNames, '[name].cjs');
  assert.equal(config.build?.rollupOptions, undefined);
  assert.equal(
    config.define?.['import.meta.url'],
    'require("node:url").pathToFileURL(__filename).href'
  );
  assert.equal(config.define?.__PUNTOVIVO_E2E_BUILD__, 'false');
});

for (const mode of ['production', 'development', 'test']) {
  test(`Electron main config keeps the ${mode} artifact policy independent of measurement flags`, () => {
    const config = withE2eBuildEnv(undefined, () =>
      viteMainConfig({ command: 'build', isPreview: false, isSsrBuild: true, mode })
    );
    assert.equal(config.build?.minify, mode === 'production');
    assert.equal(config.build?.sourcemap, mode !== 'production');
    assert.equal(config.build?.rolldownOptions?.output?.keepNames, true);
    assert.equal(config.define?.__PUNTOVIVO_E2E_BUILD__, 'false');
    assert.deepEqual(config.build?.rolldownOptions?.external, [
      'better-sqlite3',
      'argon2',
      'electron',
      'electron-updater',
      '@serialport/bindings-cpp',
    ]);
  });
}

test('Electron main and preload configs enable __PUNTOVIVO_E2E_BUILD__ only when PUNTOVIVO_E2E_BUILD=1', () => {
  for (const raw of [undefined, '', '0', 'true', 'yes']) {
    const main = withE2eBuildEnv(raw, () =>
      viteMainConfig({ command: 'build', isPreview: false, isSsrBuild: true, mode: 'production' })
    );
    const preload = withE2eBuildEnv(raw, () =>
      vitePreloadConfig({
        command: 'build',
        isPreview: false,
        isSsrBuild: false,
        mode: 'production',
      })
    );
    assert.equal(main.define?.__PUNTOVIVO_E2E_BUILD__, 'false');
    assert.equal(preload.define?.__PUNTOVIVO_E2E_BUILD__, 'false');
    assert.equal(preload.build?.minify, true);
  }

  const mainE2e = withE2eBuildEnv('1', () =>
    viteMainConfig({ command: 'build', isPreview: false, isSsrBuild: true, mode: 'production' })
  );
  const preloadE2e = withE2eBuildEnv('1', () =>
    vitePreloadConfig({ command: 'build', isPreview: false, isSsrBuild: false, mode: 'production' })
  );
  assert.equal(mainE2e.define?.__PUNTOVIVO_E2E_BUILD__, 'true');
  assert.equal(preloadE2e.define?.__PUNTOVIVO_E2E_BUILD__, 'true');

  const preloadDev = withE2eBuildEnv(undefined, () =>
    vitePreloadConfig({
      command: 'build',
      isPreview: false,
      isSsrBuild: false,
      mode: 'development',
    })
  );
  assert.equal(preloadDev.build?.minify, false);
});

test('the bundle scan finds every quoted e2e channel and soak variable, not vendored script names', () => {
  assert.deepEqual(
    findE2eBuildMarkers(
      'r(`e2e:request-app-quit`);i("e2e:a-later-channel");process.env.PUNTOVIVO_SOAK_CONTROL_DIR'
    ),
    ['e2e:request-app-quit', 'e2e:a-later-channel', 'PUNTOVIVO_SOAK_CONTROL_DIR']
  );
  assert.deepEqual(
    findE2eBuildMarkers('{"test:e2e:watch":"vitest"};process.env.PUNTOVIVO_E2E'),
    []
  );
});
