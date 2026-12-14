/**
 * stable IPC registration surface for desktop backup and restore.
 *
 * Main-process state that must remain owned by `main/index.ts` is injected
 * through BackupIpcDeps. Focused modules own backup creation and validated
 * restore/rekey state without creating a cycle back to the desktop bootstrap.
 *
 * @module main/ipc/backup
 */

import { ipcMain } from 'electron';
import { captureDesktopIpcSessionResult } from './session-authorization.js';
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

export function registerBackupIpc(deps: BackupIpcDeps): void {
  ipcMain.handle('create-database-backup', (_event, passphrase: unknown) =>
    handleCreateDatabaseBackup(deps, passphrase)
  );
  ipcMain.handle('cancel-database-backup', () =>
    captureDesktopIpcSessionResult(() => handleCancelDatabaseBackup())
  );
  ipcMain.handle('restore-database-backup', () => handleRestoreDatabaseBackup(deps));
  ipcMain.handle('list-pre-migration-backups', () => handleListPreMigrationBackups(deps));
  ipcMain.handle('restore-pre-migration-backup', (_event, filename: unknown) =>
    handleRestorePreMigrationBackup(deps, filename)
  );
  // cross-device restore completion + admin key reveal.
  ipcMain.handle('provide-restore-key', (_event, token: unknown, keyHex: unknown) =>
    handleProvideRestoreKey(deps, token, keyHex)
  );
  ipcMain.handle('cancel-restore-staging', (_event, token: unknown) =>
    handleCancelRestoreStaging(token)
  );
  ipcMain.handle('get-backup-encryption-key', () => handleGetBackupEncryptionKey(deps));
  ipcMain.handle('rotate-db-encryption-key', () => handleRotateDbEncryptionKey(deps));
  ipcMain.handle('get-db-key-rotation-status', () => handleGetDbKeyRotationStatus(deps));
  ipcMain.handle('get-backup-protection-status', () => handleGetBackupProtectionStatus(deps));
  ipcMain.handle('get-backup-schedule-status', () => handleGetBackupScheduleStatus(deps));
  ipcMain.handle('update-backup-schedule', (_event, input: unknown) =>
    handleUpdateBackupSchedule(deps, input)
  );
  ipcMain.handle('choose-backup-schedule-destination', () =>
    handleChooseBackupScheduleDestination(deps)
  );
  ipcMain.handle('run-backup-snapshot-now', () => handleRunBackupSnapshotNow(deps));
  ipcMain.handle('run-backup-restore-drill', () => handleRunBackupRestoreDrill(deps));
  ipcMain.handle('get-backup-cloud-vault-status', () => handleGetBackupCloudVaultStatus(deps));
  ipcMain.handle('configure-backup-cloud-vault', (_event, input: unknown) =>
    handleConfigureBackupCloudVault(deps, input)
  );
  ipcMain.handle('disconnect-backup-cloud-vault', () => handleDisconnectBackupCloudVault(deps));
  ipcMain.handle('test-backup-cloud-vault', () => handleTestBackupCloudVault(deps));
}
