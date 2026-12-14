/**
 * Automatic pre-migration backup & fail-closed migration tests.
 */
import Database from 'better-sqlite3';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { closeDatabase, initDatabase } from '../db/index.js';
import {
  DEFAULT_MAX_PRE_MIGRATION_BACKUPS,
  PreMigrationBackupError,
  canOpenPreMigrationBackup,
  createPreMigrationBackup,
  findLatestCompatiblePreMigrationBackup,
  findLatestPreMigrationBackup,
  listPreMigrationBackups,
  listPreMigrationBackupsAsync,
  resolvePreMigrationBackupDir,
} from '../db/pre-migration-backup.js';

const diskSpace = vi.hoisted(() => ({ availableBytes: null as number | null }));

vi.mock('node:fs', async importOriginal => {
  const actual = await importOriginal<typeof import('node:fs')>();
  return {
    ...actual,
    statfsSync: (path: string) =>
      diskSpace.availableBytes === null
        ? actual.statfsSync(path)
        : { bavail: diskSpace.availableBytes, bsize: 1 },
  };
});

afterEach(() => {
  diskSpace.availableBytes = null;
});

/** Writes a real pre-migration copy, encrypted when a key is given. */
function plantBackup(
  dbPath: string,
  options: { applied: number; second: number; encryptionKey?: string; payloadBytes?: number }
): string {
  const dir = resolvePreMigrationBackupDir(dbPath);
  mkdirSync(dir, { recursive: true });
  const stamp = `2026-05-01T00-00-${String(options.second).padStart(2, '0')}-000Z`;
  const path = join(
    dir,
    `puntovivo-pre-migration-m${options.applied}-v1.0.0-${stamp}-${String(options.second).padStart(8, '0')}.db`
  );
  const copy = new Database(path);
  if (options.encryptionKey) applySqlCipherV4Key(copy, options.encryptionKey);
  copy.exec('CREATE TABLE t (payload BLOB)');
  copy.prepare('INSERT INTO t VALUES (zeroblob(?))').run(options.payloadBytes ?? 1);
  copy.close();
  return path;
}

function applySqlCipherV4Key(db: Database.Database, keyHex: string): void {
  db.pragma("cipher = 'sqlcipher'");
  db.pragma('legacy = 4');
  db.pragma(`key = "x'${keyHex}'"`);
}

function createMigrationFolder(migrations: Array<{ tag: string; sql: string }>): string {
  const dir = mkdtempSync(join(tmpdir(), 'pv-premig-folder-'));
  mkdirSync(join(dir, 'meta'), { recursive: true });
  const entries = migrations.map((migration, idx) => {
    writeFileSync(join(dir, `${migration.tag}.sql`), migration.sql, 'utf8');
    return {
      idx,
      version: '6',
      when: 1700000000000 + idx * 1000,
      tag: migration.tag,
      breakpoints: true,
    };
  });
  writeFileSync(
    join(dir, 'meta', '_journal.json'),
    JSON.stringify({ version: '7', dialect: 'sqlite', entries }),
    'utf8'
  );
  return dir;
}

describe('pre-migration automatic backup', () => {
  it('creates an encrypted pre-migration backup before applying pending migrations and skips steady-state boots', async () => {
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-enc-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const encryptionKey = 'a'.repeat(64);
    const v1Folder = createMigrationFolder([
      {
        tag: '0000_v1',
        sql: 'CREATE TABLE sample_items (id TEXT PRIMARY KEY, name TEXT NOT NULL);',
      },
    ]);
    const v2Folder = createMigrationFolder([
      {
        tag: '0000_v1',
        sql: 'CREATE TABLE sample_items (id TEXT PRIMARY KEY, name TEXT NOT NULL);',
      },
      {
        tag: '0001_v2',
        sql: 'ALTER TABLE sample_items ADD COLUMN note TEXT;',
      },
    ]);

    try {
      // Fresh boot at v1: 0 prior applied migrations -> no pre-migration backup needed.
      await initDatabase({
        dbPath,
        encryptionKey,
        migrationsFolder: v1Folder,
        runMigrations: true,
        seedData: false,
        verbose: false,
        appVersion: '1.0.0',
      });
      closeDatabase();
      expect(listPreMigrationBackups(dbPath)).toHaveLength(0);

      // Seed one row into v1 before upgrading.
      const rawV1 = new Database(dbPath);
      applySqlCipherV4Key(rawV1, encryptionKey);
      rawV1.prepare('INSERT INTO sample_items (id, name) VALUES (?, ?)').run('row-1', 'Before v2');
      rawV1.close();

      // Steady-state reboot at v1: 0 pending migrations -> still 0 backups.
      await initDatabase({
        dbPath,
        encryptionKey,
        migrationsFolder: v1Folder,
        runMigrations: true,
        seedData: false,
        verbose: false,
        appVersion: '1.0.0',
      });
      closeDatabase();
      expect(listPreMigrationBackups(dbPath)).toHaveLength(0);

      // Upgrade boot to v2: MUST create exactly 1 encrypted backup holding v1 schema/data.
      await initDatabase({
        dbPath,
        encryptionKey,
        migrationsFolder: v2Folder,
        runMigrations: true,
        seedData: false,
        verbose: false,
        appVersion: '1.1.0',
      });
      closeDatabase();

      const backups = listPreMigrationBackups(dbPath);
      expect(backups).toHaveLength(1);
      expect(backups[0]!.filename).toMatch(/^puntovivo-pre-migration-m1-v1\.1\.0-.*\.db$/);
      expect(backups[0]!.appVersion).toBe('1.1.0');
      expect(backups[0]!.appliedMigrations).toBe(1);
      expect(existsSync(backups[0]!.path)).toBe(true);

      // Verify the backup file is encrypted (not cleartext SQLite header) AND opens with the same key.
      const header = readFileSync(backups[0]!.path).subarray(0, 16).toString('utf8');
      expect(header).not.toBe('SQLite format 3\0');

      const backupDb = new Database(backups[0]!.path, { readonly: true });
      try {
        applySqlCipherV4Key(backupDb, encryptionKey);
        const cols = backupDb.pragma('table_info(sample_items)') as Array<{ name: string }>;
        expect(cols.map(c => c.name)).toEqual(['id', 'name']);
        const row = backupDb
          .prepare('SELECT id, name FROM sample_items WHERE id = ?')
          .get('row-1') as { id: string; name: string };
        expect(row).toEqual({ id: 'row-1', name: 'Before v2' });
      } finally {
        backupDb.close();
      }

      // Live DB now has the v2 column.
      const liveDb = new Database(dbPath, { readonly: true });
      try {
        applySqlCipherV4Key(liveDb, encryptionKey);
        const cols = liveDb.pragma('table_info(sample_items)') as Array<{ name: string }>;
        expect(cols.map(c => c.name)).toEqual(['id', 'name', 'note']);
      } finally {
        liveDb.close();
      }
    } finally {
      closeDatabase();
      rmSync(workDir, { recursive: true, force: true });
      rmSync(v1Folder, { recursive: true, force: true });
      rmSync(v2Folder, { recursive: true, force: true });
    }
  });

  it('retains only the 3 newest pre-migration backups', async () => {
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-retain-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const raw = new Database(dbPath);
    try {
      raw.exec('CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1);');
      const created: string[] = [];
      for (let i = 0; i < DEFAULT_MAX_PRE_MIGRATION_BACKUPS + 2; i += 1) {
        const backupPath = createPreMigrationBackup({
          sqlite: raw,
          dbPath,
          appVersion: `1.${i}.0`,
          now: new Date(Date.UTC(2026, 5, 1, 12, 0, i)),
        });
        created.push(backupPath);
      }

      const listed = listPreMigrationBackups(dbPath);
      expect(listed).toHaveLength(DEFAULT_MAX_PRE_MIGRATION_BACKUPS);
      // The main process lists without blocking and must see the same order.
      expect(await listPreMigrationBackupsAsync(dbPath)).toEqual(listed);
      // Oldest 2 must have been pruned, newest 3 kept.
      expect(existsSync(created[0]!)).toBe(false);
      expect(existsSync(created[1]!)).toBe(false);
      expect(findLatestPreMigrationBackup(dbPath)?.path).toBe(created[created.length - 1]);
      if (process.platform !== 'win32') {
        expect(statSync(listed[0]!.path).mode & 0o777).toBe(0o600);
      }
    } finally {
      raw.close();
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it('aborts migration without altering the schema when pre-migration backup cannot be created', async () => {
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-abort-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const blockedBackupDir = join(workDir, 'blocked-backup-dir');
    // Put a regular file where the backup directory must be created so mkdir fails deterministically on every OS.
    writeFileSync(blockedBackupDir, 'not-a-directory', 'utf8');

    const v1Folder = createMigrationFolder([
      {
        tag: '0000_v1',
        sql: 'CREATE TABLE guarded (id TEXT PRIMARY KEY);',
      },
    ]);
    const v2Folder = createMigrationFolder([
      {
        tag: '0000_v1',
        sql: 'CREATE TABLE guarded (id TEXT PRIMARY KEY);',
      },
      {
        tag: '0001_v2',
        sql: 'ALTER TABLE guarded ADD COLUMN should_not_exist TEXT;',
      },
    ]);

    try {
      await initDatabase({
        dbPath,
        migrationsFolder: v1Folder,
        runMigrations: true,
        seedData: false,
        verbose: false,
      });
      closeDatabase();

      await expect(
        initDatabase({
          dbPath,
          migrationsFolder: v2Folder,
          preMigrationBackupDir: blockedBackupDir,
          runMigrations: true,
          seedData: false,
          verbose: false,
        })
      ).rejects.toBeInstanceOf(PreMigrationBackupError);

      closeDatabase();

      // Verify v2 DDL was NOT applied.
      const checkDb = new Database(dbPath, { readonly: true });
      try {
        const cols = checkDb.pragma('table_info(guarded)') as Array<{ name: string }>;
        expect(cols.map(c => c.name)).toEqual(['id']);
      } finally {
        checkDb.close();
      }

      // Ensure default backup dir helper stays next to dbPath.
      expect(resolvePreMigrationBackupDir(dbPath)).toBe(join(workDir, 'pre-migration'));
    } finally {
      closeDatabase();
      rmSync(workDir, { recursive: true, force: true });
      rmSync(v1Folder, { recursive: true, force: true });
      rmSync(v2Folder, { recursive: true, force: true });
    }
  });

  it('never prunes the newly created backup even if clock jumps backwards and ignores symlinks', async () => {
    const { symlinkSync, utimesSync } = await import('node:fs');
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-clock-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const raw = new Database(dbPath);
    try {
      raw.exec('CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1);');
      const dir = resolvePreMigrationBackupDir(dbPath);
      mkdirSync(dir, { recursive: true });
      // Plant 3 future-dated older backups and a symlink decoy + orphaned .tmp file.
      const futureTime = new Date(Date.UTC(2030, 0, 1));
      for (let i = 0; i < 3; i += 1) {
        utimesSync(plantBackup(dbPath, { applied: 1, second: i }), futureTime, futureTime);
      }
      const decoyTarget = join(workDir, 'outside-secret.txt');
      writeFileSync(decoyTarget, 'secret', 'utf8');
      symlinkSync(
        decoyTarget,
        join(dir, 'puntovivo-pre-migration-m9-v9.9.9-2030-01-02T00-00-00-000Z-deadbeef.db')
      );
      const orphanTmp = join(
        dir,
        'puntovivo-pre-migration-m1-v1.0.0-2026-01-01T00-00-00-000Z-11111111.db.tmp'
      );
      writeFileSync(orphanTmp, 'partial', 'utf8');

      // New backup with clock jumped backwards to 2020 must survive pruning!
      const freshPath = createPreMigrationBackup({
        sqlite: raw,
        dbPath,
        appVersion: '1.9.0',
        now: new Date(Date.UTC(2020, 0, 1)),
      });
      expect(existsSync(freshPath)).toBe(true);
      expect(existsSync(orphanTmp)).toBe(false);
      const listed = listPreMigrationBackups(dbPath);
      expect(listed).toHaveLength(DEFAULT_MAX_PRE_MIGRATION_BACKUPS);
      expect(listed.some(entry => entry.path === freshPath)).toBe(true);
      expect(listed.some(entry => entry.filename.includes('deadbeef'))).toBe(false);
    } finally {
      raw.close();
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it('keeps copies it can open when an interrupted key rotation left copies under the old key', async () => {
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-rotated-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const encryptionKey = 'b'.repeat(64);
    const retiredKey = 'a'.repeat(64);
    const v1 = { tag: '0000_v1', sql: 'CREATE TABLE sample_items (id TEXT PRIMARY KEY);' };
    const v1Folder = createMigrationFolder([v1]);
    const v2Folder = createMigrationFolder([
      v1,
      { tag: '0001_v2', sql: 'ALTER TABLE sample_items ADD COLUMN note TEXT;' },
    ]);
    const boot = async (migrationsFolder: string) => {
      await initDatabase({ dbPath, encryptionKey, migrationsFolder, seedData: false });
      closeDatabase();
    };

    try {
      await boot(v1Folder);
      // Old-key copies sort first, so counting them would evict the good ones.
      const retired = [1, 2, 3].map(second =>
        plantBackup(dbPath, { applied: 5, second, encryptionKey: retiredKey })
      );
      const readable = [4, 5, 6].map(second =>
        plantBackup(dbPath, { applied: 1, second, encryptionKey })
      );

      await boot(v2Folder);

      const remaining = listPreMigrationBackups(dbPath);
      const usable = remaining.filter(entry =>
        canOpenPreMigrationBackup(entry.path, encryptionKey)
      );
      expect(usable).toHaveLength(DEFAULT_MAX_PRE_MIGRATION_BACKUPS);
      expect(readable.filter(path => existsSync(path))).toHaveLength(2);
      // A copy that does not open is never deleted: the key could be the wrong one.
      expect(retired.every(path => existsSync(path))).toBe(true);
    } finally {
      closeDatabase();
      rmSync(workDir, { recursive: true, force: true });
      rmSync(v1Folder, { recursive: true, force: true });
      rmSync(v2Folder, { recursive: true, force: true });
    }
  });

  it('recommends the newest compatible copy that opens with the current key', () => {
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-recommend-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const encryptionKey = 'b'.repeat(64);
    try {
      const retired = plantBackup(dbPath, {
        applied: 2,
        second: 2,
        encryptionKey: 'a'.repeat(64),
      });
      const cleartext = plantBackup(dbPath, { applied: 2, second: 3 });
      const readable = plantBackup(dbPath, { applied: 1, second: 1, encryptionKey });

      expect(canOpenPreMigrationBackup(retired, encryptionKey)).toBe(false);
      expect(canOpenPreMigrationBackup(cleartext, encryptionKey)).toBe(false);
      expect(
        findLatestCompatiblePreMigrationBackup(dbPath, 2, undefined, encryptionKey)?.path
      ).toBe(readable);
    } finally {
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it('counts the copy it is about to prune as room for the migration, not as room for the copy', () => {
    const MIB = 1024 * 1024;
    const workDir = mkdtempSync(join(tmpdir(), 'pv-premig-space-'));
    const dbPath = join(workDir, 'puntovivo.db');
    const raw = new Database(dbPath);
    const snapshot = () => createPreMigrationBackup({ sqlite: raw, dbPath, maxRetained: 1 });
    try {
      raw.exec('CREATE TABLE t (payload BLOB)');
      raw.prepare('INSERT INTO t VALUES (zeroblob(?))').run(20 * MIB);

      // Nothing to prune: the copy and the migration both need free space.
      diskSpace.availableBytes = 30 * MIB;
      expect(snapshot).toThrow(/Insufficient disk space/);

      const previous = plantBackup(dbPath, { applied: 1, second: 1, payloadBytes: 20 * MIB });
      const fresh = snapshot();
      expect(existsSync(fresh)).toBe(true);
      expect(existsSync(previous)).toBe(false);

      // Old copies are still on disk while the new one is written, however many there are.
      plantBackup(dbPath, { applied: 1, second: 2, payloadBytes: 20 * MIB });
      diskSpace.availableBytes = 18 * MIB;
      expect(snapshot).toThrow(/Insufficient disk space/);
      expect(existsSync(fresh)).toBe(true);
    } finally {
      raw.close();
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
