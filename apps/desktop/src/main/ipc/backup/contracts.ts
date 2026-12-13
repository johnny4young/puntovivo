/**
 * stable contracts injected into the desktop backup IPC flows.
 *
 * @module main/ipc/backup/contracts
 */

import type { BrowserWindow } from 'electron';
import type { BackupProtectionStatus } from '../../backup-protection.js';
import type { DbKeyRotationStatus } from '../../encryption-setup.js';
import type { BackupCloudVault } from '../../backup/cloud-vault.js';
import type {
  BackupRestoreDrillErrorCode,
  BackupRestoreDrillReport,
} from '../../backup/restore-drill.js';
import type { BackupScheduler } from '../../backup/scheduler.js';
import type { createBackupBundle } from '../../backup/backup-bundle.js';
import type { AuditAnchorPoint } from '@puntovivo/server/audit-anchor';

interface BackupRestoreDrillAuditBase {
  tenantId: string;
  actorId: string;
  resourceId: string;
}

export interface BackupKeyRevealAuditInput {
  tenantId: string;
  actorId: string;
  outcome: 'revealed' | 'failed';
}

export interface DbKeyRotationAuditInput {
  tenantId: string;
  actorId: string;
  outcome: 'rotated' | 'failed';
}

export type BackupRestoreDrillAuditInput = BackupRestoreDrillAuditBase &
  (
    | {
        outcome: 'passed';
        report: BackupRestoreDrillReport;
        errorCode?: never;
      }
    | {
        outcome: 'failed';
        errorCode: BackupRestoreDrillErrorCode;
        report?: never;
      }
  );

export interface DesktopDatabaseActionResult {
  success: boolean;
  cancelled: boolean;
  path?: string;
  /**
   * bytes of the produced backup ZIP. Existing renderer callers
   * can ignore it; future toasts/diagnostics may surface it.
   */
  sizeBytes?: number;
  /**
   * a restore succeeded from a bundle WITHOUT a verifiable
   * manifest MAC (pre-v2, or a stripped one). The renderer surfaces a
   * warning so an unauthenticated restore is never silent.
   */
  unauthenticated?: boolean;
  error?: string;
  /**
   * the selected bundle is encrypted with a DIFFERENT
   * device's key. The staging copy is held server-side under `token`;
   * the renderer prompts the operator for the source device's backup
   * key and completes the restore via `provideRestoreKey(token, key)`.
   */
  needsKey?: boolean;
  token?: string;
}

export interface BackupIpcDeps {
  /** Absolute path of the live encrypted SQLite database. */
  dbPath: string;
  /** Migrations bundled with this build; a restore refuses a database that has more. */
  migrationsPath: string;
  /** Absolute path of the safeStorage-sealed audit freshness envelope. */
  auditAnchorStatePath: string;
  /** Live main window (or null) — parents the native save/open dialogs. */
  getMainWindow: () => BrowserWindow | null;
  /**
   * resolves (and caches) this install's SQLCipher key from the
   * safeStorage envelope; owned by index.ts because the embedded-server
   * boot shares the same cache.
   */
  resolveDatabaseEncryptionKey: () => Promise<string>;
  /** Builds bundles off the main thread in the app; tests use the in-thread helper. */
  createBackupBundle?: typeof createBackupBundle;
  /** Resolves this install's independent audit-head anchor secret. */
  resolveAuditAnchorKey: () => Promise<string>;
  /** Replace freshness state after an explicitly trusted offline restore. */
  replaceAuditAnchorState: (
    points: ReadonlyArray<{ tenantId: string } & AuditAnchorPoint>
  ) => Promise<void>;
  /** Non-secret SQLCipher/key-custody attestation for the admin UI. */
  getBackupProtectionStatus: () => BackupProtectionStatus;
  /**
   * Stops the embedded server, runs `operation`, then restarts the server
   * (optionally reloading the renderer). Owned by index.ts because it
   * drives the server lifecycle.
   */
  runWithServerRestart: <T>(
    operation: () => Promise<T>,
    options?: { reloadWindow?: boolean }
  ) => Promise<T>;
  /** Serializes manual backup, scheduled snapshot and restore lifecycle work. */
  runExclusiveBackupOperation: <T>(operation: () => Promise<T>) => Promise<T>;
  /** Device-local encrypted snapshot scheduler owned by main/index.ts. */
  backupScheduler: BackupScheduler;
  /** Device-local, safeStorage-sealed S3-compatible backup vault. */
  backupCloudVault: BackupCloudVault;
  /** Opens Electron's native directory picker without trusting a renderer path. */
  chooseBackupScheduleDirectory: () => Promise<string | null>;
  /** Runs a read-only comparison against the latest scheduler-owned snapshot. */
  runBackupRestoreDrill: (tenantId: string) => Promise<BackupRestoreDrillReport>;
  /** Writes the admin actor's immutable, tenant-scoped drill evidence; rejects when it cannot. */
  recordBackupRestoreDrillAudit: (input: BackupRestoreDrillAuditInput) => Promise<void>;
  /** Writes the admin actor's immutable, tenant-scoped key-reveal evidence. */
  recordBackupKeyRevealAudit: (input: BackupKeyRevealAuditInput) => Promise<void>;
  /** Offline SQLCipher key rotation; owned by encryption-setup. */
  rotateDatabaseKey: () => Promise<void>;
  /** Non-secret rotation status (supported / pending / envelope mtime). */
  getKeyRotationStatus: () => DbKeyRotationStatus;
  /** Writes the admin actor's immutable, tenant-scoped rotation evidence. */
  recordDbKeyRotationAudit: (input: DbKeyRotationAuditInput) => Promise<void>;
}
