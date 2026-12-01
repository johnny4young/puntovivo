import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative, resolve } from 'node:path';
import test from 'node:test';

import {
  GenerateMigrationError,
  canonicalize,
  generateMigration,
  parseArguments,
  reconcileMeta,
  serializeSnapshot,
} from './generate-migration.mjs';

const PACKAGE_DIR = resolve(import.meta.dirname, '..');
const REAL_MIGRATIONS = join(PACKAGE_DIR, 'src', 'db', 'migrations');
const silent = () => {};

function snapshot(id, prevId, extra = {}) {
  return { version: '6', dialect: 'sqlite', id, prevId, tables: {}, ...extra };
}

/** A migrations folder at idx 1 whose latest snapshot is `b`. */
function fixture() {
  const dir = mkdtempSync(join(tmpdir(), 'generate-migration-'));
  const meta = join(dir, 'meta');
  mkdirSync(meta);
  writeJournal(dir, ['0000_base', '0001_next']);
  for (const tag of ['0000_base', '0001_next']) writeFileSync(join(dir, `${tag}.sql`), '');
  writeFileSync(join(meta, 'latest_snapshot.json'), serializeSnapshot(snapshot('b', 'a')));
  return dir;
}

function writeJournal(dir, tags) {
  const entries = tags.map((tag, idx) => ({
    idx,
    version: '6',
    when: 100 + idx,
    tag,
    breakpoints: true,
  }));
  writeFileSync(
    join(dir, 'meta', '_journal.json'),
    JSON.stringify({ version: '7', dialect: 'sqlite', entries })
  );
}

/** What drizzle-kit writes for a new migration: SQL, journal entry, numbered snapshot. */
function addMigration(dir, tag, content) {
  const journal = JSON.parse(readFileSync(join(dir, 'meta', '_journal.json'), 'utf8'));
  writeJournal(dir, [...journal.entries.map(entry => entry.tag), tag]);
  writeFileSync(join(dir, `${tag}.sql`), 'SELECT 1;');
  writeFileSync(join(dir, 'meta', `${tag.slice(0, 4)}_snapshot.json`), JSON.stringify(content));
}

function tree(dir) {
  const files = {};
  for (const name of readdirSync(dir, { recursive: true })) {
    const path = join(dir, name);
    if (name.endsWith('.json') || name.endsWith('.sql') || name.includes('.tmp')) {
      files[name] = readFileSync(path, 'utf8');
    }
  }
  return files;
}

function withFixture(run) {
  const dir = fixture();
  try {
    run(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test('canonical form sorts keys recursively and keeps array order', () => {
  const value = { b: 1, a: { d: [3, 1, { z: 1, y: 2 }], c: null } };
  assert.equal(
    JSON.stringify(canonicalize(value)),
    '{"a":{"c":null,"d":[3,1,{"y":2,"z":1}]},"b":1}'
  );
  assert.equal(serializeSnapshot({ b: 1, a: 2 }), '{\n  "a": 2,\n  "b": 1\n}\n');
});

test('flags that move meta/ or rename snapshots are refused in both spellings', () => {
  for (const flag of [
    '--config',
    '--out',
    '--schema',
    '--dialect',
    '--prefix',
    '--driver',
    '--casing',
  ]) {
    assert.throws(() => parseArguments([`${flag}=x`]), GenerateMigrationError, flag);
    assert.throws(() => parseArguments([flag, 'x']), GenerateMigrationError, flag);
  }
  assert.deepEqual(parseArguments(['--', '--name=probe', '--custom']), [
    '--name=probe',
    '--custom',
  ]);
});

test('a canonical meta/ is left untouched', () => {
  withFixture(dir => {
    const before = tree(dir);
    assert.equal(reconcileMeta(join(dir, 'meta')), null);
    assert.deepEqual(tree(dir), before);
  });
});

test('adopts the numbered snapshot an old-format branch carries', () => {
  withFixture(dir => {
    addMigration(dir, '0002_branch', snapshot('c', 'b', { tables: { t: { z: 1, a: 2 } } }));
    const sql = readFileSync(join(dir, '0002_branch.sql'), 'utf8');
    assert.equal(reconcileMeta(join(dir, 'meta')), '0002_snapshot.json');
    assert.deepEqual(readdirSync(join(dir, 'meta')).sort(), [
      '_journal.json',
      'latest_snapshot.json',
    ]);
    const latest = readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8');
    assert.equal(latest, serializeSnapshot(snapshot('c', 'b', { tables: { t: { a: 2, z: 1 } } })));
    assert.equal(readFileSync(join(dir, '0002_branch.sql'), 'utf8'), sql);
  });
});

test('drops a numbered snapshot that was already promoted', () => {
  // A branch stacked on an adopted one replays the same snapshot after its rebase.
  withFixture(dir => {
    addMigration(dir, '0002_branch', snapshot('c', 'b', { tables: { t: { z: 1, a: 2 } } }));
    reconcileMeta(join(dir, 'meta'));
    const latest = readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8');
    writeFileSync(
      join(dir, 'meta', '0002_snapshot.json'),
      JSON.stringify(snapshot('c', 'b', { tables: { t: { z: 1, a: 2 } } }))
    );
    assert.equal(reconcileMeta(join(dir, 'meta')), '0002_snapshot.json');
    assert.deepEqual(readdirSync(join(dir, 'meta')).sort(), [
      '_journal.json',
      'latest_snapshot.json',
    ]);
    assert.equal(readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8'), latest);
  });
});

test('refuses to adopt without mutating anything', async t => {
  const cases = {
    'a snapshot generated from another parent': dir =>
      addMigration(dir, '0002_branch', snapshot('c', 'stale')),
    'two numbered snapshots': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b'));
      writeFileSync(join(dir, 'meta', '0001_snapshot.json'), JSON.stringify(snapshot('b', 'a')));
    },
    'a number that is not the newest journal entry': dir =>
      writeFileSync(join(dir, 'meta', '0005_snapshot.json'), JSON.stringify(snapshot('c', 'b'))),
    'a tag whose prefix disagrees with its index': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b'));
      const journalPath = join(dir, 'meta', '_journal.json');
      const journal = JSON.parse(readFileSync(journalPath, 'utf8'));
      journal.entries.at(-1).tag = '0003_branch';
      writeFileSync(journalPath, JSON.stringify(journal));
      writeFileSync(join(dir, '0003_branch.sql'), '');
    },
    'a snapshot without its SQL file': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b'));
      rmSync(join(dir, '0002_branch.sql'));
    },
  };
  for (const [name, arrange] of Object.entries(cases)) {
    await t.test(name, () =>
      withFixture(dir => {
        arrange(dir);
        const before = tree(dir);
        assert.throws(() => reconcileMeta(join(dir, 'meta')), GenerateMigrationError);
        assert.deepEqual(tree(dir), before);
      })
    );
  }
});

test('fails closed when there is nothing to generate from', () => {
  withFixture(dir => {
    rmSync(join(dir, 'meta', 'latest_snapshot.json'));
    const before = tree(dir);
    let spawned = false;
    assert.throws(
      () =>
        generateMigration({
          packageDir: PACKAGE_DIR,
          migrationsDir: dir,
          drizzleArgs: [],
          spawn: () => {
            spawned = true;
            return { status: 0 };
          },
          log: silent,
        }),
      /refusing to generate against an empty schema/
    );
    assert.equal(spawned, false);
    assert.deepEqual(tree(dir), before);
  });
  withFixture(dir => {
    rmSync(join(dir, 'meta', '_journal.json'));
    assert.throws(() => reconcileMeta(join(dir, 'meta')), /No migration journal/);
  });
});

test('promotes what drizzle-kit wrote and propagates its failures', () => {
  withFixture(dir => {
    const run = spawn =>
      generateMigration({
        packageDir: PACKAGE_DIR,
        migrationsDir: dir,
        drizzleArgs: [],
        spawn,
        log: silent,
      });

    const before = tree(dir);
    assert.equal(
      run(() => ({ status: 0 })),
      0,
      'no schema changes'
    );
    assert.deepEqual(tree(dir), before);

    assert.equal(
      run(() => ({ status: 7 })),
      7,
      'drizzle-kit failure'
    );
    assert.equal(
      run(() => ({ status: null, signal: 'SIGINT' })),
      1,
      'cancelled prompt'
    );
    assert.deepEqual(tree(dir), before);

    assert.equal(
      run(() => {
        addMigration(dir, '0002_new', snapshot('c', 'b'));
        return { status: 0 };
      }),
      0
    );
    assert.deepEqual(readdirSync(join(dir, 'meta')).sort(), [
      '_journal.json',
      'latest_snapshot.json',
    ]);
    assert.equal(
      readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8'),
      serializeSnapshot(snapshot('c', 'b'))
    );

    assert.throws(
      () =>
        run(() => {
          writeFileSync(join(dir, 'meta', '0003_snapshot.json'), '{}');
          return { status: 0 };
        }),
      /without a journal entry/
    );
  });
});

test('real drizzle-kit generates in place and the snapshot diff stays minimal', () => {
  // drizzle-kit resolves out relative to its cwd, so the copy lives inside the package.
  const dir = mkdtempSync(join(PACKAGE_DIR, '.generate-migration-test-'));
  try {
    mkdirSync(join(dir, 'meta'));
    for (const name of ['_journal.json', 'latest_snapshot.json']) {
      cpSync(join(REAL_MIGRATIONS, 'meta', name), join(dir, 'meta', name));
    }
    const out = `--out=./${relative(PACKAGE_DIR, dir).split('\\').join('/')}`;
    const run = extra =>
      generateMigration({
        packageDir: PACKAGE_DIR,
        migrationsDir: dir,
        drizzleArgs: ['--dialect=sqlite', '--schema=./src/db/schema.ts', out, ...extra],
        spawn: (command, args, options) => spawnSync(command, args, { ...options, stdio: 'pipe' }),
        log: silent,
      });

    const before = tree(dir);
    assert.equal(run([]), 0);
    assert.deepEqual(tree(dir), before, 'no schema changes must not touch meta/');

    assert.equal(run(['--custom', '--name=probe']), 0);
    const sql = readdirSync(dir).filter(name => name.endsWith('.sql'));
    assert.equal(sql.length, 1);
    assert.match(sql[0], /^\d{4}_probe\.sql$/);
    assert.deepEqual(readdirSync(join(dir, 'meta')).sort(), [
      '_journal.json',
      'latest_snapshot.json',
    ]);

    const previous = before[join('meta', 'latest_snapshot.json')].split('\n');
    const current = readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8').split('\n');
    assert.equal(current.length, previous.length);
    const changed = current.filter((line, index) => line !== previous[index]);
    assert.equal(changed.length, 2, `only id and prevId change, got ${changed.join(' | ')}`);
    assert.ok(changed.every(line => /^ {2}"(id|prevId)": /.test(line)));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  assert.equal(existsSync(dir), false);
});
