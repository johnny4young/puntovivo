/**
 * Database options + boot-time option validation (leaf).
 *
 * The `DatabaseOptions` contract that `initDatabase()` accepts, plus the
 * three pure validators/resolvers it runs before opening the connection.
 * Kept free of any connection state so `connection.ts` can import these
 * without a cycle.
 *
 * @module db/options
 */

import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import type Database from 'better-sqlite3';
import type { DatabaseInstance } from './types.js';

export const DEFAULT_SQLITE_BUSY_TIMEOUT_MS = 5000;

// versioned Drizzle migrations live next to this module. Resolved
// lazily so `import.meta.url` is only touched in ESM contexts (standalone
// server, tests). The Electron main process always passes an explicit
// `migrationsFolder`, because Vite bundles this file into CJS where
// `import.meta.url` evaluates to `undefined` and would crash at module load.
export function getDefaultMigrationsFolder(): string {
  return resolve(dirname(fileURLToPath(import.meta.url)), 'migrations');
}

export interface DatabaseOptions {
  // explicit `| undefined` on every optional field so
  // callers can forward `ServerOptions.X` (which carry
  // explicit-undefined under `exactOptionalPropertyTypes`) cleanly.
  /** Path to the SQLite database file */
  dbPath: string;
  /** Whether to run migrations on startup (default: true) */
  runMigrations?: boolean | undefined;
  /** Whether to seed default data if database is empty (default: true) */
  seedData?: boolean | undefined;
  /** Enable verbose logging (default: false) */
  verbose?: boolean | undefined;
  /**
   * SQLite writer-lock wait in milliseconds. Defaults to the
   * production floor. High-contention harnesses may raise this so
   * parallel fixture writers do not surface transient `database is locked`
   * errors as operator-facing sale failures.
   */
  sqliteBusyTimeoutMs?: number | undefined;
  /**
   * Override the folder that holds the generated Drizzle SQL files +
   * `meta/_journal.json`. Defaults to the `migrations/` directory adjacent
   * to this compiled module (valid for dev, tests, and the standalone
   * server). Packaged Electron builds must pass an explicit path because
   * Vite bundles the server into a single `.cjs` and the `.sql` assets
   * ship separately via Forge `extraResource`.
   */
  migrationsFolder?: string | undefined;
  /**
   * 64-char hex string (32 raw bytes) used as the SQLCipher
   * page-encryption key. When supplied, the runtime issues
   * `PRAGMA cipher='sqlcipher'`, `PRAGMA legacy=4`, and `PRAGMA key`
   * immediately after the native `Database` constructor and before any
   * other PRAGMA, so the on-disk file is unreadable without it. The
   * SQLCipher mode is selected via
   * SQLite3MultipleCiphers' `cipher='sqlcipher'` + `legacy=4` pragmas.
   * When omitted (tests and standalone development), the database opens in
   * cleartext for fixtures and local development. Standalone startup rejects
   * an omitted key outside development/test before it reaches this lower-level
   * API. The key is
   * forwarded from Electron `safeStorage` (see
   * `apps/desktop/src/main/db-key-store.ts`); the standalone server
   * accepts `process.env.PUNTOVIVO_DB_KEY` as its production key source.
   *
   * Has no effect when `dbPath === ':memory:'` — the SQLCipher fork
   * rejects `PRAGMA key` on in-memory or temporary databases
   * (`SqliteError: Setting key not supported for in-memory or temporary databases`),
   * and there is no on-disk surface to protect either way.
   */
  encryptionKey?: string | undefined;
  /**
   * Explicit path to the better-sqlite3 native addon (.node) to load,
   * forwarded to the Database constructor's `nativeBinding` option. Normal
   * Node and Electron runtimes omit it and share v13's bundled Node-API
   * prebuild; retain this seam for controlled diagnostics and custom
   * packaging layouts only.
   */
  nativeBindingPath?: string | undefined;
  /** Running app version included in automatic pre-migration backup filenames. */
  appVersion?: string | undefined;
  /** Optional override directory for automatic pre-migration backups (defaults to `<dbDir>/pre-migration`). */
  preMigrationBackupDir?: string | undefined;
  /** Checks that must pass before anything migrates; a throw aborts with the schema untouched. */
  beforeMigrations?: ((db: DatabaseInstance) => void) | undefined;
  /** Finishes migration work SQL cannot do, right after the migrations commit on this connection. */
  afterMigrations?: ((db: DatabaseInstance) => void) | undefined;
}

/**
 * Validate the SQLCipher key. We accept only the raw-bytes
 * form (`x'<hex64>'`) to keep the boot path KDF-free and to surface
 * obviously-broken keys (truncated hex, accidental passphrase) as a
 * boot-time error instead of a `SQLITE_NOTADB` later when the first
 * `.prepare()` runs.
 */
export function assertEncryptionKeyShape(key: string): void {
  if (!/^[0-9a-f]{64}$/i.test(key)) {
    throw new Error(
      'encryptionKey must be a 64-character hex string (32 raw bytes); reject the key source before boot'
    );
  }
}

/** Key a connection as SQLCipher v4. Must run before any statement that reads a page. */
export function applySqlCipherKey(sqlite: Database.Database, encryptionKey: string): void {
  assertEncryptionKeyShape(encryptionKey);
  sqlite.pragma("cipher = 'sqlcipher'");
  sqlite.pragma('legacy = 4');
  sqlite.pragma(`key = "x'${encryptionKey}'"`);
}

/**
 * Clamp-validate the SQLite `busy_timeout` (ms) before it reaches the PRAGMA.
 * Defaults to `DEFAULT_SQLITE_BUSY_TIMEOUT_MS` when unset. The `[0, 60000]`
 * bound rejects an accidental seconds value (e.g. `30` meaning 30 s) or a
 * runaway wait: under the single-writer embedded topology a writer blocked
 * longer than a minute is a bug to surface, not a wait to honour.
 */
export function normalizeSqliteBusyTimeoutMs(value: number | undefined): number {
  if (value === undefined) {
    return DEFAULT_SQLITE_BUSY_TIMEOUT_MS;
  }
  if (!Number.isInteger(value) || value < 0 || value > 60_000) {
    throw new Error('sqliteBusyTimeoutMs must be an integer from 0 to 60000 milliseconds');
  }
  return value;
}
