#!/usr/bin/env node
/**
 * Builds the Electron main + preload Vite artefacts without launching
 * Electron or packaging the app.
 *
 * Electron Forge owns the exact Vite config shape through
 * @electron-forge/plugin-vite. Calling `vite build --config ...`
 * directly misses the Forge-injected entry points and can build the
 * wrong target. This script runs only the Vite plugin production hooks, so E2E
 * smoke gets the same `.vite/build` and `.vite/preload` output that
 * Forge produces, without invoking native rebuilds, packagers, or publishers.
 *
 * `--e2e` compiles the E2E and soak hooks in. Without it the script fails if
 * any of them survives in the emitted bundles.
 *
 * @module scripts/build-electron-main
 */

import { Listr } from 'listr2';
import forgeConfig from '../apps/desktop/forge.config.js';
import { cp, mkdir, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { findE2eBuildMarkers } from './lib/e2e-build-markers.mjs';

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
  const leaks = [];
  for (const file of await readdir(viteRoot, { recursive: true })) {
    if (!file.endsWith('.cjs')) continue;
    const markers = findE2eBuildMarkers(await readFile(join(viteRoot, file), 'utf8'));
    if (markers.length > 0) leaks.push(`  - ${file}: ${markers.join(', ')}`);
  }
  if (leaks.length > 0) {
    throw new Error(`Production Electron bundle leaked E2E/soak markers:\n${leaks.join('\n')}`);
  }
}

process.stdout.write(
  `[electron-main-build] Built mode=${buildMode}; copied ${relative(repoRoot, migrationsSource)} -> ${relative(repoRoot, migrationsOutput)}\n`
);
