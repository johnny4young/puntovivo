#!/usr/bin/env node
/**
 * The only supported way to generate a Drizzle migration.
 *
 * meta/ keeps one canonical latest_snapshot.json instead of a full snapshot per
 * migration. drizzle-kit reads it as the previous snapshot because it is the
 * only meta/ file without a leading underscore, writes the new numbered
 * snapshot beside it, and this wrapper promotes that snapshot over
 * latest_snapshot.json in canonical form, so the diff shows only the schema
 * change. See docs/architecture/0041-single-canonical-drizzle-snapshot.md.
 *
 * @module scripts/generate-migration
 */

import { spawnSync } from 'node:child_process';
import {
  existsSync,
  readFileSync,
  readdirSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { renameAmbiguities, unexplainedObjects } from './snapshot-diff.mjs';

export const LATEST_SNAPSHOT = 'latest_snapshot.json';
export const JOURNAL = '_journal.json';
const NUMBERED_SNAPSHOT = /^(\d{4})_snapshot\.json$/;
// These would point drizzle-kit at another meta/ folder, schema or file naming
// than the one promoted here.
const FORBIDDEN_FLAGS = [
  '--config',
  '--out',
  '--schema',
  '--dialect',
  '--prefix',
  '--driver',
  '--casing',
];
const REGENERATE_HINT =
  'Remove the stale migration SQL, journal entry, and numbered snapshot, then regenerate on top of main with: pnpm --filter @puntovivo/server run db:generate -- --name=<name>';

export class GenerateMigrationError extends Error {}

/** Object keys sorted recursively; array order is meaningful and kept. */
export function canonicalize(value) {
  if (Array.isArray(value)) return value.map(canonicalize);
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map(key => [key, canonicalize(value[key])])
    );
  }
  return value;
}

export function serializeSnapshot(snapshot) {
  return `${JSON.stringify(canonicalize(snapshot), null, 2)}\n`;
}

/** Forwarded drizzle-kit arguments, or a refusal for flags that move meta/. */
export function parseArguments(argv) {
  const forwarded = argv.filter(arg => arg !== '--');
  for (const arg of forwarded) {
    const flag = arg.split('=')[0];
    if (FORBIDDEN_FLAGS.includes(flag)) {
      throw new GenerateMigrationError(
        `${flag} is not supported: db:generate always uses drizzle.config.ts and src/db/migrations.`
      );
    }
  }
  return forwarded;
}

function readJson(path) {
  try {
    return JSON.parse(readFileSync(path, 'utf8'));
  } catch (error) {
    throw new GenerateMigrationError(
      `Invalid JSON at ${path}: ${String(error?.message ?? error).split('\n')[0]}`
    );
  }
}

function padIndex(idx) {
  return String(idx).padStart(4, '0');
}

/** The files db:generate owns; fails closed when the canonical pair is missing or stray files exist. */
export function readMeta(metaDir) {
  const journalPath = join(metaDir, JOURNAL);
  const latestPath = join(metaDir, LATEST_SNAPSHOT);
  if (!existsSync(journalPath)) {
    throw new GenerateMigrationError(`No migration journal at ${journalPath}.`);
  }
  // Without it drizzle-kit would diff against an empty schema and emit every table again.
  if (!existsSync(latestPath)) {
    throw new GenerateMigrationError(
      `No ${LATEST_SNAPSHOT} in ${metaDir}; refusing to generate against an empty schema.`
    );
  }
  const entries = readdirSync(metaDir);
  const numbered = [];
  const unexpected = [];
  for (const name of entries) {
    if (name === JOURNAL || name === LATEST_SNAPSHOT) continue;
    const match = NUMBERED_SNAPSHOT.exec(name);
    if (match) {
      numbered.push({ file: match[0], number: match[1] });
    } else {
      unexpected.push(name);
    }
  }
  // drizzle-kit reads every non-underscore file in meta/ as a snapshot; reject any stray entry.
  if (unexpected.length > 0) {
    throw new GenerateMigrationError(
      `meta/ holds unexpected file(s) (${unexpected.sort().join(', ')}); remove them before running db:generate.`
    );
  }
  numbered.sort((a, b) => a.file.localeCompare(b.file));
  return { journal: readJson(journalPath), latest: readJson(latestPath), numbered };
}

/**
 * Checks that `file` is the snapshot of the newest journal entry and descends
 * from latest_snapshot.json. Throws without touching anything otherwise.
 */
function assertPromotable(metaDir, { journal, latest }, file) {
  const entries = Array.isArray(journal?.entries) ? journal.entries : [];
  const newest = entries.at(-1);
  const number = file.slice(0, 4);
  if (
    !newest ||
    typeof newest.tag !== 'string' ||
    number !== padIndex(newest.idx) ||
    number !== newest.tag.slice(0, 4)
  ) {
    throw new GenerateMigrationError(
      `meta/${file} does not belong to the newest journal entry (${newest?.tag ?? 'none'}). ${REGENERATE_HINT}`
    );
  }
  if (!existsSync(join(dirname(metaDir), `${newest.tag}.sql`))) {
    throw new GenerateMigrationError(`meta/${file} has no ${newest.tag}.sql beside it.`);
  }
  if (typeof latest?.id !== 'string' || latest.id.trim() === '') {
    throw new GenerateMigrationError(
      `meta/${LATEST_SNAPSHOT} has no id; restore it from main before running db:generate.`
    );
  }
  const snapshot = readJson(join(metaDir, file));
  if (typeof snapshot?.id !== 'string' || snapshot.id.trim() === '') {
    throw new GenerateMigrationError(`meta/${file} has no id. ${REGENERATE_HINT}`);
  }
  if (snapshot.prevId !== latest.id) {
    throw new GenerateMigrationError(
      `meta/${file} was generated from ${snapshot.prevId}, not from ${LATEST_SNAPSHOT} (${latest.id}). ${REGENERATE_HINT}`
    );
  }
  return snapshot;
}

/**
 * A matching prevId does not prove the content: a branch snapshot built on an
 * older main still carries what main changed since. Everything it adds on top
 * of latest_snapshot.json must be something the branch SQL touches.
 */
async function assertDescends(metaDir, { journal, latest }, file, snapshot) {
  const tag = journal.entries.at(-1).tag;
  const invalid = error =>
    new GenerateMigrationError(
      `meta/${file} is not a drizzle-kit sqlite snapshot: ${String(error?.message ?? error).split('\n')[0]}`
    );
  let ambiguities;
  try {
    ambiguities = renameAmbiguities(latest.tables, snapshot.tables, latest.views, snapshot.views);
  } catch (error) {
    throw invalid(error);
  }
  if (ambiguities.length > 0) {
    throw new GenerateMigrationError(
      `meta/${file} cannot be verified against ${LATEST_SNAPSHOT} (${ambiguities.join('; ')}). ${REGENERATE_HINT}`
    );
  }
  const { generateSQLiteMigration } = await import('drizzle-kit/api');
  let statements;
  try {
    statements = await generateSQLiteMigration(latest, snapshot);
  } catch (error) {
    throw invalid(error);
  }
  const sql = readFileSync(join(dirname(metaDir), `${tag}.sql`), 'utf8');
  const unexplained = unexplainedObjects(statements, sql);
  if (unexplained.length > 0) {
    throw new GenerateMigrationError(
      `meta/${file} changes ${unexplained.join(', ')}, which ${tag}.sql never touches: the snapshot predates main. ${REGENERATE_HINT}`
    );
  }
}

function promote(metaDir, file, snapshot) {
  // Underscore prefix: drizzle-kit never reads a leftover temp file as a snapshot.
  const temp = join(metaDir, `_${LATEST_SNAPSHOT}.tmp.${process.pid}`);
  try {
    writeFileSync(temp, serializeSnapshot(snapshot));
    // rename replaces the target atomically, Windows included.
    renameSync(temp, join(metaDir, LATEST_SNAPSHOT));
  } finally {
    rmSync(temp, { force: true });
  }
  rmSync(join(metaDir, file));
}

/**
 * Adopts the numbered snapshot an old-format branch carries after a rebase.
 * Returns the adopted file name, or null when meta/ is already canonical.
 */
export async function reconcileMeta(metaDir) {
  const meta = readMeta(metaDir);
  if (meta.numbered.length === 0) return null;
  if (meta.numbered.length > 1) {
    throw new GenerateMigrationError(
      `meta/ holds ${meta.numbered.map(entry => entry.file).join(', ')}; only one pending snapshot can be adopted. ${REGENERATE_HINT}`
    );
  }
  const [{ file }] = meta.numbered;
  // A branch stacked on one already adopted brings the same snapshot back.
  if (serializeSnapshot(readJson(join(metaDir, file))) === serializeSnapshot(meta.latest)) {
    rmSync(join(metaDir, file));
    return file;
  }
  const snapshot = assertPromotable(metaDir, meta, file);
  await assertDescends(metaDir, meta, file, snapshot);
  promote(metaDir, file, snapshot);
  return file;
}

function drizzleKitBin(packageDir) {
  const require = createRequire(join(packageDir, 'package.json'));
  return join(dirname(require.resolve('drizzle-kit/api')), 'bin.cjs');
}

/**
 * Reconcile, run drizzle-kit generate in place, then promote what it wrote.
 * Returns the process exit code.
 */
export async function generateMigration({
  packageDir,
  migrationsDir,
  drizzleArgs,
  spawn = spawnSync,
  log = console.log,
}) {
  const metaDir = join(migrationsDir, 'meta');
  const adopted = await reconcileMeta(metaDir);
  if (adopted) log(`[db:generate] adopted meta/${adopted} into ${LATEST_SNAPSHOT}`);

  const before = readMeta(metaDir).journal.entries?.length ?? 0;
  const result = spawn(process.execPath, [drizzleKitBin(packageDir), 'generate', ...drizzleArgs], {
    cwd: packageDir,
    stdio: 'inherit',
  });
  if (result.error) throw result.error;
  // drizzle-kit writes only once it succeeds; a failed or cancelled run leaves meta/ as it was.
  if (result.status !== 0) return result.status ?? 1;

  const meta = readMeta(metaDir);
  const after = meta.journal.entries?.length ?? 0;
  if (after === before) {
    if (meta.numbered.length > 0) {
      throw new GenerateMigrationError(
        `drizzle-kit left meta/${meta.numbered[0].file} without a journal entry.`
      );
    }
    return 0;
  }
  if (after !== before + 1 || meta.numbered.length !== 1) {
    throw new GenerateMigrationError(
      `Expected one new journal entry and one new snapshot, found ${after - before} and ${meta.numbered.length}.`
    );
  }
  const [{ file }] = meta.numbered;
  promote(metaDir, file, assertPromotable(metaDir, meta, file));
  log(`[db:generate] promoted meta/${file} into ${LATEST_SNAPSHOT}`);
  return 0;
}

export function isMainModule(entryPath, moduleUrl = import.meta.url) {
  if (!entryPath) return false;
  try {
    return realpathSync(fileURLToPath(moduleUrl)) === realpathSync(entryPath);
  } catch {
    return false;
  }
}

if (isMainModule(process.argv[1])) {
  const packageDir = resolve(import.meta.dirname, '..');
  try {
    process.exitCode = await generateMigration({
      packageDir,
      migrationsDir: join(packageDir, 'src', 'db', 'migrations'),
      drizzleArgs: parseArguments(process.argv.slice(2)),
    });
  } catch (error) {
    if (!(error instanceof GenerateMigrationError)) throw error;
    console.error(`[db:generate] ${error.message}`);
    process.exitCode = 1;
  }
}
