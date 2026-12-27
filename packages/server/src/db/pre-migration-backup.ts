/**
 * Automatic pre-migration SQLite backup.
 *
 * Creates a consistent, same-key-encrypted (SQLCipher) snapshot via `VACUUM INTO`
 * inside `<dirname(dbPath)>/pre-migration/` immediately before Drizzle applies
 * pending migrations to an existing database. Keeps the latest N backups (default 3)
 * and fails closed — aborting startup before any DDL runs — if disk space is
 * insufficient or the snapshot fails.
 *
 * @module db/pre-migration-backup
 */

import { randomBytes } from 'node:crypto';
import {
  chmodSync,
  closeSync,
  existsSync,
  fsyncSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statfsSync,
  statSync,
} from 'node:fs';
import { lstat, readdir } from 'node:fs/promises';
import type { Stats } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import Database from 'better-sqlite3';
import { applySqlCipherKey } from './options.js';

export const PRE_MIGRATION_DIR_NAME = 'pre-migration';
export const DEFAULT_MAX_PRE_MIGRATION_BACKUPS = 3;
const MIN_FREE_SPACE_FLOOR_BYTES = 16 * 1024 * 1024;
const PRE_MIGRATION_FILE_PREFIX = 'puntovivo-pre-migration-';
const PRE_MIGRATION_FILE_SUFFIX = '.db';
const CORRUPTION_CODES = new Set(['SQLITE_CORRUPT', 'SQLITE_NOTADB', 'SQLITE_CORRUPT_VTAB']);

export interface PreMigrationBackupEntry {
  filename: string;
  path: string;
  sizeBytes: number;
  createdAt: string;
  appVersion: string | null;
  appliedMigrations: number | null;
}

export class PreMigrationBackupError extends Error {
  readonly code = 'PRE_MIGRATION_BACKUP_FAILED';

  constructor(message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = 'PreMigrationBackupError';
  }
}

export function isFileBackedDbPath(dbPath: string): boolean {
  const trimmed = dbPath.trim();
  return (
    trimmed.length > 0 &&
    trimmed !== ':memory:' &&
    !trimmed.startsWith('file::memory:') &&
    !trimmed.includes('mode=memory')
  );
}

export function resolvePreMigrationBackupDir(dbPath: string, customDir?: string): string {
  if (customDir) return resolve(customDir);
  return join(dirname(resolve(dbPath)), PRE_MIGRATION_DIR_NAME);
}

function sanitizeVersion(version: string | undefined): string {
  const cleaned = (version ?? 'unknown').replace(/[^a-zA-Z0-9._-]/g, '_').slice(0, 32);
  return cleaned.length > 0 ? cleaned : 'unknown';
}

function formatBackupTimestamp(date: Date): string {
  return date.toISOString().replace(/[:.]/g, '-');
}

function parsePreMigrationMetadata(filename: string): {
  appVersion: string | null;
  appliedMigrations: number | null;
} {
  const withSchema = /^puntovivo-pre-migration-m(\d+)-v(.+?)-\d{4}-\d{2}-\d{2}T/.exec(filename);
  if (withSchema) {
    const applied = Number.parseInt(withSchema[1]!, 10);
    const rawVersion = withSchema[2];
    return {
      appliedMigrations: Number.isSafeInteger(applied) ? applied : null,
      appVersion: rawVersion && rawVersion !== 'unknown' ? rawVersion : null,
    };
  }
  const legacy = /^puntovivo-pre-migration-v(.+?)-\d{4}-\d{2}-\d{2}T/.exec(filename);
  const rawVersion = legacy?.[1];
  return {
    appliedMigrations: null,
    appVersion: rawVersion && rawVersion !== 'unknown' ? rawVersion : null,
  };
}

function isCorruptionError(err: unknown): boolean {
  if (!(err instanceof Error)) return false;
  const code = (err as { code?: unknown }).code;
  if (typeof code === 'string' && CORRUPTION_CODES.has(code)) return true;
  return /database disk image is malformed|file is not a database/i.test(err.message);
}

function sweepOrphanedTempFiles(backupDir: string): void {
  if (!existsSync(backupDir)) return;
  let entries: string[];
  try {
    entries = readdirSync(backupDir);
  } catch {
    return;
  }
  for (const filename of entries) {
    if (!filename.startsWith(PRE_MIGRATION_FILE_PREFIX) || !filename.endsWith('.tmp')) {
      continue;
    }
    try {
      const fullPath = join(backupDir, filename);
      if (lstatSync(fullPath).isFile()) {
        rmSync(fullPath, { force: true });
      }
    } catch {
      // Best-effort sweep of interrupted temp files.
    }
  }
}

/**
 * List completed pre-migration backups inside a concrete backup directory, sorted newest-first.
 * Rejects symlinks (`lstatSync`) and ignores temporary `.tmp` files.
 */
type ListedBackup = PreMigrationBackupEntry & { mtimeMs: number };

const isBackupFilename = (filename: string) =>
  filename.startsWith(PRE_MIGRATION_FILE_PREFIX) && filename.endsWith(PRE_MIGRATION_FILE_SUFFIX);

function toListedBackup(filename: string, fullPath: string, stats: Stats): ListedBackup | null {
  if (!stats.isFile() || stats.isSymbolicLink() || stats.size === 0) return null;
  const meta = parsePreMigrationMetadata(filename);
  return {
    filename,
    path: fullPath,
    sizeBytes: stats.size,
    createdAt: stats.mtime.toISOString(),
    appVersion: meta.appVersion,
    appliedMigrations: meta.appliedMigrations,
    mtimeMs: stats.mtimeMs,
  };
}

function sortListedBackups(backups: ListedBackup[]): PreMigrationBackupEntry[] {
  backups.sort(
    (a, b) =>
      (b.appliedMigrations ?? -1) - (a.appliedMigrations ?? -1) ||
      b.mtimeMs - a.mtimeMs ||
      b.filename.localeCompare(a.filename)
  );
  return backups.map(({ mtimeMs: _mtimeMs, ...entry }) => entry);
}

export function listPreMigrationBackupsInDir(backupDir: string): PreMigrationBackupEntry[] {
  if (!existsSync(backupDir)) return [];
  let entries: string[];
  try {
    entries = readdirSync(backupDir);
  } catch {
    return [];
  }
  const backups: ListedBackup[] = [];
  for (const filename of entries.filter(isBackupFilename)) {
    const fullPath = join(backupDir, filename);
    try {
      const listed = toListedBackup(filename, fullPath, lstatSync(fullPath));
      if (listed) backups.push(listed);
    } catch {
      // Skip entries that vanished or cannot be stat'd.
    }
  }
  return sortListedBackups(backups);
}

/** Non-blocking listing for the Electron main process. */
export async function listPreMigrationBackupsAsync(
  dbPath: string | undefined
): Promise<PreMigrationBackupEntry[]> {
  if (!dbPath || !isFileBackedDbPath(dbPath)) return [];
  const backupDir = resolvePreMigrationBackupDir(dbPath);
  let entries: string[];
  try {
    entries = await readdir(backupDir);
  } catch {
    return [];
  }
  const listed = await Promise.all(
    entries.filter(isBackupFilename).map(async filename => {
      const fullPath = join(backupDir, filename);
      try {
        return toListedBackup(filename, fullPath, await lstat(fullPath));
      } catch {
        return null;
      }
    })
  );
  return sortListedBackups(listed.filter((entry): entry is ListedBackup => entry !== null));
}

/**
 * List completed pre-migration backups for a given database path (or custom backup dir).
 */
export function listPreMigrationBackups(
  dbPath: string | undefined,
  customDir?: string
): PreMigrationBackupEntry[] {
  if (customDir) return listPreMigrationBackupsInDir(resolve(customDir));
  if (!dbPath || !isFileBackedDbPath(dbPath)) return [];
  return listPreMigrationBackupsInDir(resolvePreMigrationBackupDir(dbPath));
}

export function findLatestPreMigrationBackup(
  dbPath: string | undefined,
  customDir?: string
): PreMigrationBackupEntry | null {
  return listPreMigrationBackups(dbPath, customDir)[0] ?? null;
}

/**
 * Whether a copy opens with `encryptionKey` (or in cleartext when omitted).
 * False never proves the copy is useless: the key may be wrong or retired, so
 * callers may hide or skip the file but must not delete it.
 */
export function canOpenPreMigrationBackup(
  backupPath: string,
  encryptionKey: string | undefined
): boolean {
  let probe: Database.Database | undefined;
  try {
    probe = new Database(backupPath, { readonly: true, fileMustExist: true });
    if (encryptionKey !== undefined) applySqlCipherKey(probe, encryptionKey);
    probe.prepare('SELECT COUNT(*) FROM sqlite_master').get();
    return true;
  } catch {
    return false;
  } finally {
    probe?.close();
  }
}

/**
 * Find the newest pre-migration backup compatible with `bundledMigrations`
 * that opens with `encryptionKey`.
 * Prefers entries whose recorded `appliedMigrations <= bundledMigrations`.
 */
export function findLatestCompatiblePreMigrationBackup(
  dbPath: string | undefined,
  bundledMigrations: number,
  customDir?: string,
  encryptionKey?: string
): PreMigrationBackupEntry | null {
  const backups = listPreMigrationBackups(dbPath, customDir);
  return (
    backups.find(
      entry =>
        (entry.appliedMigrations === null || entry.appliedMigrations <= bundledMigrations) &&
        canOpenPreMigrationBackup(entry.path, encryptionKey)
    ) ?? null
  );
}

interface JournalLike {
  entries: Array<{ idx: number; tag: string; when: number }>;
}

function readAppliedMigrationCount(sqlite: Database.Database): number {
  try {
    const row = sqlite.prepare('SELECT COUNT(*) AS n FROM __drizzle_migrations').get() as
      | { n?: number }
      | undefined;
    return typeof row?.n === 'number' && Number.isSafeInteger(row.n) ? row.n : 0;
  } catch {
    return 0;
  }
}

/**
 * Determine whether Drizzle has at least one pending migration to apply to an
 * already-initialized database. Matches Drizzle's own `created_at` comparison
 * so partial-adoption legacy DBs never loop backups on steady-state boots.
 */
export function hasPendingMigrations(sqlite: Database.Database, migrationsFolder: string): boolean {
  let row: { n?: number; maxWhen?: number | string | null } | undefined;
  try {
    row = sqlite
      .prepare('SELECT COUNT(*) AS n, MAX(created_at) AS maxWhen FROM __drizzle_migrations')
      .get() as { n?: number; maxWhen?: number | string | null } | undefined;
  } catch {
    return false;
  }
  const appliedCount = row?.n ?? 0;
  if (appliedCount === 0) return false;
  const parsedMax = row?.maxWhen !== null && row?.maxWhen !== undefined ? Number(row.maxWhen) : NaN;
  const maxCreatedAt = Number.isFinite(parsedMax) ? parsedMax : -Infinity;

  const journal = JSON.parse(
    readFileSync(resolve(migrationsFolder, 'meta', '_journal.json'), 'utf8')
  ) as JournalLike;
  return journal.entries.some(entry => entry.when > maxCreatedAt);
}

/**
 * Needs room for the new copy now and for the migration afterwards. Copies
 * retention removes in between count toward the second part only.
 */
function requiredPreMigrationFreeBytes(dbSizeBytes: number, reclaimableBytes: number): number {
  return Math.max(dbSizeBytes, dbSizeBytes * 2 - reclaimableBytes, MIN_FREE_SPACE_FLOOR_BYTES);
}

function assertSufficientDiskSpace(
  dbPath: string,
  backupDir: string,
  reclaimableBytes: number
): void {
  let dbSizeBytes: number;
  try {
    dbSizeBytes = statSync(dbPath).size;
    const walPath = `${dbPath}-wal`;
    if (existsSync(walPath)) {
      dbSizeBytes += statSync(walPath).size;
    }
  } catch (err) {
    throw new PreMigrationBackupError(
      `Cannot inspect database size before migration backup at ${dbPath}: ${
        err instanceof Error ? err.message : String(err)
      }`,
      { cause: err }
    );
  }
  const requiredBytes = requiredPreMigrationFreeBytes(dbSizeBytes, reclaimableBytes);
  try {
    const fsStats = statfsSync(backupDir);
    const availableBytes = fsStats.bavail * fsStats.bsize;
    if (availableBytes < requiredBytes) {
      throw new PreMigrationBackupError(
        `Insufficient disk space for automatic pre-migration backup in ${backupDir}: ` +
          `need ${Math.ceil(requiredBytes / (1024 * 1024))} MiB free, only ` +
          `${Math.floor(availableBytes / (1024 * 1024))} MiB available. ` +
          `Free disk space and restart Puntovivo; no migrations were applied.`
      );
    }
  } catch (err) {
    if (err instanceof PreMigrationBackupError) throw err;
    // Some virtual/container filesystems do not support statfs; proceed and let VACUUM INTO enforce space.
  }
}

export interface CreatePreMigrationBackupArgs {
  sqlite: Database.Database;
  dbPath: string;
  appVersion?: string | undefined;
  backupDir?: string | undefined;
  /** Key `sqlite` was opened with; copies it cannot open neither count nor get pruned. */
  encryptionKey?: string | undefined;
  maxRetained?: number | undefined;
  now?: Date | undefined;
}

/**
 * Create an automatic pre-migration backup using SQLite `VACUUM INTO` (preserving
 * SQLCipher encryption when the connection is keyed), flush it durably, atomically
 * promote it, and prune older snapshots beyond `maxRetained` (never pruning the new file
 * nor a copy that does not open with the current key).
 */
export function createPreMigrationBackup(args: CreatePreMigrationBackupArgs): string {
  const { sqlite, dbPath } = args;
  const backupDir = resolvePreMigrationBackupDir(dbPath, args.backupDir);
  const maxRetained = Math.max(1, args.maxRetained ?? DEFAULT_MAX_PRE_MIGRATION_BACKUPS);
  const now = args.now ?? new Date();

  try {
    mkdirSync(backupDir, { recursive: true, mode: 0o700 });
  } catch (err) {
    throw new PreMigrationBackupError(
      `Failed to create pre-migration backup directory at ${backupDir}; aborting migration: ${
        err instanceof Error ? err.message : String(err)
      }`,
      { cause: err }
    );
  }

  // Sweep orphaned `.tmp` files from interrupted runs before measuring free disk space.
  sweepOrphanedTempFiles(backupDir);
  const prunable = listPreMigrationBackupsInDir(backupDir)
    .filter(entry => canOpenPreMigrationBackup(entry.path, args.encryptionKey))
    .slice(maxRetained - 1);
  assertSufficientDiskSpace(
    dbPath,
    backupDir,
    prunable.reduce((total, entry) => total + entry.sizeBytes, 0)
  );

  const appliedCount = readAppliedMigrationCount(sqlite);
  const versionTag = sanitizeVersion(args.appVersion);
  const timestamp = formatBackupTimestamp(now);
  const nonce = randomBytes(4).toString('hex');
  const filename = `${PRE_MIGRATION_FILE_PREFIX}m${appliedCount}-v${versionTag}-${timestamp}-${nonce}${PRE_MIGRATION_FILE_SUFFIX}`;
  const finalPath = join(backupDir, filename);
  const tmpPath = `${finalPath}.tmp`;

  try {
    // Flush WAL frames before snapshotting so the pre-migration copy is self-contained.
    sqlite.pragma('wal_checkpoint(FULL)');
    sqlite.prepare('VACUUM INTO ?').run(tmpPath);

    const writtenStats = statSync(tmpPath);
    if (!writtenStats.isFile() || writtenStats.size === 0) {
      throw new Error('Pre-migration backup file was empty after VACUUM INTO');
    }

    const fd = openSync(tmpPath, 'r+');
    try {
      fsyncSync(fd);
    } finally {
      closeSync(fd);
    }

    renameSync(tmpPath, finalPath);
    if (process.platform !== 'win32') {
      try {
        chmodSync(finalPath, 0o600);
      } catch {
        // Best-effort POSIX permission hardening.
      }
    }
  } catch (err) {
    try {
      rmSync(tmpPath, { force: true });
    } catch {
      // Do not mask the primary error if Windows holds a transient lock on tmpPath.
    }
    if (err instanceof PreMigrationBackupError || isCorruptionError(err)) throw err;
    throw new PreMigrationBackupError(
      `Failed to create automatic pre-migration backup at ${finalPath}; aborting migration: ${
        err instanceof Error ? err.message : String(err)
      }`,
      { cause: err }
    );
  }

  // Chosen before the copy existed, so `finalPath` can never be among them.
  for (const stale of prunable) {
    try {
      rmSync(stale.path, { force: true });
    } catch {
      // Do not fail a completed backup because of a locked legacy file.
    }
  }

  return finalPath;
}
