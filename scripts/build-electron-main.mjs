#!/usr/bin/env node
/**
 * Builds the Electron main + preload Vite artefacts without launching
 * Electron or packaging the app.
 *
 * Pass `--e2e` to enable the compile-time `__PUNTOVIVO_E2E_BUILD__` flag for
 * test/soak builds only. Without `--e2e`, the script forces production mode
 * regardless of any ambient `PUNTOVIVO_E2E_BUILD` variable and verifies that
 * no E2E/soak runtime markers survive in the emitted `.vite/` bundles.
 *
 * @module scripts/build-electron-main
 */

import { Listr } from 'listr2';
import forgeConfig from '../apps/desktop/forge.config.js';
import { cp, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const FORBIDDEN_PRODUCTION_MARKERS = [
  'e2e:request-app-quit',
  'e2e:simulate-downloaded-app-update',
  'e2e:evaluate-app-update-candidate',
  'e2e:was-app-update-restart-requested',
  'e2e:crash-server-worker',
  'e2e:exhaust-server-worker-heap',
  'PUNTOVIVO_SOAK',
];

const argv = process.argv.slice(2);
const unknownArgs = argv.filter(arg => arg !== '--e2e');
if (unknownArgs.length > 0) {
  throw new Error(`Unknown arguments for build-electron-main.mjs: ${unknownArgs.join(', ')}`);
}
const isE2eBuild = argv.includes('--e2e');
const buildMode = isE2eBuild ? 'e2e' : 'production';

// Override ambient shell state so a stray PUNTOVIVO_E2E_BUILD=1 can never taint
// a production build or package.
process.env.PUNTOVIVO_E2E_BUILD = isE2eBuild ? '1' : '0';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, '..');
const desktopRoot = resolve(repoRoot, 'apps/desktop');
const viteRoot = resolve(desktopRoot, '.vite');
const mainOutput = resolve(viteRoot, 'build');
const preloadOutput = resolve(viteRoot, 'preload');
const buildModeFile = resolve(viteRoot, 'build-mode.json');
const migrationsSource = resolve(repoRoot, 'packages/server/src/db/migrations');
const migrationsOutput = resolve(mainOutput, 'migrations');
const isRuntimeMigrationFile = source => {
  const path = relative(migrationsSource, source);
  return (
    path === '' ||
    path === 'meta' ||
    path === `meta${sep}_journal.json` ||
    (!path.includes(sep) && path.endsWith('.sql'))
  );
};

async function collectCjsFiles(dir) {
  const entries = await readdir(dir, { withFileTypes: true });
  const files = [];
  for (const entry of entries) {
    const fullPath = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...(await collectCjsFiles(fullPath)));
    } else if (entry.isFile() && entry.name.endsWith('.cjs')) {
      files.push(fullPath);
    }
  }
  return files;
}

// Use the public plugin and its hook contract. Forge 8 intentionally stops
// exporting its internal config generator; resolving a private file would
// bypass that boundary and silently couple builds to unsupported internals.
const plugin = forgeConfig.plugins.find(candidate => candidate.name === 'vite');
if (!plugin) throw new Error('The desktop Forge config must provide its Vite plugin');
plugin.setDirectories(desktopRoot);
const prePackage = plugin.getHooks().prePackage;
const hooks = Array.isArray(prePackage) ? prePackage : [prePackage];
if (hooks.some(hook => typeof hook !== 'function')) {
  throw new Error('The Vite plugin must provide its production build hook');
}
await new Listr(
  hooks.map(hook => ({
    title: `Building Electron main and preload with the Forge Vite plugin (${buildMode})`,
    // Forge binds task-aware hooks to a real Listr task; returned nested
    // tasks must execute, not merely resolve their task-list description.
    task: (_context, task) => hook.call(task, forgeConfig, desktopRoot),
  })),
  { concurrent: false, exitOnError: true, renderer: 'simple' }
).run();

await rm(migrationsOutput, { recursive: true, force: true });
await mkdir(dirname(migrationsOutput), { recursive: true });
// Drizzle snapshots only serve drizzle-kit generate; the runtime reads the
// journal and the SQL files.
await cp(migrationsSource, migrationsOutput, {
  recursive: true,
  filter: isRuntimeMigrationFile,
});
await writeFile(buildModeFile, `${JSON.stringify({ mode: buildMode }, null, 2)}\n`, 'utf8');

if (!isE2eBuild) {
  const cjsFiles = [...(await collectCjsFiles(mainOutput)), ...(await collectCjsFiles(preloadOutput))];
  const leaks = [];
  for (const filePath of cjsFiles) {
    const text = await readFile(filePath, 'utf8');
    for (const marker of FORBIDDEN_PRODUCTION_MARKERS) {
      if (text.includes(marker)) {
        leaks.push(`${relative(repoRoot, filePath)} contains ${marker}`);
      }
    }
  }
  if (leaks.length > 0) {
    throw new Error(
      `Production Electron bundle leaked E2E/soak markers:\n${leaks.map(item => `  - ${item}`).join('\n')}`
    );
  }
}

process.stdout.write(
  `[electron-main-build] Built mode=${buildMode}; copied ${relative(repoRoot, migrationsSource)} -> ${relative(repoRoot, migrationsOutput)}\n`
);
