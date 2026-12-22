import { contextBridge, ipcRenderer } from 'electron';
import type { BackupProtectionStatus } from '../main/backup-protection.js';
import type {
  BackupCloudVaultConfigInput,
  BackupCloudVaultErrorCode,
  BackupCloudVaultStatus,
} from '../main/backup/cloud-vault.js';
import type { BackupRestoreDrillReport } from '../main/backup/restore-drill.js';
import type { BackupScheduleFrequency, BackupScheduleStatus } from '../main/backup/scheduler.js';
import type { PreMigrationBackupSummary } from '../main/ipc/backup.js';
import type { WorkerRestartStats } from '../main/server-host/crash-log.js';
import type { EmbeddedServerState } from '../main/server-lifecycle.js';
import type { ScaleSaveResult, ScaleSettingsState } from '../main/ipc/scale-handlers.js';
import type { ScaleConfig, ScaleReadResult } from '../main/scale/protocol.js';
import {
  unwrapDesktopIpcSessionResult,
  type DesktopIpcSessionResult,
} from '../main/ipc/session-authorization.js';
import { createSessionApi, type SessionAPI } from './session-api.js';

export type { SessionAPI } from './session-api.js';

// Type definitions for exposed API
export interface ElectronAPI {
  getServerState: () => Promise<EmbeddedServerState>;
  onServerStateChange: (listener: (state: EmbeddedServerState) => void) => () => void;
  getServerRestartStats: () => Promise<WorkerRestartStats>;
  /** The production main process never registers this test-only IPC. */
  crashServerWorkerForE2e?: () => Promise<{ ok: boolean }>;
  exhaustServerWorkerHeapForE2e?: () => Promise<{ ok: boolean }>;
  /** The production main process never registers this test-only IPC. */
  requestE2eAppQuit?: () => Promise<{ ok: true }>;
  simulateDownloadedAppUpdateForE2e?: (version: string) => Promise<unknown>;
  evaluateAppUpdateCandidateForE2e?: (
    version: string,
    mode: 'normal' | 'rollback'
  ) => Promise<boolean>;
  wasAppUpdateRestartRequestedForE2e?: () => Promise<boolean>;
  getAppVersion: () => Promise<string>;
  getServerUrl: () => Promise<string>;
  /** Opens or focuses the sandboxed customer-facing auxiliary window. */
  openCustomerDisplay: (accessId: string) => Promise<{ ok: true }>;
  getAutoUpdateStatus: () => Promise<{
    isAvailable: boolean;
    state: 'unavailable' | 'idle' | 'checking' | 'available' | 'downloaded' | 'error';
    installMode: 'auto' | 'manual';
    currentVersion: string;
    lastCheckedAt: string | null;
    lastUpdatedAt: string | null;
    downloadedVersion: string | null;
    downloadedAt: string | null;
    installReady: boolean;
    updateFloorVersion: string | null;
    rolloutMode: 'normal' | 'rollback' | null;
    rolloutPercentage: 10 | 50 | 100 | null;
    rolloutTargetVersion: string | null;
    rolloutPolicyCheckedAt: string | null;
    releaseName: string | null;
    releaseNotes: string | null;
    releaseDate: string | null;
    updateUrl: string | null;
    error: string | null;
    reason: string | null;
  }>;
  onAutoUpdateStatus: (
    listener: (status: Awaited<ReturnType<ElectronAPI['getAutoUpdateStatus']>>) => void
  ) => () => void;
  checkForAppUpdates: () => Promise<{
    isAvailable: boolean;
    state: 'unavailable' | 'idle' | 'checking' | 'available' | 'downloaded' | 'error';
    installMode: 'auto' | 'manual';
    currentVersion: string;
    lastCheckedAt: string | null;
    lastUpdatedAt: string | null;
    downloadedVersion: string | null;
    downloadedAt: string | null;
    installReady: boolean;
    updateFloorVersion: string | null;
    rolloutMode: 'normal' | 'rollback' | null;
    rolloutPercentage: 10 | 50 | 100 | null;
    rolloutTargetVersion: string | null;
    rolloutPolicyCheckedAt: string | null;
    releaseName: string | null;
    releaseNotes: string | null;
    releaseDate: string | null;
    updateUrl: string | null;
    error: string | null;
    reason: string | null;
  }>;
  restartToApplyAppUpdate: () => Promise<{
    success: boolean;
    error?: string;
  }>;
  getTraySettings: () => Promise<{
    enabled: boolean;
    closeToTray: boolean;
  }>;
  updateTraySettings: (settings: { enabled: boolean; closeToTray: boolean }) => Promise<{
    enabled: boolean;
    closeToTray: boolean;
  }>;
  getThemePreference: () => Promise<'light' | 'dark' | 'system'>;
  updateThemePreference: (
    preference: 'light' | 'dark' | 'system'
  ) => Promise<'light' | 'dark' | 'system'>;
  /** Lists OS queues and this tenant's selection on this device; optional for older preload compatibility. */
  getSystemPrinters?: () => Promise<{
    printers: Array<{ name: string; displayName: string }>;
    selectedDeviceName: string | null;
  }>;
  /** Only an enumerated system name or null (ask in dialog) is accepted. */
  selectSystemPrinter?: (name: string | null) => Promise<{
    printers: Array<{ name: string; displayName: string }>;
    selectedDeviceName: string | null;
  }>;
  /** Opens a real print dialog for a synthetic test receipt; never records a sale. */
  testSystemPrinter?: () => Promise<{ success: boolean; errorCode?: string; error?: string }>;
  /** Whether this device has a saved scale the register can read. */
  getScaleStatus?: () => Promise<{ configured: boolean }>;
  /** Admin/manager: enumerated serial ports and this device's saved scale. */
  getScaleSettings?: () => Promise<ScaleSettingsState>;
  /** Only an enumerated port is accepted; null removes the scale. */
  saveScaleSettings?: (config: ScaleConfig | null) => Promise<ScaleSaveResult>;
  /** Reads once with an unsaved configuration. */
  testScale?: (config: ScaleConfig) => Promise<ScaleReadResult>;
  /** One stable weight from the saved scale, in kilograms. */
  readScale?: () => Promise<ScaleReadResult>;
  getReceiptPrintSettings: () => Promise<{
    silent: boolean;
    printBackground: boolean;
  }>;
  updateReceiptPrintSettings: (settings: { silent: boolean; printBackground: boolean }) => Promise<{
    silent: boolean;
    printBackground: boolean;
  }>;
  /**
   * Optional passphrase adds a key-wrap to the bundle so another
   * device can restore it from the phrase instead of the raw key.
   */
  createDatabaseBackup: (passphrase?: string) => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    error?: string;
  }>;
  cancelDatabaseBackup: () => Promise<{ success: boolean }>;
  restoreDatabaseBackup: () => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    error?: string;
    /**
     * the selected bundle is encrypted with a DIFFERENT
     * device's key; the renderer must prompt for it and complete the
     * restore via `provideRestoreKey(token, keyHex)`.
     */
    needsKey?: boolean;
    token?: string;
  }>;
  listPreMigrationBackups: () => Promise<{
    success: boolean;
    backups: PreMigrationBackupSummary[];
    error?: string;
  }>;
  restorePreMigrationBackup: (filename: string) => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    error?: string;
  }>;
  /**
   * complete a cross-device restore with the SOURCE
   * device's 64-hex backup key. A wrong key returns
   * `{ needsKey: true, error }` and keeps the staged bundle so the
   * operator can retry.
   */
  provideRestoreKey: (
    token: string,
    keyHex: string
  ) => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    error?: string;
    needsKey?: boolean;
    token?: string;
  }>;
  /**
   * discard the pending cross-device restore staging when
   * the operator dismisses the key prompt. A stale token is a silent
   * no-op (`success: false`).
   */
  cancelRestoreStaging: (token: string) => Promise<{ success: boolean }>;
  /**
   * reveal THIS install's backup encryption key (admin
   * only; the renderer gates the reveal behind an explicit
   * confirmation). Needed to restore this device's bundles on
   * another machine.
   */
  getBackupEncryptionKey: () => Promise<{
    success: boolean;
    key?: string;
    error?: 'audit_unavailable' | 'key_unavailable';
  }>;
  /**
   * rotate THIS install's SQLCipher key (admin only; the
   * renderer gates the action behind an explicit confirmation). The
   * embedded server restarts around the offline rekey.
   */
  rotateDbEncryptionKey: () => Promise<{
    success: boolean;
    error?: 'unsupported' | 'rotation_pending' | 'rotation_failed';
  }>;
  /** admin-only rotation status; never includes key material. */
  getDbKeyRotationStatus: () => Promise<{
    supported: boolean;
    pending: boolean;
    envelopeUpdatedAt: string | null;
  }>;
  /** admin-only protection metadata; never includes the key. */
  getBackupProtectionStatus: () => Promise<{
    success: boolean;
    status?: BackupProtectionStatus;
    error?: string;
  }>;
  /** device-local encrypted snapshot schedule. */
  getBackupScheduleStatus: () => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    error?: string;
  }>;
  updateBackupSchedule: (input: {
    frequency: BackupScheduleFrequency;
    destinationMode?: 'managed';
  }) => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    error?: string;
  }>;
  chooseBackupScheduleDestination: () => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    cancelled?: boolean;
    error?: string;
  }>;
  runBackupSnapshotNow: () => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    error?: string;
  }>;
  /** admin-only, non-destructive restore readiness drill. */
  runBackupRestoreDrill: () => Promise<
    | { success: true; report: BackupRestoreDrillReport }
    | { success: false; error: 'snapshot_unavailable' | 'drill_failed' }
  >;
  /** admin-only S3-compatible backup vault; secrets are write-only. */
  getBackupCloudVaultStatus: () => Promise<{
    success: boolean;
    status?: BackupCloudVaultStatus;
    error?: BackupCloudVaultErrorCode;
  }>;
  configureBackupCloudVault: (input: BackupCloudVaultConfigInput) => Promise<{
    success: boolean;
    status?: BackupCloudVaultStatus;
    error?: BackupCloudVaultErrorCode;
  }>;
  disconnectBackupCloudVault: () => Promise<{
    success: boolean;
    status?: BackupCloudVaultStatus;
    error?: BackupCloudVaultErrorCode;
  }>;
  testBackupCloudVault: () => Promise<{
    success: boolean;
    status?: BackupCloudVaultStatus;
    error?: BackupCloudVaultErrorCode;
  }>;
  printReceipt: (
    receiptHtml: string
  ) => Promise<{ success: boolean; error?: string; errorCode?: string }>;
  printDocument: (
    documentHtml: string
  ) => Promise<{ success: boolean; error?: string; errorCode?: string }>;
  updateMainLocale: (locale: string) => Promise<'en' | 'es'>;
  device: DeviceAPI;
  runtime: RuntimeAPI;
  peripherals: PeripheralsAPI;
}

/**
 * Hub-client local hardware bridge API. The renderer in
 * `authorityMode === 'hub_client'` fetches ESC/POS bytes from the
 * hub and pipes them here so the main process can write them to the
 * locally-attached printer / drawer. Per ADR-0008 rule 6 the bridge
 * NEVER touches operational tables; the IPC payload is just bytes
 * + transport hint.
 */
export interface LocalEscPosTransportHint {
  channel: 'usb' | 'tcp' | 'serial' | 'mock';
  host?: string | null;
  port?: number | null;
  vendorId?: number | null;
  productId?: number | null;
  devicePath?: string | null;
  timeoutMs?: number | null;
}

export interface PeripheralsAPI {
  dispatchLocalEscpos: (payload: {
    bytes: number[];
    transport: LocalEscPosTransportHint;
  }) => Promise<{ success: boolean; error?: string; errorCode?: string }>;
}

/**
 * Authority Node runtime config exposed to the renderer
 * synchronously so `apps/web/src/lib/trpc.ts` can resolve the tRPC
 * base URL at module init (the alternative — async fetch — would
 * race against the first tRPC call). The shape mirrors the server's
 * `RuntimeConfig` projection used by /api/health. `localApiUrl` is a
 * preformatted origin so the renderer never reconstructs the main process bind
 * contract or silently falls back to the historical port 8090.
 */
export interface RendererRuntimeConfig {
  authorityMode: 'device_local' | 'site_hub' | 'hub_client';
  localApiUrl: string;
  hubUrl: string | null;
  siteId: string | null;
  deviceId: string | null;
}

export interface RuntimeAPI {
  getConfigSync: () => RendererRuntimeConfig;
  /** Resolves once main has started the embedded server. */
  whenServerReady: () => Promise<void>;
}

/**
 * Persistent device id under the user's data folder. The
 * id is server-issued by `auth.registerDevice`; the renderer caches
 * it in localStorage AND mirrors it here so a localStorage clear
 * does not lose the registration.
 *
 * The renderer accesses this via
 * `(window.electron.device).getId/setId` — see
 * `apps/web/src/lib/deviceId.ts`.
 */
export interface DeviceAPI {
  getId: () => Promise<string | null>;
  setId: (id: string) => Promise<void>;
}

export interface SyncAPI {
  getStatus: () => Promise<{
    isOnline: boolean;
    lastSync: string | null;
    pendingItems: number;
    conflicts: number;
  }>;
  triggerSync: () => Promise<{
    success: boolean;
    synced: number;
    errors: string[];
    isOnline: boolean;
    lastSync: string | null;
    pendingItems: number;
    conflicts: number;
  }>;
}

/**
 * vector 1 — desktop session lifecycle. Renderer's
 * AuthProvider calls `register(accessToken)` after a successful login
 * (and after every successful `auth.refresh` rotation), and `clear()`
 * after logout. Until `register` succeeds, every `sync.*`
 * call rejects with `SESSION_NOT_REGISTERED`.
 */
export interface DesktopBridgeAPI extends ElectronAPI {
  sync: SyncAPI;
  session: SessionAPI;
}

async function invokeSessionProtected<T>(channel: string, ...args: unknown[]): Promise<T> {
  const result = (await ipcRenderer.invoke(channel, ...args)) as DesktopIpcSessionResult<T>;
  return unwrapDesktopIpcSessionResult(result);
}

const deviceAPI: DeviceAPI = {
  getId: () => ipcRenderer.invoke('device:get-id'),
  setId: (id: string) => invokeSessionProtected('device:set-id', id),
};

// sync IPC for runtime config so the renderer's tRPC client
// can pick the right base URL at module init. The handler in main is
// `ipcMain.on('runtime:get-config', e => e.returnValue = config)`,
// resolved once at boot and cached.
const runtimeAPI: RuntimeAPI = {
  getConfigSync: () => ipcRenderer.sendSync('runtime:get-config') as RendererRuntimeConfig,
  whenServerReady: () => ipcRenderer.invoke('runtime:when-server-ready'),
};

// Hub-client local hardware bridge API. Async IPC; the
// main side calls `dispatchLocalEscpos` from the local-bridge
// module which writes the bytes to the resolved transport. Returns
// {success, error?, errorCode?} so the renderer can surface a
// translatable toast on failure.
const peripheralsAPI: PeripheralsAPI = {
  dispatchLocalEscpos: payload => ipcRenderer.invoke('peripherals:dispatch-local-escpos', payload),
};

const isE2eBuild = typeof __PUNTOVIVO_E2E_BUILD__ === 'boolean' ? __PUNTOVIVO_E2E_BUILD__ : false;

// Custom APIs for renderer
const electronAPI: ElectronAPI = {
  getAppVersion: () => ipcRenderer.invoke('get-app-version'),
  getServerUrl: () => ipcRenderer.invoke('get-server-url'),
  getServerState: () => ipcRenderer.invoke('server:get-state'),
  onServerStateChange: listener => {
    const handler = (_event: unknown, state: EmbeddedServerState) => listener(state);
    ipcRenderer.on('server:state', handler);
    return () => {
      ipcRenderer.removeListener('server:state', handler);
    };
  },
  getServerRestartStats: () => ipcRenderer.invoke('server:get-restart-stats'),
  ...(isE2eBuild
    ? {
        crashServerWorkerForE2e: () => ipcRenderer.invoke('e2e:crash-server-worker'),
        exhaustServerWorkerHeapForE2e: () => ipcRenderer.invoke('e2e:exhaust-server-worker-heap'),
      }
    : {}),
  openCustomerDisplay: (accessId: string) =>
    invokeSessionProtected('window:open-customer-display', accessId),
  getAutoUpdateStatus: () => ipcRenderer.invoke('get-auto-update-status'),
  onAutoUpdateStatus: listener => {
    const handler = (
      _event: unknown,
      status: Awaited<ReturnType<ElectronAPI['getAutoUpdateStatus']>>
    ) => listener(status);
    ipcRenderer.on('app:auto-update-status', handler);
    return () => {
      ipcRenderer.removeListener('app:auto-update-status', handler);
    };
  },
  checkForAppUpdates: () => ipcRenderer.invoke('check-for-app-updates'),
  restartToApplyAppUpdate: () => ipcRenderer.invoke('restart-to-apply-app-update'),
  getTraySettings: () => ipcRenderer.invoke('get-tray-settings'),
  updateTraySettings: settings => invokeSessionProtected('update-tray-settings', settings),
  getThemePreference: () => ipcRenderer.invoke('get-theme-preference'),
  updateThemePreference: preference =>
    invokeSessionProtected('update-theme-preference', preference),
  getSystemPrinters: () => invokeSessionProtected('list-system-printers'),
  selectSystemPrinter: name => invokeSessionProtected('select-system-printer', name),
  testSystemPrinter: () => ipcRenderer.invoke('test-system-printer'),
  getScaleStatus: () => invokeSessionProtected('scale:get-status'),
  getScaleSettings: () => invokeSessionProtected('scale:get-settings'),
  saveScaleSettings: config => invokeSessionProtected('scale:save-settings', config),
  testScale: config => invokeSessionProtected('scale:test', config),
  readScale: () => invokeSessionProtected('scale:read'),
  getReceiptPrintSettings: () => ipcRenderer.invoke('get-receipt-print-settings'),
  updateReceiptPrintSettings: settings =>
    invokeSessionProtected('update-receipt-print-settings', settings),
  createDatabaseBackup: (passphrase?: string) =>
    ipcRenderer.invoke('create-database-backup', passphrase),
  cancelDatabaseBackup: () => invokeSessionProtected('cancel-database-backup'),
  restoreDatabaseBackup: () => ipcRenderer.invoke('restore-database-backup'),
  listPreMigrationBackups: () => ipcRenderer.invoke('list-pre-migration-backups'),
  restorePreMigrationBackup: filename =>
    ipcRenderer.invoke('restore-pre-migration-backup', filename),
  provideRestoreKey: (token, keyHex) => ipcRenderer.invoke('provide-restore-key', token, keyHex),
  cancelRestoreStaging: token => ipcRenderer.invoke('cancel-restore-staging', token),
  getBackupEncryptionKey: () => ipcRenderer.invoke('get-backup-encryption-key'),
  rotateDbEncryptionKey: () => ipcRenderer.invoke('rotate-db-encryption-key'),
  getDbKeyRotationStatus: () => ipcRenderer.invoke('get-db-key-rotation-status'),
  getBackupProtectionStatus: () => ipcRenderer.invoke('get-backup-protection-status'),
  getBackupScheduleStatus: () => ipcRenderer.invoke('get-backup-schedule-status'),
  updateBackupSchedule: input => ipcRenderer.invoke('update-backup-schedule', input),
  chooseBackupScheduleDestination: () => ipcRenderer.invoke('choose-backup-schedule-destination'),
  runBackupSnapshotNow: () => ipcRenderer.invoke('run-backup-snapshot-now'),
  runBackupRestoreDrill: () => ipcRenderer.invoke('run-backup-restore-drill'),
  getBackupCloudVaultStatus: () => ipcRenderer.invoke('get-backup-cloud-vault-status'),
  configureBackupCloudVault: input => ipcRenderer.invoke('configure-backup-cloud-vault', input),
  disconnectBackupCloudVault: () => ipcRenderer.invoke('disconnect-backup-cloud-vault'),
  testBackupCloudVault: () => ipcRenderer.invoke('test-backup-cloud-vault'),
  printReceipt: (receiptHtml: string) => ipcRenderer.invoke('print-receipt', receiptHtml),
  printDocument: (documentHtml: string) => ipcRenderer.invoke('print-document', documentHtml),
  updateMainLocale: (locale: string) => ipcRenderer.invoke('update-main-locale', locale),
  device: deviceAPI,
  runtime: runtimeAPI,
  peripherals: peripheralsAPI,
  ...(isE2eBuild
    ? {
        requestE2eAppQuit: () => ipcRenderer.invoke('e2e:request-app-quit'),
        simulateDownloadedAppUpdateForE2e: version =>
          ipcRenderer.invoke('e2e:simulate-downloaded-app-update', version),
        evaluateAppUpdateCandidateForE2e: (version, mode) =>
          ipcRenderer.invoke('e2e:evaluate-app-update-candidate', version, mode),
        wasAppUpdateRestartRequestedForE2e: () =>
          ipcRenderer.invoke('e2e:was-app-update-restart-requested'),
      }
    : {}),
};

const syncAPI: SyncAPI = {
  getStatus: () => invokeSessionProtected('sync:getStatus'),
  triggerSync: () => invokeSessionProtected('sync:triggerSync'),
};

const sessionAPI = createSessionApi();

const desktopBridgeAPI: DesktopBridgeAPI = {
  ...electronAPI,
  sync: syncAPI,
  session: sessionAPI,
};

// Expose APIs to renderer process
contextBridge.exposeInMainWorld('electron', electronAPI);
contextBridge.exposeInMainWorld('sync', syncAPI);
contextBridge.exposeInMainWorld('session', sessionAPI);
contextBridge.exposeInMainWorld('api', desktopBridgeAPI);
