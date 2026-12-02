import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import test from 'node:test';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

import {
  inspectMigrationChain,
  isMainModule,
  readMigrationChain,
} from './check-migration-chain.mjs';

/** A minimal sound chain: two migrations, the journal and one canonical snapshot. */
function soundChain() {
  return {
    journal: {
      entries: [
        { idx: 54, when: 100, tag: '0054_split_return_state' },
        { idx: 55, when: 200, tag: '0055_retail_inventory_counts' },
      ],
    },
    sqlTags: new Set(['0054_split_return_state', '0055_retail_inventory_counts']),
    metaFiles: ['_journal.json', 'latest_snapshot.json'],
    latestSnapshot: {
      version: '6',
      dialect: 'sqlite',
      id: 'b',
      prevId: 'a',
      tables: {},
      views: {},
      enums: {},
      _meta: { tables: {}, columns: {} },
    },
  };
}

test('a sound chain reports nothing', () => {
  assert.deepEqual(inspectMigrationChain(soundChain()), []);
});

test('catches a journal entry whose file does not exist', () => {
  // Incident 1: a rebase renumbered the journal but not the file. Nothing
  // else fails until the migrator reads the entry at boot.
  const chain = soundChain();
  chain.sqlTags.delete('0055_retail_inventory_counts');
  chain.sqlTags.add('0054_retail_inventory_counts');
  const problems = inspectMigrationChain(chain);
  assert.match(problems.join('\n'), /0055_retail_inventory_counts\.sql, which does not exist/);
  assert.match(problems.join('\n'), /0054_retail_inventory_counts\.sql is not referenced/);
});

test('catches a numbered snapshot that db:generate never promoted', () => {
  // A direct drizzle-kit generate leaves the old per-migration file behind.
  const chain = soundChain();
  chain.metaFiles.push('0056_snapshot.json');
  assert.match(
    inspectMigrationChain(chain).join('\n'),
    /meta\/0056_snapshot\.json must not exist; run pnpm --filter @puntovivo\/server run db:generate/
  );
});

test('catches any other file in meta/', () => {
  for (const extra of ['notes.txt', '_latest_snapshot.json.tmp.42', '0055_snapshot.json']) {
    const chain = soundChain();
    chain.metaFiles.push(extra);
    assert.match(
      inspectMigrationChain(chain).join('\n'),
      new RegExp(`meta/${extra.replace(/\./g, '\\.')} must not exist`)
    );
  }
});

test('catches a missing canonical snapshot', () => {
  const chain = soundChain();
  chain.metaFiles = ['_journal.json'];
  chain.latestSnapshot = null;
  const problems = inspectMigrationChain(chain);
  assert.equal(problems.length, 1);
  assert.match(problems[0], /latest_snapshot\.json is missing/);
});

test('catches a canonical snapshot with the wrong shape', () => {
  for (const [patch, pattern] of [
    [{ version: '7' }, /version is not 6/],
    [{ dialect: 'postgresql' }, /dialect is not sqlite/],
    [{ id: '' }, /has no id/],
    [{ id: '   ' }, /has no id/],
    [{ tables: [] }, /has no tables object/],
    [{ tables: null }, /has no tables object/],
    [{ views: null }, /has no views object/],
    [{ enums: [] }, /has no enums object/],
    [{ _meta: {} }, /has no _meta object/],
  ]) {
    const chain = soundChain();
    chain.latestSnapshot = { ...chain.latestSnapshot, ...patch };
    assert.match(inspectMigrationChain(chain).join('\n'), pattern);
  }
  for (const badRoot of [null, [], 'not-an-object']) {
    const chain = soundChain();
    chain.latestSnapshot = badRoot;
    assert.match(inspectMigrationChain(chain).join('\n'), /is not a JSON object/);
  }
});

test('catches a duplicated index, timestamp, or tag', () => {
  for (const [field, value, pattern] of [
    ['idx', 54, /journal index 54 is used by both/],
    ['when', 100, /journal timestamp 100 is used by both/],
    ['tag', '0054_split_return_state', /journal tag 0054_split_return_state is used by both/],
  ]) {
    const chain = soundChain();
    chain.journal.entries[1][field] = value;
    if (field === 'tag') chain.sqlTags.delete('0055_retail_inventory_counts');
    assert.match(inspectMigrationChain(chain).join('\n'), pattern, `field ${field}`);
  }
});

test('catches an entry that does not advance the chain', () => {
  const chain = soundChain();
  chain.journal.entries[1].when = 50;
  assert.match(
    inspectMigrationChain(chain).join('\n'),
    /0055_retail_inventory_counts does not advance past 0054_split_return_state/
  );
});

test('the repository chain itself is sound', () => {
  // The gate must agree with the tree it ships in, or it is decoration.
  const folder = resolve(process.cwd(), 'packages/server/src/db/migrations');
  assert.deepEqual(inspectMigrationChain(readMigrationChain(folder)), []);
});

const GATE = resolve(import.meta.dirname, 'check-migration-chain.mjs');

test('the entry guard recognises the script itself, symlinks included', () => {
  const dir = mkdtempSync(join(tmpdir(), 'chain-gate-'));
  try {
    const moduleUrl = pathToFileURL(GATE).href;
    assert.equal(isMainModule(GATE, moduleUrl), true);
    assert.equal(isMainModule(undefined, moduleUrl), false);
    assert.equal(isMainModule(join(dir, 'missing.mjs'), moduleUrl), false);
    assert.equal(isMainModule(import.meta.filename, moduleUrl), false);
    try {
      const link = join(dir, 'gate.mjs');
      symlinkSync(GATE, link);
      assert.equal(isMainModule(link, moduleUrl), true);
    } catch (error) {
      // Symlinks can need elevated rights on Windows: the direct case still counts.
      if (error?.code !== 'EPERM') throw error;
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('reading a folder without a chain fails instead of reporting a sound one', () => {
  const dir = mkdtempSync(join(tmpdir(), 'chain-gate-empty-'));
  try {
    assert.throws(() => readMigrationChain(dir));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test('readMigrationChain handles missing, malformed, and non-object latest_snapshot.json on disk', () => {
  const dir = mkdtempSync(join(tmpdir(), 'chain-gate-disk-'));
  try {
    const meta = join(dir, 'meta');
    mkdirSync(meta);
    writeFileSync(
      join(meta, '_journal.json'),
      JSON.stringify({
        version: '7',
        dialect: 'sqlite',
        entries: [{ idx: 0, when: 100, tag: '0000_base' }],
      })
    );
    writeFileSync(join(dir, '0000_base.sql'), 'SELECT 1;');

    assert.match(
      inspectMigrationChain(readMigrationChain(dir)).join('\n'),
      /latest_snapshot\.json is missing/
    );

    writeFileSync(join(meta, 'latest_snapshot.json'), '{not valid json');
    assert.match(inspectMigrationChain(readMigrationChain(dir)).join('\n'), /is not a JSON object/);

    writeFileSync(join(meta, 'latest_snapshot.json'), '[]');
    assert.match(inspectMigrationChain(readMigrationChain(dir)).join('\n'), /is not a JSON object/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
