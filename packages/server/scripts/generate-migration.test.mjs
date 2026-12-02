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
  isMainModule,
  parseArguments,
  reconcileMeta,
  serializeSnapshot,
} from './generate-migration.mjs';
import { renameAmbiguities, touchedObjects, unexplainedObjects } from './snapshot-diff.mjs';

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
  for (const entry of readdirSync(dir, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const fullPath = join(entry.parentPath, entry.name);
    files[relative(dir, fullPath)] = readFileSync(fullPath, 'utf8');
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
    assert.throws(() => parseArguments([flag]), GenerateMigrationError, `${flag} bare`);
    assert.throws(() => parseArguments(['--', `${flag}=x`]), GenerateMigrationError, `-- ${flag}`);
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

test('drops a numbered snapshot that was already promoted (including CRLF latest)', async () => {
  // A branch stacked on an adopted one replays the same snapshot after its rebase.
  await withFixture(async dir => {
    const branch = snapshot('c', 'b', { tables: BRANCH_TABLES });
    addMigration(dir, '0002_branch', branch, BRANCH_SQL);
    await reconcileMeta(join(dir, 'meta'));
    const latestPath = join(dir, 'meta', 'latest_snapshot.json');
    const latestCrlf = readFileSync(latestPath, 'utf8').replaceAll('\n', '\r\n');
    writeFileSync(latestPath, latestCrlf);
    writeFileSync(join(dir, 'meta', '0002_snapshot.json'), JSON.stringify(branch));
    assert.equal(await reconcileMeta(join(dir, 'meta')), '0002_snapshot.json');
    assert.deepEqual(readdirSync(join(dir, 'meta')).sort(), [
      '_journal.json',
      'latest_snapshot.json',
    ]);
    assert.equal(readFileSync(latestPath, 'utf8'), latestCrlf);
  });
});

test('refuses to adopt without mutating anything', async t => {
  const cases = {
    'a snapshot generated from another parent': dir =>
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'stale', { tables: BRANCH_TABLES }),
        BRANCH_SQL
      ),
    'two numbered snapshots': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b', { tables: BRANCH_TABLES }), BRANCH_SQL);
      writeFileSync(
        join(dir, 'meta', '0001_snapshot.json'),
        JSON.stringify(snapshot('b', 'a', { tables: BASE_TABLES }))
      );
    },
    'a number that is not the newest journal entry': dir =>
      writeFileSync(
        join(dir, 'meta', '0005_snapshot.json'),
        JSON.stringify(snapshot('c', 'b', { tables: BRANCH_TABLES }))
      ),
    'a tag whose prefix disagrees with its index': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b', { tables: BRANCH_TABLES }), BRANCH_SQL);
      const journalPath = join(dir, 'meta', '_journal.json');
      const journal = JSON.parse(readFileSync(journalPath, 'utf8'));
      journal.entries.at(-1).tag = '0003_branch';
      writeFileSync(journalPath, JSON.stringify(journal));
      writeFileSync(join(dir, '0003_branch.sql'), BRANCH_SQL);
    },
    'a snapshot without its SQL file': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b', { tables: BRANCH_TABLES }), BRANCH_SQL);
      rmSync(join(dir, '0002_branch.sql'));
    },
    'an unexpected non-underscore file in meta/': dir =>
      writeFileSync(join(dir, 'meta', 'old_snapshot.json'), JSON.stringify(snapshot('x', 'a'))),
    'corrupt JSON in the pending snapshot': dir => {
      addMigration(dir, '0002_branch', snapshot('c', 'b', { tables: BRANCH_TABLES }), BRANCH_SQL);
      writeFileSync(join(dir, 'meta', '0002_snapshot.json'), '<<<<<<< HEAD\n{');
    },
    'a latest_snapshot.json missing its id': dir => {
      const latestPath = join(dir, 'meta', 'latest_snapshot.json');
      const broken = JSON.parse(readFileSync(latestPath, 'utf8'));
      delete broken.id;
      writeFileSync(latestPath, JSON.stringify(broken));
      const branch = snapshot('c', 'b', { tables: BRANCH_TABLES });
      delete branch.prevId;
      addMigration(dir, '0002_branch', branch, BRANCH_SQL);
    },
    'a pending snapshot missing its id': dir =>
      addMigration(dir, '0002_branch', snapshot('', 'b', { tables: BRANCH_TABLES }), BRANCH_SQL),
    'a snapshot that also carries changes main made since': dir =>
      // Right prevId, but built on an older main: it still lacks table u's rename to v.
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'b', { tables: { ...BRANCH_TABLES, u: table('u', ['id']) } }),
        BRANCH_SQL
      ),
    'a snapshot that adds an unexplained column on the touched table': dir =>
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'b', {
          tables: {
            t: table('t', ['id', 'extra', 'leaked'], BRANCH_TABLES.t.indexes),
          },
        }),
        BRANCH_SQL
      ),
    'a snapshot that reverts a main column type via table rebuild when SQL did not rebuild':
      dir => {
        const latestPath = join(dir, 'meta', 'latest_snapshot.json');
        const mainTable = table('t', ['id', 'amount']);
        mainTable.columns.amount.type = 'integer';
        writeFileSync(
          latestPath,
          serializeSnapshot(snapshot('b', 'a', { tables: { t: mainTable } }))
        );
        const staleTable = table('t', ['id', 'amount', 'extra'], BRANCH_TABLES.t.indexes);
        staleTable.columns.amount.type = 'text';
        staleTable.columns.amount.notNull = false;
        addMigration(
          dir,
          '0002_branch',
          snapshot('c', 'b', { tables: { t: staleTable } }),
          BRANCH_SQL
        );
      },
    'a snapshot whose drops and adds could be renames': dir =>
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'b', { tables: { t: table('t', ['renamed']) } }),
        BRANCH_SQL
      ),
    'a snapshot whose view drops and adds could be renames': dir => {
      const latestPath = join(dir, 'meta', 'latest_snapshot.json');
      writeFileSync(
        latestPath,
        serializeSnapshot(
          snapshot('b', 'a', {
            tables: BASE_TABLES,
            views: {
              old_v: { name: 'old_v', columns: {}, definition: 'SELECT 1', isExisting: false },
            },
          })
        )
      );
      addMigration(
        dir,
        '0002_branch',
        snapshot('c', 'b', {
          tables: BRANCH_TABLES,
          views: {
            new_v: { name: 'new_v', columns: {}, definition: 'SELECT 1', isExisting: false },
          },
        }),
        BRANCH_SQL
      );
    },
    'a snapshot drizzle-kit cannot read': dir =>
      addMigration(
        dir,
        '0002_branch',
        { version: '6', dialect: 'sqlite', id: 'c', prevId: 'b', tables: BRANCH_TABLES },
        BRANCH_SQL
      ),
  };
  const messages = {
    'a snapshot generated from another parent':
      /generated from stale, not from latest_snapshot\.json/,
    'two numbered snapshots': /only one pending snapshot can be adopted/,
    'a number that is not the newest journal entry': /does not belong to the newest journal entry/,
    'a tag whose prefix disagrees with its index': /does not belong to the newest journal entry/,
    'a snapshot without its SQL file': /has no 0002_branch\.sql beside it/,
    'an unexpected non-underscore file in meta/': /unexpected file\(s\) \(old_snapshot\.json\)/,
    'corrupt JSON in the pending snapshot': /Invalid JSON at .*0002_snapshot\.json/,
    'a latest_snapshot.json missing its id': /latest_snapshot\.json has no id/,
    'a pending snapshot missing its id': /0002_snapshot\.json has no id/,
    'a snapshot that also carries changes main made since':
      /changes u, which 0002_branch\.sql never touches/,
    'a snapshot that adds an unexplained column on the touched table':
      /changes leaked, which 0002_branch\.sql never touches/,
    'a snapshot that reverts a main column type via table rebuild when SQL did not rebuild':
      /changes t, which 0002_branch\.sql never touches/,
    'a snapshot whose drops and adds could be renames':
      /cannot be verified.*t has columns both dropped and created/,
    'a snapshot whose view drops and adds could be renames':
      /cannot be verified.*views were both dropped and created/,
    'a snapshot drizzle-kit cannot read': /is not a drizzle-kit sqlite snapshot/,
  };
  for (const [name, arrange] of Object.entries(cases)) {
    assert.ok(messages[name], `missing expected message regex for "${name}"`);
    await t.test(name, () =>
      withFixture(async dir => {
        arrange(dir);
        const before = tree(dir);
        await assert.rejects(reconcileMeta(join(dir, 'meta')), error => {
          assert.ok(error instanceof GenerateMigrationError, error.stack);
          assert.match(error.message, messages[name]);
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
    await assert.rejects(
      run(() => ({ error: new Error('ENOENT') })),
      /ENOENT/
    );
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

    const previousText = before[join('meta', 'latest_snapshot.json')].replaceAll('\r\n', '\n');
    const currentText = readFileSync(join(dir, 'meta', 'latest_snapshot.json'), 'utf8');
    const previous = previousText.split('\n');
    const current = currentText.split('\n');
    assert.equal(current.length, previous.length);
    const changed = current.filter((line, index) => line !== previous[index]);
    assert.equal(changed.length, 2, `only id and prevId change, got ${changed.join(' | ')}`);
    assert.ok(changed.every(line => /^ {2}"(id|prevId)": /.test(line)));
    assert.equal(JSON.parse(currentText).prevId, JSON.parse(previousText).id);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
  assert.equal(existsSync(dir), false);
});

test('objects a statement touches are matched as whole names in the SQL', () => {
  const statements = [
    'DROP INDEX `idx_sale_returns_tenant_created`;',
    'CREATE UNIQUE INDEX IF NOT EXISTS `idx_sale_returns_tenant` ON `sale_returns` (`tenant_id`);',
    "CREATE TABLE `__new_sale_payments` (\n\t`id` text PRIMARY KEY NOT NULL DEFAULT 'SEND TO `admin`'\n);\n",
    'INSERT INTO `__new_sale_payments`("id") SELECT "id" FROM `sale_payments`;',
    'ALTER TABLE `__new_sale_payments` RENAME TO `sale_payments`;',
    'ALTER TABLE `t` ADD `added_col` text NOT NULL;',
    'ALTER TABLE `t` DROP COLUMN `gone`;',
    'CREATE VIEW `v_active` AS SELECT 1;',
    'DROP TABLE `obsolete`;',
  ];
  assert.deepEqual(touchedObjects(statements).sort(), [
    'added_col',
    'gone',
    'idx_sale_returns_tenant',
    'idx_sale_returns_tenant_created',
    'obsolete',
    'sale_payments',
    'sale_returns',
    't',
    'v_active',
  ]);
  // Comments and string literals never explain an object; a rebuild requires __new_<table>.
  const sql = [
    '-- idx_sale_returns_tenant and sale_returns only appear in a comment',
    "/* v_active and obsolete in block comment */ SELECT 'added_col';",
    'DROP INDEX IF EXISTS `idx_sale_returns_tenant_created`;',
    'CREATE TABLE `__new_sale_payments` (`id` text);',
    'ALTER TABLE t DROP COLUMN gone;',
  ].join('\n');
  assert.deepEqual(unexplainedObjects(statements, sql).sort(), [
    'added_col',
    'idx_sale_returns_tenant',
    'obsolete',
    'sale_returns',
    'v_active',
  ]);
  // A rebuild statement is NOT explained by a non-rebuild reference to the table.
  assert.deepEqual(
    unexplainedObjects(
      ['CREATE TABLE `__new_t` (`id` text);', 'ALTER TABLE `__new_t` RENAME TO `t`;'],
      'ALTER TABLE `t` ADD `extra` text;'
    ),
    ['t']
  );
});

test('renameAmbiguities flags table, column, and view drops+adds but ignores pure adds or drops', () => {
  assert.deepEqual(renameAmbiguities(BASE_TABLES, BRANCH_TABLES), []);
  assert.deepEqual(renameAmbiguities({ a: table('a', ['id']) }, { b: table('b', ['id']) }), [
    'tables were both dropped and created',
  ]);
  assert.deepEqual(renameAmbiguities(BASE_TABLES, BASE_TABLES, { v1: {} }, { v2: {} }), [
    'views were both dropped and created',
  ]);
  assert.deepEqual(renameAmbiguities(BASE_TABLES, BASE_TABLES, {}, { v2: {} }), []);
});

test('isMainModule matches the script realpath and rejects unrelated files', () => {
  const scriptPath = resolve(import.meta.dirname, 'generate-migration.mjs');
  const scriptUrl = new URL('./generate-migration.mjs', import.meta.url).href;
  assert.equal(isMainModule(scriptPath, scriptUrl), true);
  assert.equal(isMainModule(undefined, scriptUrl), false);
  assert.equal(isMainModule(import.meta.filename, scriptUrl), false);
});
