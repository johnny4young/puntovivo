/**
 * Database connection lifecycle.
 *
 * Opens the better-sqlite3 + Drizzle handle, applies the SQLCipher /
 * WAL /  PRAGMA cluster, runs versioned migrations (with the
 * adoption shim +  integrity gates), seeds catalogs +
 * default data, and owns the process-wide Drizzle / SQLite singletons.
 *
 * @module db/connection
 */

import { existsSync, mkdirSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import Database from 'better-sqlite3';
import { drizzle } from 'drizzle-orm/better-sqlite3';
import { migrate as drizzleMigrate } from 'drizzle-orm/better-sqlite3/migrator';
import { createModuleLogger } from '../logging/logger.js';
import { seedCatalogs } from './catalog-seed.js';
import { alignLegacyNumberingEnvironment } from './numbering-environment.js';
import { type DrizzleJournal, ensureMigrationBaseline } from './migration-baseline.js';
import {
  alignMigrationTrackingTimestamps,
  recoverMaterializedCheckoutTimingMigration,
} from './migration-tracking.js';
import {
  applySqlCipherKey,
  assertEncryptionKeyShape,
  type DatabaseOptions,
  getDefaultMigrationsFolder,
  normalizeSqliteBusyTimeoutMs,
} from './options.js';
import { assertSchemaNotNewerThanApp } from './schema-downgrade-guard.js';
import {
  createPreMigrationBackup,
  hasPendingMigrations,
  isFileBackedDbPath,
} from './pre-migration-backup.js';
import * as schema from './schema.js';
import { seedDefaultData } from './seed.js';
import type { DatabaseInstance } from './types.js';

const dbLog = createModuleLogger('db');

type DatabaseLifecycleState = 'idle' | 'initializing' | 'ready';

interface DatabaseCandidate {
  db: DatabaseInstance;
  sqlite: Database.Database;
  dbPath: string;
}

let activeDb: DatabaseInstance | null = null;
let activeSqlite: Database.Database | null = null;
let lifecycleState: DatabaseLifecycleState = 'idle';
let closeRequestedDuringInitialization = false;

/**
 * Initialize the database connection
 */
export async function initDatabase(options: DatabaseOptions): Promise<DatabaseInstance>;
export async function initDatabase(dbPath: string): Promise<DatabaseInstance>;
export async function initDatabase(
  optionsOrPath: DatabaseOptions | string
): Promise<DatabaseInstance> {
  if (lifecycleState === 'initializing') {
    throw new Error('Database initialization already in progress. Await the first initDatabase().');
  }
  if (lifecycleState === 'ready' || activeDb || activeSqlite) {
    throw new Error(
      'Database already initialized. Call closeDatabase() before initializing again.'
    );
  }

  lifecycleState = 'initializing';
  closeRequestedDuringInitialization = false;
  const candidateRef: { sqlite: Database.Database | null } = { sqlite: null };

  try {
    const candidate = await initializeDatabaseCandidate(optionsOrPath, opened => {
      candidateRef.sqlite = opened;
    });

    // closeDatabase() is synchronous for established connections. During the
    // asynchronous initialization span it records cancellation instead, so a
    // shutdown cannot publish or use a handle after requesting close.
    if (closeRequestedDuringInitialization) {
      throw new Error('Database initialization cancelled by closeDatabase() before publication.');
    }

    dbLog.info({ dbPath: candidate.dbPath }, 'database initialized');

    // Publish both handles together only after every PRAGMA, migration,
    // integrity check, catalog seed, and async default seed has succeeded.
    activeSqlite = candidate.sqlite;
    activeDb = candidate.db;
    lifecycleState = 'ready';
    return candidate.db;
  } catch (initializationError) {
    let cleanupError: unknown;
    try {
      if (candidateRef.sqlite?.open) candidateRef.sqlite.close();
    } catch (error) {
      cleanupError = error;
    }
    if (cleanupError !== undefined) {
      dbLog.error(
        { err: cleanupError },
        'failed to close candidate SQLite connection after initialization failure'
      );
      throw new AggregateError(
        [initializationError, cleanupError],
        'Database initialization failed and candidate SQLite cleanup also failed',
        { cause: initializationError }
      );
    }
    throw initializationError;
  } finally {
    if (lifecycleState === 'initializing') lifecycleState = 'idle';
    closeRequestedDuringInitialization = false;
  }
}

async function initializeDatabaseCandidate(
  optionsOrPath: DatabaseOptions | string,
  onOpened: (sqlite: Database.Database) => void
): Promise<DatabaseCandidate> {
  const options = typeof optionsOrPath === 'string' ? { dbPath: optionsOrPath } : optionsOrPath;
  const {
    dbPath,
    runMigrations = true,
    seedData = true,
    verbose = false,
    migrationsFolder,
    encryptionKey,
    sqliteBusyTimeoutMs,
    nativeBindingPath,
    appVersion,
    preMigrationBackupDir,
    beforeMigrations,
    afterMigrations,
  } = options;
  const effectiveMigrationsFolder = migrationsFolder ?? getDefaultMigrationsFolder();
  const busyTimeoutMs = normalizeSqliteBusyTimeoutMs(sqliteBusyTimeoutMs);

  // Reject malformed boot inputs before creating a database file or
  // acquiring a native handle. The journal check is repeated at the migration
  // boundary to fail closed if the deployment changes mid-boot.
  if (encryptionKey !== undefined && dbPath !== ':memory:') {
    assertEncryptionKeyShape(encryptionKey);
  }
  if (runMigrations && !existsSync(resolve(effectiveMigrationsFolder, 'meta', '_journal.json'))) {
    throw new Error(
      `migrations folder missing at ${effectiveMigrationsFolder}; ship the Drizzle migrations alongside the server bundle (dev resolves the module-local path; packaged builds pass migrationsFolder explicitly)`
    );
  }

  // Ensure directory exists (skip for in-memory databases)
  if (dbPath !== ':memory:') {
    const dbDir = dirname(dbPath);
    if (!existsSync(dbDir)) {
      mkdirSync(dbDir, { recursive: true });
    }
  }

  // Create SQLite connection. `better-sqlite3`'s verbose hook emits one
  // entry per SQL statement — route it through the db module logger at
  // trace level so it shows up only when the operator explicitly opts in
  // via PUNTOVIVO_LOG_LEVEL=trace AND the server is booted with
  // verbose=true. In production (verbose=false) no hook is wired and
  // sqlite stays quiet.
  const sqlite = new Database(dbPath, {
    verbose: verbose ? (statement: unknown) => dbLog.trace({ statement }, 'sqlite') : undefined,
    // The v13 fork defaults to its platform-specific Node-API prebuild, which
    // is shared by Node and Electron. Keep the explicit path seam only for
    // controlled diagnostics or custom packagers.
    nativeBinding: nativeBindingPath,
  });
  onOpened(sqlite);

  // Apply the SQLCipher key BEFORE any other PRAGMA so the
  // very first read (including `journal_mode`, which the next line
  // touches) speaks to a successfully-keyed page cipher. The fork
  // (`better-sqlite3-multiple-ciphers`) defaults to a non-SQLCipher
  // cipher, so we explicitly select SQLCipher v4 compatibility before
  // applying the key. Skipped for `:memory:` because the fork rejects
  // keys on transient DBs (SqliteError: Setting key not supported for
  // in-memory or temporary databases) and a RAM-backed surface has no
  // cleartext to protect anyway. The standalone `dev:server` may boot
  // unkeyed for local development; its production entry policy rejects a
  // missing `PUNTOVIVO_DB_KEY` before this lower-level connection is opened.
  if (encryptionKey !== undefined && dbPath !== ':memory:') {
    applySqlCipherKey(sqlite, encryptionKey);
  }

  // Enable WAL mode for better concurrent access (skip for in-memory)
  if (dbPath !== ':memory:') {
    sqlite.pragma('journal_mode = WAL');
  }
  sqlite.pragma('foreign_keys = ON');

  // pinned PRAGMA cluster for concurrent-read performance and
  // WAL-file health. Five readers/writers compete for the writer slot on
  // a busy POS (HTTP, SSE, sync worker, hardware worker, fiscal worker,
  // payment worker); without busy_timeout a lock collision aborts a
  // request immediately. The cache_size / mmap / temp_store trio reduces
  // syscall and disk pressure on the hot read paths (audit_logs listing,
  // fiscal_outbox + payment_outbox polling). wal_autocheckpoint keeps the
  // WAL file from growing unbounded between cold reboots. Settings sized
  // against the 4 GB-device floor documented in PERF-BUDGETS.md.
  //
  // busy_timeout, foreign_keys, temp_store, and cache_size apply to
  // every connection (including `:memory:`); mmap_size and
  // wal_autocheckpoint are no-ops on in-memory databases because there
  // is no underlying file to map or checkpoint, so we skip them when
  // dbPath is `:memory:` to keep the pragma list honest.
  sqlite.pragma(`busy_timeout = ${busyTimeoutMs}`);
  sqlite.pragma('cache_size = -64000');
  sqlite.pragma('temp_store = MEMORY');
  // Bounds every ANALYZE, including those PRAGMA optimize starts.
  sqlite.pragma('analysis_limit = 400');
  if (dbPath !== ':memory:') {
    // Mapped read pages coexist with the write cache during large privacy
    // rewrites. Keep the 32 MiB read mapping below the page-cache allowance
    // so it cannot double the cache working set on top of the worker heap.
    sqlite.pragma('mmap_size = 33554432');
    sqlite.pragma('wal_autocheckpoint = 1000');
    // NORMAL is WAL-safe and cuts fsync overhead on modest register disks;
    // cap WAL growth after large transactions at 64 MiB.
    sqlite.pragma('synchronous = NORMAL');
    sqlite.pragma('journal_size_limit = 67108864');
  }

  // Create Drizzle instance
  const db = drizzle(sqlite, { schema });

  // Step 3 — versioned migrations are the single schema path.
  // The legacy `runSchemaSync()` raw-DDL mirror has been retired; the
  // only CREATE TABLE / ALTER TABLE / CREATE INDEX statements the
  // server runs at boot are the ones Drizzle generates from
  // `schema.ts` into `db/migrations/*.sql`.
  if (runMigrations) {
    // Adoption shim for DBs that predate versioned migrations: when the
    // DB already has user tables but no `__drizzle_migrations` row, seed
    // the squashed baseline migration so `drizzleMigrate` skips the
    // baseline DDL that would collide with pre-existing objects. Newer
    // migrations still run unless the adopted DB lacks their target
    // table entirely (partial legacy/test DBs have nothing to migrate).
    ensureMigrationBaseline(sqlite, effectiveMigrationsFolder);

    // Apply every migration whose `folderMillis` is greater than the
    // latest row in `__drizzle_migrations`. On a fresh DB this runs
    // the full journal; on an adopted DB the shim above pins the
    // baseline and only absent-target no-op migrations, so applicable
    // post-baseline migrations still execute normally.
    //
    // Hard-fail when the migrations folder is absent: every real boot
    // path ships it (dev resolves the default via `getDefaultMigrationsFolder()`,
    // packaged Electron receives an explicit override from
    // `process.resourcesPath` via Forge `extraResource`, and tests
    // either supply a folder override or opt out via
    // `runMigrations: false`). A missing folder means the deployment
    // is malformed — failing loudly surfaces it instead of silently
    // booting against an empty schema.
    if (!existsSync(resolve(effectiveMigrationsFolder, 'meta', '_journal.json'))) {
      throw new Error(
        `migrations folder missing at ${effectiveMigrationsFolder}; ship the Drizzle migrations alongside the server bundle (dev resolves the module-local path; packaged builds pass migrationsFolder explicitly)`
      );
    }

    // A-06 — refuse to run an OLDER binary against a DB a NEWER binary
    // already migrated (auto-update rollback path;  remaining). The
    // failure otherwise surfaces later as a random `no such column`
    // mid-operation; here it becomes an operator-facing boot error with the
    // remediation in the message. Runs after the journal-exists check so the
    // guard can trust the file, BEFORE the timestamp alignment below so a
    // refused downgrade never mutates `__drizzle_migrations` (the guard is
    // count-based, so unaligned timestamps cannot affect its verdict), and
    // before drizzleMigrate touches anything.
    assertSchemaNotNewerThanApp(sqlite, effectiveMigrationsFolder, {
      dbPath,
      preMigrationBackupDir,
      encryptionKey,
    });

    // Recover one known development-era tracking gap conservatively: some
    // v1.7.0 databases already carry the complete 0011 checkout-timing schema
    // while their immutable migration hashes still stop at 0010. The helper
    // refuses partial shapes and only advances an exact journal prefix, then
    // completes missing derived pace values without rewriting existing data.
    const recoveredMaterializedMigrations = recoverMaterializedCheckoutTimingMigration(
      sqlite,
      effectiveMigrationsFolder
    );
    if (recoveredMaterializedMigrations > 0) {
      dbLog.info(
        { dbPath, recoveredMaterializedMigrations },
        'recovered materialized migration tracking'
      );
    }

    // Drizzle decides what is pending by comparing only the greatest
    // `created_at` in its tracking table with every journal timestamp. If a
    // merged journal ever corrects out-of-order timestamps, already-applied
    // DBs must be aligned by immutable SQL hash before that comparison or
    // pending migrations can be skipped (and current DBs can be replayed).
    // This is a metadata-only repair; migration SQL and application rows are
    // untouched. It runs AFTER the A-06 guard so a downgrade refusal is
    // strictly non-mutating.
    const alignedMigrationRows = alignMigrationTrackingTimestamps(
      sqlite,
      effectiveMigrationsFolder
    );
    if (alignedMigrationRows > 0) {
      dbLog.info(
        { dbPath, alignedMigrationRows },
        'aligned migration tracking timestamps with bundled journal'
      );
    }
    // snapshot the applied-migration count so the
    // post-migrate integrity check below runs ONLY on a boot that
    // actually lands a migration. A steady-state boot must not pay a
    // full-DB `foreign_key_check`, and must never refuse to start over a
    // pre-existing orphan it did not create. The tracking table does not
    // exist until the first migrate, so a missing table reads as zero.
    // Capture the boot-local connection so the closure keeps the narrowing
    // established before the handle is published process-wide.
    const migrationsConn = sqlite;
    const countAppliedMigrations = (): number => {
      try {
        const row = migrationsConn
          .prepare('SELECT COUNT(*) AS n FROM __drizzle_migrations')
          .get() as { n?: number } | undefined;
        return row?.n ?? 0;
      } catch {
        return 0;
      }
    };
    const appliedMigrationsBefore = countAppliedMigrations();
    beforeMigrations?.(db);

    // Automatic encrypted pre-migration backup: when an existing on-disk
    // database has pending migrations, snapshot it with the exact same cipher
    // key BEFORE Drizzle runs any DDL. Any backup failure aborts boot cleanly
    // without touching the schema.
    if (
      appliedMigrationsBefore > 0 &&
      isFileBackedDbPath(dbPath) &&
      hasPendingMigrations(sqlite, effectiveMigrationsFolder)
    ) {
      const backupPath = createPreMigrationBackup({
        sqlite,
        dbPath,
        appVersion,
        backupDir: preMigrationBackupDir,
        encryptionKey,
      });
      dbLog.info({ dbPath, backupPath }, 'created automatic pre-migration database backup');
    }

    // table-rebuild migrations (e.g. adding a CHECK to a core
    // table) must run with foreign-key enforcement OFF at the connection
    // level. drizzle-orm wraps every pending migration in a single
    // BEGIN/COMMIT, and `PRAGMA foreign_keys` is a no-op inside a
    // transaction (verified empirically), so a rebuild's `DROP TABLE`
    // would otherwise fire ON DELETE CASCADE on child rows (sale_items,
    // sale_payments, ...) and silently destroy data on any install that
    // already has rows. We disable enforcement only for the migrate span
    // and restore it in `finally`, then assert integrity with
    // `foreign_key_check` below. Setting it here (before drizzle's BEGIN)
    // is what makes the OFF take effect — it must NOT live inside a
    // migration file.
    sqlite.pragma('foreign_keys = OFF');
    try {
      drizzleMigrate(db, { migrationsFolder: effectiveMigrationsFolder });
    } catch (err) {
      // A migration failure on boot is an operator-facing event (the POS
      // refuses to start): name WHICH migration failed and how far the
      // journal got, instead of surfacing drizzle's bare SQL error. The
      // applied-count is read best-effort — if even that fails, the
      // original error still propagates with context.
      let progress = 'unknown';
      let failedTag = 'unknown';
      try {
        const journal = JSON.parse(
          readFileSync(resolve(effectiveMigrationsFolder, 'meta', '_journal.json'), 'utf8')
        ) as DrizzleJournal;
        const ordered = [...journal.entries].sort((a, b) => a.idx - b.idx);
        // Adoption can seed sparse no-op markers for absent target tables.
        // Drizzle advances from the newest created_at marker, so row count is
        // not the logical migration position and can mislabel the failure.
        const latestAppliedRow = sqlite
          .prepare('SELECT MAX(created_at) AS createdAt FROM __drizzle_migrations')
          .get() as { createdAt?: number | null } | undefined;
        const latestAppliedAt = Number(latestAppliedRow?.createdAt ?? 0);
        const applied = ordered.filter(entry => entry.when <= latestAppliedAt).length;
        progress = `${applied}/${ordered.length}`;
        failedTag = ordered.find(entry => entry.when > latestAppliedAt)?.tag ?? 'unknown';
      } catch {
        // best-effort context only
      }
      dbLog.error(
        {
          err,
          dbPath,
          migrationsFolder: effectiveMigrationsFolder,
          appliedMigrations: progress,
          failedMigration: failedTag,
        },
        'database migration failed during boot'
      );
      throw new Error(
        `Database migration failed at ${failedTag} (applied ${progress}): ${
          err instanceof Error ? err.message : String(err)
        }. The failing migration was rolled back, so the schema is unchanged by this step; fix the cause (disk space, corrupted file, manual schema edits) and restart.`,
        { cause: err }
      );
    } finally {
      // Restore enforcement for normal operation regardless of whether
      // migrate succeeded — every runtime query after boot relies on it.
      sqlite.pragma('foreign_keys = ON');
    }
    afterMigrations?.(db);

    // with enforcement re-enabled, surface any orphaned row a
    // migration may have introduced (e.g. a botched table rebuild that
    // dropped a parent without re-pointing children) instead of limping
    // on with silent corruption. Gated on "a migration actually ran this
    // boot" so a steady-state boot pays nothing and an adopted DB with a
    // pre-existing orphan is never refused over a migration it skipped.
    // On a fresh boot the data tables are still empty here (seeds run
    // below), so the check is trivially clean.
    if (countAppliedMigrations() > appliedMigrationsBefore) {
      const fkViolations = sqlite.pragma('foreign_key_check') as unknown[];
      if (Array.isArray(fkViolations) && fkViolations.length > 0) {
        dbLog.error(
          { dbPath, violationCount: fkViolations.length, violations: fkViolations.slice(0, 10) },
          'foreign-key integrity check failed after migrations'
        );
        throw new Error(
          `Database failed its foreign-key integrity check after migrations (${fkViolations.length} orphaned reference(s)). ` +
            'The app did not start to avoid operating on a corrupt schema; restore from a backup or fix the offending rows.'
        );
      }
    }

    // Step 3 — post-migration catalog seeds. Idempotent via
    // `INSERT OR IGNORE`; table-existence-gated, so adopted DBs
    // missing a catalog table log a warning instead of crashing.
    seedCatalogs(db);
    alignLegacyNumberingEnvironment(db);
  }

  // Seed default data if needed
  if (seedData) {
    await seedDefaultData(db);
  }

  return { db, sqlite, dbPath };
}

/**
 * Get the current database instance
 */
export function getDatabase(): DatabaseInstance {
  if (lifecycleState !== 'ready' || !activeDb) {
    throw new Error('Database not initialized. Call initDatabase() first.');
  }
  return activeDb;
}

/**
 * Close the database connection
 */
export function closeDatabase(): void {
  if (lifecycleState === 'initializing') {
    closeRequestedDuringInitialization = true;
    return;
  }

  const connection = activeSqlite;
  if (!connection) {
    activeDb = null;
    lifecycleState = 'idle';
    return;
  }

  try {
    if (connection.open) {
      if (connection.name && connection.name !== ':memory:') {
        try {
          connection.pragma('wal_checkpoint(TRUNCATE)');
        } catch {
          // Best-effort WAL shrink on shutdown; never block close.
        }
      }
      connection.close();
    }
  } finally {
    // better-sqlite3 close is synchronous. Retain ownership only when it
    // throws while the handle is still open, which lets a caller retry
    // cleanup instead of losing the sole reference to a native resource.
    if (!connection.open) {
      activeDb = null;
      activeSqlite = null;
      lifecycleState = 'idle';
    }
  }
}
