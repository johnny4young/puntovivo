#!/usr/bin/env node
/**
 * Step 3 — guard that fails fast when an Electron suite or soak tries
 * to run without the matching Vite main-process build in place.
 *
 * Pass `--require-mode=production` or `--require-mode=e2e` to also enforce
 * that `.vite/build-mode.json` matches the expected compile-time build flavor.
 *
 * @module scripts/ensure-electron-main-build
 */

import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, '..');
const mainEntry = join(repoRoot, 'apps/desktop/.vite/build/index.cjs');
const preloadEntry = join(repoRoot, 'apps/desktop/.vite/preload/index.cjs');
const customerDisplayPreloadEntry = join(
  repoRoot,
  'apps/desktop/.vite/preload/customer-display.cjs'
);
const migrationsJournal = join(repoRoot, 'apps/desktop/.vite/build/migrations/meta/_journal.json');
const buildModeFile = join(repoRoot, 'apps/desktop/.vite/build-mode.json');

let requiredMode = null;
for (const arg of process.argv.slice(2)) {
  if (arg.startsWith('--require-mode=')) {
    const value = arg.slice('--require-mode='.length);
    if (value !== 'production' && value !== 'e2e') {
      process.stderr.write(`Invalid --require-mode value: ${value} (expected production or e2e)\n`);
      process.exit(1);
    }
    requiredMode = value;
  } else {
    process.stderr.write(`Unknown argument for ensure-electron-main-build.mjs: ${arg}\n`);
    process.exit(1);
  }
}

const missing = [];
if (!existsSync(mainEntry)) missing.push(relative(repoRoot, mainEntry));
if (!existsSync(preloadEntry)) missing.push(relative(repoRoot, preloadEntry));
if (!existsSync(customerDisplayPreloadEntry)) {
  missing.push(relative(repoRoot, customerDisplayPreloadEntry));
}
if (!existsSync(migrationsJournal)) {
  missing.push(relative(repoRoot, migrationsJournal));
}

const rebuildCommand =
  requiredMode === 'e2e'
    ? 'pnpm --filter @puntovivo/desktop run build:main:e2e'
    : 'pnpm --filter @puntovivo/desktop run build:main';

if (missing.length > 0) {
  const lines = [
    '',
    ' Step 3 — Electron build check aborted.',
    '',
    `  Missing build artefacts:`,
    ...missing.map(path => `    - ${path}`),
    '',
    '  Rebuild the Electron main + preload bundles with:',
    '',
    `    ${rebuildCommand}`,
    '',
  ];
  process.stderr.write(lines.join('\n'));
  process.exit(1);
}

if (requiredMode !== null) {
  let actualMode = null;
  if (existsSync(buildModeFile)) {
    try {
      const parsed = JSON.parse(readFileSync(buildModeFile, 'utf8'));
      actualMode = typeof parsed?.mode === 'string' ? parsed.mode : null;
    } catch {
      actualMode = null;
    }
  }
  if (actualMode !== requiredMode) {
    process.stderr.write(
      [
        '',
        ' Step 3 — Electron build mode mismatch.',
        '',
        `  Expected mode: ${requiredMode}`,
        `  Actual mode:   ${actualMode ?? 'missing'} (${relative(repoRoot, buildModeFile)})`,
        '',
        '  Rebuild with:',
        '',
        `    ${rebuildCommand}`,
        '',
      ].join('\n')
    );
    process.exit(1);
  }
}

process.exit(0);
