#!/usr/bin/env node
/**
 * Structural integrity of the drizzle migration chain.
 *
 * Two incidents in one stack motivated this gate, both invisible to every
 * other check and both only found by hand:
 *
 * 1. A rebase left the journal naming `0055_retail_inventory_counts` while
 *    the file on disk was still `0054_retail_inventory_counts.sql`. Nothing
 *    fails until boot, where the migrator reads a journal entry whose file
 *    does not exist.
 * 2. Two layers shipped their snapshot under the PREVIOUS migration's number.
 *    meta/ now holds one canonical latest_snapshot.json written only by
 *    db:generate, so a misfiled or second snapshot cannot exist by
 *    construction; this gate rejects any other file in meta/.
 *
 * The checks below are structural only: they never compare schema content,
 * so they stay fast and cannot drift with the schema. Content drift belongs
 * to schema-snapshot-drift.test.ts and schema-vs-effective-db.test.ts.
 *
 * @module scripts/check-migration-chain
 */

import { existsSync, readFileSync, readdirSync, realpathSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const LATEST_SNAPSHOT = 'latest_snapshot.json';
const META_FILES = ['_journal.json', LATEST_SNAPSHOT];
const REGENERATE = 'pnpm --filter @puntovivo/server run db:generate';

/**
 * @param {{journal: {entries: Array<{idx: number, when: number, tag: string}>},
 *   sqlTags: Set<string>, metaFiles: string[], latestSnapshot: unknown}} input
 * @returns {string[]} One line per violation; empty means the chain is sound.
 */
export function inspectMigrationChain({ journal, sqlTags, metaFiles, latestSnapshot }) {
  const problems = [];
  const entries = journal.entries ?? [];

  // A journal entry with no file is a boot failure, not a lint nit.
  for (const entry of entries) {
    if (!sqlTags.has(entry.tag)) {
      problems.push(`journal entry ${entry.idx} names ${entry.tag}.sql, which does not exist`);
    }
  }

  // A file the journal never names is dead weight at best and a migration
  // someone believes ships at worst.
  const journalTags = new Set(entries.map(entry => entry.tag));
  for (const tag of sqlTags) {
    if (!journalTags.has(tag)) {
      problems.push(`${tag}.sql is not referenced by the journal`);
    }
  }

  // idx and when both order the chain; a duplicate makes that order undefined
  // and, for `when`, makes two migrations indistinguishable in the applied
  // table because it is stored as created_at.
  for (const [field, label] of [
    ['idx', 'index'],
    ['when', 'timestamp'],
    ['tag', 'tag'],
  ]) {
    const seen = new Map();
    for (const entry of entries) {
      const value = entry[field];
      if (seen.has(value)) {
        problems.push(
          `journal ${label} ${value} is used by both ${seen.get(value)} and ${entry.tag}`
        );
      }
      seen.set(value, entry.tag);
    }
  }

  for (let index = 1; index < entries.length; index += 1) {
    const previous = entries[index - 1];
    const current = entries[index];
    if (current.idx <= previous.idx || current.when <= previous.when) {
      problems.push(`journal entry ${current.tag} does not advance past ${previous.tag}`);
    }
  }

  // Any other file is a snapshot drizzle-kit wrote that db:generate never
  // promoted, or something the next generate would misread as one.
  for (const name of metaFiles) {
    if (!META_FILES.includes(name)) {
      problems.push(`meta/${name} must not exist; run ${REGENERATE} to adopt it or remove it`);
    }
  }
  if (metaFiles.includes(LATEST_SNAPSHOT)) {
    problems.push(...inspectLatestSnapshot(latestSnapshot));
  } else {
    problems.push(`meta/${LATEST_SNAPSHOT} is missing; restore it from main`);
  }

  return problems;
}

function isPlainObject(value) {
  return Boolean(value) && typeof value === 'object' && !Array.isArray(value);
}

/** The shape the next generate relies on; content is the drift test's job. */
function inspectLatestSnapshot(snapshot) {
  if (!isPlainObject(snapshot)) {
    return [`meta/${LATEST_SNAPSHOT} is not a JSON object`];
  }
  const problems = [];
  if (snapshot.version !== '6') problems.push(`meta/${LATEST_SNAPSHOT} version is not 6`);
  if (snapshot.dialect !== 'sqlite') problems.push(`meta/${LATEST_SNAPSHOT} dialect is not sqlite`);
  if (typeof snapshot.id !== 'string' || snapshot.id.trim() === '') {
    problems.push(`meta/${LATEST_SNAPSHOT} has no id`);
  }
  if (!isPlainObject(snapshot.tables)) {
    problems.push(`meta/${LATEST_SNAPSHOT} has no tables object`);
  }
  if (!isPlainObject(snapshot.views)) {
    problems.push(`meta/${LATEST_SNAPSHOT} has no views object`);
  }
  if (!isPlainObject(snapshot.enums)) {
    problems.push(`meta/${LATEST_SNAPSHOT} has no enums object`);
  }
  if (
    !isPlainObject(snapshot._meta) ||
    !isPlainObject(snapshot._meta.tables) ||
    !isPlainObject(snapshot._meta.columns)
  ) {
    problems.push(`meta/${LATEST_SNAPSHOT} has no _meta object`);
  }
  return problems;
}

/** Read the chain off disk into the shape {@link inspectMigrationChain} takes. */
export function readMigrationChain(migrationsFolder) {
  const journalPath = resolve(migrationsFolder, 'meta', '_journal.json');
  if (!existsSync(journalPath)) {
    throw new Error(`No migration journal at ${journalPath}`);
  }
  const journal = JSON.parse(readFileSync(journalPath, 'utf8'));
  const sqlTags = new Set(
    readdirSync(migrationsFolder)
      .filter(name => name.endsWith('.sql'))
      .map(name => name.slice(0, -'.sql'.length))
  );
  const metaFiles = readdirSync(resolve(migrationsFolder, 'meta'));
  let latestSnapshot = null;
  if (metaFiles.includes(LATEST_SNAPSHOT)) {
    try {
      latestSnapshot = JSON.parse(
        readFileSync(resolve(migrationsFolder, 'meta', LATEST_SNAPSHOT), 'utf8')
      );
    } catch {
      // Reported as "not a JSON object" instead of crashing the gate.
    }
  }
  return { journal, sqlTags, metaFiles, latestSnapshot };
}

const MIGRATIONS_FOLDER = resolve(process.cwd(), 'packages/server/src/db/migrations');

// Compare real paths on both sides so symlinked checkouts and Windows drive-letter
// casing still run the gate instead of exiting 0 silently.
export function isMainModule(entryPath, moduleUrl = import.meta.url) {
  if (!entryPath) return false;
  try {
    return realpathSync(fileURLToPath(moduleUrl)) === realpathSync(entryPath);
  } catch {
    return false;
  }
}

if (isMainModule(process.argv[1])) {
  const problems = inspectMigrationChain(readMigrationChain(MIGRATIONS_FOLDER));
  if (problems.length > 0) {
    console.error('Migration chain check failed:');
    for (const problem of problems) console.error(`- ${problem}`);
    process.exit(1);
  }
  console.log('Migration chain check passed.');
}
