/** Which server worker exits main must never retry (ADR 0034). */

/** How a worker ended, as the crash log records it. */
export type WorkerExitKind = 'oom' | 'uncaught' | 'unknown';

/** Why a worker that died must not be restarted. */
export type WorkerFatalCause = 'corruption' | 'key' | 'schema-downgrade' | 'pre-migration-backup';

const CORRUPTION_CODES = new Set(['SQLITE_CORRUPT', 'SQLITE_NOTADB', 'SQLITE_CORRUPT_VTAB']);
const CORRUPTION_MESSAGES = [/database disk image is malformed/i, /file is not a database/i];
// Anchor store and key envelope failures: restarting reopens the same state.
const KEY_CODE = /^(AUDIT_ANCHOR_[A-Z_]+|DB_KEY_[A-Z_]+|SQLITE_AUTH)$/;
const SCHEMA_DOWNGRADE_CODE = 'SCHEMA_NEWER_THAN_APP';
const PRE_MIGRATION_BACKUP_CODE = 'PRE_MIGRATION_BACKUP_FAILED';

/** A corrupt database, incompatible schema, or bad key is never retried. */
export function classifyFatalCause(error: Error): WorkerFatalCause | null {
  const code = (error as { code?: unknown }).code;
  // Anchor failures are thrown with the code as their message.
  const candidates = [typeof code === 'string' ? code : '', error.message.trim()];
  if (
    candidates.includes(SCHEMA_DOWNGRADE_CODE) ||
    error.name === 'SchemaNewerThanAppError' ||
    /newer than this (build|app supports)/i.test(error.message)
  ) {
    return 'schema-downgrade';
  }
  if (candidates.includes(PRE_MIGRATION_BACKUP_CODE) || error.name === 'PreMigrationBackupError') {
    return 'pre-migration-backup';
  }
  if (candidates.some(value => CORRUPTION_CODES.has(value))) return 'corruption';
  if (candidates.some(value => KEY_CODE.test(value))) return 'key';
  if (CORRUPTION_MESSAGES.some(pattern => pattern.test(error.message))) return 'corruption';
  return null;
}
