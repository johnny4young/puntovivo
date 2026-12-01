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
import { touchedObjects, unexplainedObjects } from './snapshot-diff.mjs';

const PACKAGE_DIR = resolve(import.meta.dirname, '..');
const REAL_MIGRATIONS = join(PACKAGE_DIR, 'src', 'db', 'migrations');
const silent = () => {};

function snapshot(id, prevId, extra = {}) {
  return {
    version: '6',
    dialect: 'sqlite',
    id,
    prevId,
    tables: {},
    views: {},
    enums: {},
    _meta: { tables: {}, columns: {} },
    internal: { indexes: {} },
    ...extra,
  };
}

function table(name, columns, indexes = {}) {
  const column = column => ({
    name: column,
    type: 'text',
    primaryKey: column === 'id',
    notNull: true,
    autoincrement: false,
  });
  return {
    name,
    columns: Object.fromEntries(columns.map(name => [name, column(name)])),
    indexes,
    foreignKeys: {},
    compositePrimaryKeys: {},
    uniqueConstraints: {},
    checkConstraints: {},
  };
}

const BASE_TABLES = { t: table('t', ['id']) };
// What the branch migration adds on top of BASE_TABLES, and the SQL drizzle-kit wrote for it.
const BRANCH_TABLES = {
  t: table('t', ['id', 'extra'], {
    idx_t_extra: { name: 'idx_t_extra', columns: ['extra'], isUnique: false },
  }),
};
const BRANCH_SQL =
  'ALTER TABLE `t` ADD `extra` text NOT NULL;--> statement-breakpoint\nCREATE INDEX `idx_t_extra` ON `t` (`extra`);';

/** A migrations folder at idx 1 whose latest snapshot is `b`. */
function fixture() {
  const dir = mkdtempSync(join(tmpdir(), 'generate-migration-'));
  const meta = join(dir, 'meta');
  mkdirSync(meta);
  writeJournal(dir, ['0000_base', '0001_next']);
  for (const tag of ['0000_base', '0001_next']) writeFileSync(join(dir, `${tag}.sql`), '');
  writeFileSync(
    join(meta, 'latest_snapshot.json'),
    serializeSnapshot(snapshot('b', 'a', { tables: BASE_TABLES }))
  );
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
function addMigration(dir, tag, content, sql = 'SELECT 1;') {
  const journal = JSON.parse(readFileSync(join(dir, 'meta', '_journal.json'), 'utf8'));
  writeJournal(dir, [...journal.entries.map(entry => entry.tag), tag]);
  writeFileSync(join(dir, `${tag}.sql`), sql);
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

async function withFixture(run) {
  const dir = fixture();
  try {
    await run(dir);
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

test('a canonical meta/ is left untouched', async () => {
  await withFixture(async dir => {
    const before = tree(dir);
    assert.equal(await reconcileMeta(join(dir, 'meta')), null);
    assert.deepEqual(tree(dir), before);
  });
});

test('adopts the numbered snapshot an old-format branch carries', async () => {
  await withFixture(async dir => {
    const branch = snapshot('c', 'b', { tables: BRANCH_TABLES });
    // Non-canonical key order, as drizzle-kit writes it.
    addMigration(dir, '0002_branch', { tables: BRANCH_TABLES, ...branch }, BRANCH_SQL);
    assert.equal(await reconcileMeta(join(dir, 'meta')), '0002_snapshot.json');
    assert.deepEqual(readdirSync(join(dir, 'meta')).sort(), [
      '_journal.json',
      'latest_snapshot.json',
    ]);
    const latest = readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8');
    assert.equal(latest, serializeSnapshot(branch));
    assert.equal(readFileSync(join(dir, '0002_branch.sql'), 'utf8'), BRANCH_SQL);
  });
});

test('drops a numbered snapshot that was already promoted', async () => {
  // A branch stacked on an adopted one replays the same snapshot after its rebase.
  await withFixture(async dir => {
    const branch = snapshot('c', 'b', { tables: BRANCH_TABLES });
    addMigration(dir, '0002_branch', branch, BRANCH_SQL);
    await reconcileMeta(join(dir, 'meta'));
    const latest = readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8');
    writeFileSync(join(dir, 'meta', '0002_snapshot.json'), JSON.stringify(branch));
    assert.equal(await reconcileMeta(join(dir, 'meta')), '0002_snapshot.json');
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
    'a snapshot that also carries changes main made since': dir =>
      // Right prevId, but built on an older main: it still lacks table u's rename to v.
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'b', { tables: { ...BRANCH_TABLES, u: table('u', ['id']) } }),
        BRANCH_SQL
      ),
    'a snapshot whose drops and adds could be renames': dir =>
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'b', { tables: { t: table('t', ['renamed']) } }),
        BRANCH_SQL
      ),
    'a snapshot drizzle-kit cannot read': dir =>
      addMigration(
        dir,
        '0002_branch',
        { version: '6', dialect: 'sqlite', id: 'c', prevId: 'b', tables: BRANCH_TABLES },
        BRANCH_SQL
      ),
  };
  const messages = {
    'a snapshot that also carries changes main made since':
      /changes u, which 0002_branch\.sql never touches/,
    'a snapshot whose drops and adds could be renames':
      /cannot be verified.*t has columns both dropped and created/,
    'a snapshot drizzle-kit cannot read': /is not a drizzle-kit sqlite snapshot/,
  };
  for (const [name, arrange] of Object.entries(cases)) {
    await t.test(name, () =>
      withFixture(async dir => {
        arrange(dir);
        const before = tree(dir);
        await assert.rejects(reconcileMeta(join(dir, 'meta')), error => {
          assert.ok(error instanceof GenerateMigrationError, error.stack);
          if (messages[name]) assert.match(error.message, messages[name]);
          return true;
        });
        assert.deepEqual(tree(dir), before);
      })
    );
  }
});

test('fails closed when there is nothing to generate from', async () => {
  await withFixture(async dir => {
    rmSync(join(dir, 'meta', 'latest_snapshot.json'));
    const before = tree(dir);
    let spawned = false;
    await assert.rejects(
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
  await withFixture(async dir => {
    rmSync(join(dir, 'meta', '_journal.json'));
    await assert.rejects(reconcileMeta(join(dir, 'meta')), /No migration journal/);
  });
});

test('promotes what drizzle-kit wrote and propagates its failures', async () => {
  await withFixture(async dir => {
    const run = spawn =>
      generateMigration({
        packageDir: PACKAGE_DIR,
        migrationsDir: dir,
        drizzleArgs: [],
        spawn,
        log: silent,
      });

    const before = tree(dir);
    assert.equal(await run(() => ({ status: 0 })), 0, 'no schema changes');
    assert.deepEqual(tree(dir), before);

    assert.equal(await run(() => ({ status: 7 })), 7, 'drizzle-kit failure');
    assert.equal(await run(() => ({ status: null, signal: 'SIGINT' })), 1, 'cancelled prompt');
    assert.deepEqual(tree(dir), before);

    assert.equal(
      await run(() => {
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

    await assert.rejects(
      run(() => {
        writeFileSync(join(dir, 'meta', '0003_snapshot.json'), '{}');
        return { status: 0 };
      }),
      /without a journal entry/
    );
  });
});

test('real drizzle-kit generates in place and the snapshot diff stays minimal', async () => {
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
    assert.equal(await run([]), 0);
    assert.deepEqual(tree(dir), before, 'no schema changes must not touch meta/');

    assert.equal(await run(['--custom', '--name=probe']), 0);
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

test('objects a statement touches are matched as whole names in the SQL', () => {
  const statements = [
    'DROP INDEX `idx_sale_returns_tenant_created`;',
    'CREATE INDEX IF NOT EXISTS `idx_sale_returns_tenant` ON `sale_returns` (`tenant_id`);',
    'CREATE TABLE `__new_sale_payments` (\n\t`id` text PRIMARY KEY NOT NULL\n);\n',
    'INSERT INTO `__new_sale_payments`("id") SELECT "id" FROM `sale_payments`;',
    'ALTER TABLE `__new_sale_payments` RENAME TO `sale_payments`;',
    'ALTER TABLE `t` DROP COLUMN `gone`;',
  ];
  assert.deepEqual(touchedObjects(statements).sort(), [
    'gone',
    'idx_sale_returns_tenant',
    'idx_sale_returns_tenant_created',
    'sale_payments',
    'sale_returns',
    't',
  ]);
  // IF EXISTS, a rebuild table or bare names still explain an object; a longer name does not.
  const sql =
    'DROP INDEX IF EXISTS `idx_sale_returns_tenant_created`;\nCREATE TABLE `__new_sale_payments` (`id` text);\nALTER TABLE t DROP COLUMN gone;';
  assert.deepEqual(unexplainedObjects(statements, sql), [
    'idx_sale_returns_tenant',
    'sale_returns',
  ]);
});
