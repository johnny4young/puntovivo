#!/usr/bin/env node
/**
 * Step 3 — guard that fails fast when the Electron smoke tries
 * to run without the Vite main-process build in place.
 *
 * The Electron smoke suite (`playwright.electron.config.ts`) launches
 * `apps/desktop/`, whose package.json selects `.vite/build/index.cjs`.
 * `pnpm run test:e2e:electron`
 * rebuilds these artefacts through
 * `pnpm --filter @puntovivo/desktop run build:main:e2e` before invoking
 * Playwright. This script remains as the fast failure path for direct
 * Playwright invocations or stale local workflows that skipped the
 * build step.
 *
 * `--require-mode=e2e` also rejects a production bundle, which ignores
 * PUNTOVIVO_E2E and PUNTOVIVO_SOAK.
 *
 * @module scripts/ensure-electron-main-build
 */

import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(here, '..');
// Main process lands at `.vite/build/index.cjs`; preload lands at
// `.vite/preload/index.cjs` (sibling, not under build/). The main
// process references it as `join(__dirname, '../preload/index.cjs')`
// so both must agree on this layout.
const mainEntry = join(repoRoot, 'apps/desktop/.vite/build/index.cjs');
const preloadEntry = join(repoRoot, 'apps/desktop/.vite/preload/index.cjs');
const customerDisplayPreloadEntry = join(
  repoRoot,
  'apps/desktop/.vite/preload/customer-display.cjs'
);
const migrationsJournal = join(repoRoot, 'apps/desktop/.vite/build/migrations/meta/_journal.json');

const missing = [];
if (!existsSync(mainEntry)) missing.push(relative(repoRoot, mainEntry));
if (!existsSync(preloadEntry)) missing.push(relative(repoRoot, preloadEntry));
if (!existsSync(customerDisplayPreloadEntry)) {
  missing.push(relative(repoRoot, customerDisplayPreloadEntry));
}
if (!existsSync(migrationsJournal)) {
  missing.push(relative(repoRoot, migrationsJournal));
}

const args = process.argv.slice(2);
const requireE2e = args.includes('--require-mode=e2e');
if (args.length !== (requireE2e ? 1 : 0)) {
  process.stderr.write(`Unknown arguments for ensure-electron-main-build.mjs: ${args.join(' ')}\n`);
  process.exit(1);
}
if (missing.length === 0 && requireE2e) {
  const modeFile = join(repoRoot, 'apps/desktop/.vite/build-mode.json');
  const mode = existsSync(modeFile) ? JSON.parse(readFileSync(modeFile, 'utf8')).mode : 'unknown';
  if (mode !== 'e2e') missing.push(`E2E test build (found a ${mode} build)`);
}

if (missing.length === 0) {
  process.exit(0);
}

const lines = [
  '',
  ' Step 3 — Electron smoke aborted.',
  '',
  `  Missing build artefacts:`,
  ...missing.map(path => `    - ${path}`),
  '',
  '  Rebuild the Electron main + preload bundles with:',
  '',
  `    pnpm --filter @puntovivo/desktop run build:main${requireE2e ? ':e2e' : ''}`,
  '',
  '  Then re-run: pnpm run test:e2e:electron',
  '',
];

process.stderr.write(lines.join('\n'));
process.exit(1);
