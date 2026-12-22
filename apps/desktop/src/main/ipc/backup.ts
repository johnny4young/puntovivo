/**
 * stable IPC registration surface for desktop backup and restore.
 *
 * Main-process state that must remain owned by `main/index.ts` is injected
 * through BackupIpcDeps. Focused modules own backup creation and validated
 * restore/rekey state without creating a cycle back to the desktop bootstrap.
 *
 * @module main/ipc/backup
 */

import { captureDesktopIpcSessionResult } from './session-authorization.js';
import type { TrustedIpcRegistrar } from './trusted-ipc.ts';
import type { BackupIpcDeps } from './backup/contracts.js';
import { handleCancelDatabaseBackup, handleCreateDatabaseBackup } from './backup/create.js';
import {
  handleCancelRestoreStaging,
  handleListPreMigrationBackups,
  handleProvideRestoreKey,
  handleRestoreDatabaseBackup,
  handleRestorePreMigrationBackup,
} from './backup/restore.js';
import { handleGetBackupEncryptionKey } from './backup/encryption-key.js';
import {
  handleGetDbKeyRotationStatus,
  handleRotateDbEncryptionKey,
} from './backup/key-rotation.js';
import { handleGetBackupProtectionStatus } from './backup/status.js';
import { handleRunBackupRestoreDrill } from './backup/drill.js';
import {
  handleConfigureBackupCloudVault,
  handleDisconnectBackupCloudVault,
  handleGetBackupCloudVaultStatus,
  handleTestBackupCloudVault,
} from './backup/cloud-vault.js';
import {
  handleChooseBackupScheduleDestination,
  handleGetBackupScheduleStatus,
  handleRunBackupSnapshotNow,
  handleUpdateBackupSchedule,
} from './backup/schedule.js';

export type { BackupIpcDeps, DesktopDatabaseActionResult } from './backup/contracts.js';
export { clearPendingRestore, type PreMigrationBackupSummary } from './backup/restore.js';

export function registerBackupIpc(deps: BackupIpcDeps & { ipc: TrustedIpcRegistrar }): void {
  const { handleTrusted } = deps.ipc;
  handleTrusted('create-database-backup', (_event, passphrase: unknown) =>
    handleCreateDatabaseBackup(deps, passphrase)
  );
  handleTrusted('cancel-database-backup', () =>
    captureDesktopIpcSessionResult(() => handleCancelDatabaseBackup())
  );
  handleTrusted('restore-database-backup', () => handleRestoreDatabaseBackup(deps));
  handleTrusted('list-pre-migration-backups', () => handleListPreMigrationBackups(deps));
  handleTrusted('restore-pre-migration-backup', (_event, filename: unknown) =>
    handleRestorePreMigrationBackup(deps, filename)
  );
  // cross-device restore completion + admin key reveal.
  handleTrusted('provide-restore-key', (_event, token: unknown, keyHex: unknown) =>
    handleProvideRestoreKey(deps, token, keyHex)
  );
  handleTrusted('cancel-restore-staging', (_event, token: unknown) =>
    handleCancelRestoreStaging(token)
  );
  handleTrusted('get-backup-encryption-key', () => handleGetBackupEncryptionKey(deps));
  handleTrusted('rotate-db-encryption-key', () => handleRotateDbEncryptionKey(deps));
  handleTrusted('get-db-key-rotation-status', () => handleGetDbKeyRotationStatus(deps));
  handleTrusted('get-backup-protection-status', () => handleGetBackupProtectionStatus(deps));
  handleTrusted('get-backup-schedule-status', () => handleGetBackupScheduleStatus(deps));
  handleTrusted('update-backup-schedule', (_event, input: unknown) =>
    handleUpdateBackupSchedule(deps, input)
  );
  handleTrusted('choose-backup-schedule-destination', () =>
    handleChooseBackupScheduleDestination(deps)
  );
  handleTrusted('run-backup-snapshot-now', () => handleRunBackupSnapshotNow(deps));
  handleTrusted('run-backup-restore-drill', () => handleRunBackupRestoreDrill(deps));
  handleTrusted('get-backup-cloud-vault-status', () => handleGetBackupCloudVaultStatus(deps));
  handleTrusted('configure-backup-cloud-vault', (_event, input: unknown) =>
    handleConfigureBackupCloudVault(deps, input)
  );
  handleTrusted('disconnect-backup-cloud-vault', () => handleDisconnectBackupCloudVault(deps));
  handleTrusted('test-backup-cloud-vault', () => handleTestBackupCloudVault(deps));
}
