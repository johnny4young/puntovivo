/**
 * Type declarations for Electron preload APIs
 * These APIs are exposed when the app runs inside Electron
 */

import type { PasswordPolicy } from '@puntovivo/shared/password-policy';

export type EmbeddedServerState = 'starting' | 'running' | 'restarting' | 'fatal';

export interface ServerRestartStats {
  restartsLast7Days: number;
  lastCrashAt: string | null;
  entries: Array<Record<string, unknown>>;
}

export type ScaleProtocol = 'continuous' | 'toledo' | 'enq';
export type ScaleFraming = '8N1' | '7E1';
export type ScaleBaudRate = 2400 | 4800 | 9600 | 19200;
export interface ScaleConfig {
  path: string;
  protocol: ScaleProtocol;
  baudRate: ScaleBaudRate;
  framing: ScaleFraming;
}
export type ScaleErrorCode =
  | 'SCALE_NOT_CONFIGURED'
  | 'SCALE_DRIVER_UNAVAILABLE'
  | 'SCALE_DISCONNECTED'
  | 'SCALE_BUSY'
  | 'SCALE_NO_RESPONSE'
  | 'SCALE_UNSTABLE'
  | 'SCALE_OVERLOAD'
  | 'SCALE_NEGATIVE'
  | 'SCALE_EMPTY'
  | 'SCALE_UNSUPPORTED_UNIT';
export type ScaleReadResult =
  { status: 'ok'; kilograms: number } | { status: 'error'; code: ScaleErrorCode };
export interface ScaleSettingsState {
  available: boolean;
  ports: Array<{ path: string; label: string }>;
  config: ScaleConfig | null;
}
export type ScaleSaveResult =
  | { status: 'saved'; settings: ScaleSettingsState }
  | { status: 'error'; code: 'SCALE_INVALID_CONFIG' | 'SCALE_PORT_UNAVAILABLE' };

export interface ElectronAPI {
  /** Embedded server state; the web build has no embedded server. */
  getServerState?: () => Promise<EmbeddedServerState>;
  onServerStateChange?: (listener: (state: EmbeddedServerState) => void) => () => void;
  getServerRestartStats?: () => Promise<ServerRestartStats>;
  crashServerWorkerForE2e?: () => Promise<{ ok: boolean }>;
  exhaustServerWorkerHeapForE2e?: () => Promise<{ ok: boolean }>;
  /** Production main never registers this test-only IPC handler. */
  requestE2eAppQuit?: () => Promise<{ ok: true }>;
  simulateDownloadedAppUpdateForE2e?: (version: string) => Promise<unknown>;
  evaluateAppUpdateCandidateForE2e?: (
    version: string,
    mode: 'normal' | 'rollback'
  ) => Promise<boolean>;
  wasAppUpdateRestartRequestedForE2e?: () => Promise<boolean>;
  getAppVersion: () => Promise<string>;
  getServerUrl: () => Promise<string>;
  /** Opens or focuses the sandboxed customer-facing auxiliary window when supported by the host. */
  openCustomerDisplay?: (accessId: string) => Promise<{ ok: true }>;
  getAutoUpdateStatus: () => Promise<{
    isAvailable: boolean;
    state: 'unavailable' | 'idle' | 'checking' | 'available' | 'downloaded' | 'error';
    installMode?: 'auto' | 'manual';
    currentVersion: string;
    lastCheckedAt: string | null;
    lastUpdatedAt?: string | null;
    downloadedVersion?: string | null;
    downloadedAt?: string | null;
    installReady?: boolean;
    updateFloorVersion?: string | null;
    rolloutMode?: 'normal' | 'rollback' | null;
    rolloutPercentage?: 10 | 50 | 100 | null;
    rolloutTargetVersion?: string | null;
    rolloutPolicyCheckedAt?: string | null;
    releaseName: string | null;
    releaseNotes: string | null;
    releaseDate: string | null;
    updateUrl: string | null;
    error: string | null;
    reason: string | null;
  }>;
  onAutoUpdateStatus?: (
    listener: (status: Awaited<ReturnType<ElectronAPI['getAutoUpdateStatus']>>) => void
  ) => () => void;
  checkForAppUpdates: () => Promise<{
    isAvailable: boolean;
    state: 'unavailable' | 'idle' | 'checking' | 'available' | 'downloaded' | 'error';
    installMode?: 'auto' | 'manual';
    currentVersion: string;
    lastCheckedAt: string | null;
    lastUpdatedAt?: string | null;
    downloadedVersion?: string | null;
    downloadedAt?: string | null;
    installReady?: boolean;
    updateFloorVersion?: string | null;
    rolloutMode?: 'normal' | 'rollback' | null;
    rolloutPercentage?: 10 | 50 | 100 | null;
    rolloutTargetVersion?: string | null;
    rolloutPolicyCheckedAt?: string | null;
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
  /** Optional passphrase adds a cross-device key-wrap to the bundle. */
  createDatabaseBackup: (passphrase?: string) => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    error?: string;
  }>;
  /** Abort an active manual backup before its artifact is published. */
  cancelDatabaseBackup?: () => Promise<{ success: boolean }>;
  restoreDatabaseBackup: () => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    /** restore succeeded without a verifiable manifest MAC. */
    unauthenticated?: boolean;
    error?: string;
    /**
     * the bundle is encrypted with another device's key;
     * prompt the operator and complete via `provideRestoreKey`.
     */
    needsKey?: boolean;
    token?: string;
  }>;
  /** Lists automatic pre-migration safety backups stored on this device. */
  listPreMigrationBackups?: () => Promise<{
    success: boolean;
    backups: Array<{
      filename: string;
      sizeBytes: number;
      createdAt: string;
      appVersion: string | null;
      restorable: boolean;
    }>;
    error?: string;
  }>;
  /** Restores an enumerated automatic pre-migration safety backup by filename. */
  restorePreMigrationBackup?: (filename: string) => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    error?: string;
  }>;
  /** complete a cross-device restore with the source key. */
  provideRestoreKey?: (
    token: string,
    keyHex: string
  ) => Promise<{
    success: boolean;
    cancelled: boolean;
    path?: string;
    /** restore succeeded without a verifiable manifest MAC. */
    unauthenticated?: boolean;
    error?: string;
    needsKey?: boolean;
    token?: string;
  }>;
  /**
   * discard the pending restore staging when the key
   * prompt is dismissed; stale tokens are a silent no-op.
   */
  cancelRestoreStaging?: (token: string) => Promise<{ success: boolean }>;
  /** admin-gated reveal of this install's backup key. */
  getBackupEncryptionKey?: () => Promise<{
    success: boolean;
    key?: string;
    error?: 'audit_unavailable' | 'key_unavailable';
  }>;
  /** admin-gated offline rotation of this install's SQLCipher key. */
  rotateDbEncryptionKey?: () => Promise<{
    success: boolean;
    error?: 'unsupported' | 'rotation_pending' | 'rotation_failed';
  }>;
  /** non-secret rotation status; never includes key material. */
  getDbKeyRotationStatus?: () => Promise<{
    supported: boolean;
    pending: boolean;
    envelopeUpdatedAt: string | null;
  }>;
  /** non-secret SQLCipher and key-custody attestation. */
  getBackupProtectionStatus?: () => Promise<{
    success: boolean;
    status?: BackupProtectionStatus;
    error?: string;
  }>;
  /** device-local encrypted snapshot schedule. */
  getBackupScheduleStatus?: () => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    error?: string;
  }>;
  updateBackupSchedule?: (input: {
    frequency: BackupScheduleFrequency;
    destinationMode?: 'managed';
  }) => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    error?: string;
  }>;
  chooseBackupScheduleDestination?: () => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    cancelled?: boolean;
    error?: string;
  }>;
  runBackupSnapshotNow?: () => Promise<{
    success: boolean;
    status?: BackupScheduleStatus;
    error?: string;
  }>;
  /** non-destructive comparison against the latest snapshot. */
  runBackupRestoreDrill?: () => Promise<
    | { success: true; report: BackupRestoreDrillReport }
    | { success: false; error: 'snapshot_unavailable' | 'drill_failed' }
  >;
  /** admin-only S3-compatible backup vault; secrets are write-only. */
  getBackupCloudVaultStatus?: () => Promise<BackupCloudVaultResult>;
  configureBackupCloudVault?: (
    input: BackupCloudVaultConfigInput
  ) => Promise<BackupCloudVaultResult>;
  disconnectBackupCloudVault?: () => Promise<BackupCloudVaultResult>;
  testBackupCloudVault?: () => Promise<BackupCloudVaultResult>;
  printReceipt: (
    receiptHtml: string
  ) => Promise<{ success: boolean; error?: string; errorCode?: string }>;
  printDocument?: (
    documentHtml: string
  ) => Promise<{ success: boolean; error?: string; errorCode?: string }>;
  updateMainLocale?: (locale: string) => Promise<'en' | 'es'>;
  runtime?: RuntimeAPI;
  peripherals?: PeripheralsAPI;
}

export type BackupProtectionKeyStorage =
  'environment' | 'os_keychain' | 'basic_text' | 'unavailable';

export type BackupProtectionProvider =
  | 'environment'
  | 'macos_keychain'
  | 'windows_dpapi'
  | 'linux_libsecret'
  | 'linux_kwallet'
  | 'linux_basic_text'
  | 'unknown';

export interface BackupProtectionStatus {
  protected: boolean;
  databaseEncrypted: boolean;
  backupEncryption: 'sqlcipher';
  keyStorage: BackupProtectionKeyStorage;
  provider: BackupProtectionProvider;
  recoveryKeyAvailable: boolean;
}

export type BackupScheduleFrequency = 'off' | 'daily' | 'weekly';
export type BackupDestinationMode = 'managed' | 'custom';

export interface BackupScheduleStatus {
  tenantId: string;
  frequency: BackupScheduleFrequency;
  destinationMode: BackupDestinationMode;
  destinationDirectory: string;
  updatedAt: string;
  nextRunAt: string | null;
  lastAttemptAt: string | null;
  lastSuccessAt: string | null;
  lastPath: string | null;
  lastSizeBytes: number | null;
  lastError: 'snapshot_failed' | null;
  inProgress: boolean;
}

export type BackupCloudVaultErrorCode =
  | 'configuration_invalid'
  | 'configuration_missing'
  | 'secure_storage_unavailable'
  | 'cloud_vault_unavailable'
  | 'connection_failed'
  | 'upload_failed'
  | 'operation_in_progress';

export interface BackupCloudVaultStatus {
  configured: boolean;
  secureStorageAvailable: boolean;
  endpoint: string | null;
  region: string | null;
  bucket: string | null;
  prefix: string | null;
  forcePathStyle: boolean;
  accessKeyHint: string | null;
  configuredAt: string | null;
  updatedAt: string | null;
  lastAttemptAt: string | null;
  lastSuccessAt: string | null;
  lastObjectKey: string | null;
  lastError: 'connection_failed' | 'upload_failed' | null;
  inProgress: boolean;
}

export interface BackupCloudVaultConfigInput {
  endpoint: string;
  region: string;
  bucket: string;
  prefix?: string;
  forcePathStyle: boolean;
  accessKeyId: string;
  secretAccessKey: string;
}

export interface BackupCloudVaultResult {
  success: boolean;
  status?: BackupCloudVaultStatus;
  error?: BackupCloudVaultErrorCode;
}

export type BackupRestoreDrillTable =
  'products' | 'customers' | 'sales' | 'inventory_movements' | 'audit_logs';

export interface BackupRestoreDrillReport {
  outcome: 'passed';
  checkedAt: string;
  snapshotGeneratedAt: string;
  snapshotSchemaVersion: number;
  snapshotSizeBytes: number;
  currentTotal: number;
  snapshotTotal: number;
  tables: Array<{
    table: BackupRestoreDrillTable;
    currentCount: number;
    snapshotCount: number;
    delta: number;
  }>;
}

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
 * local hardware bridge for hub_client terminals. The
 * renderer fetches ESC/POS bytes from the hub via tRPC and pipes
 * them here so the Electron main process writes them to the
 * locally-attached printer / drawer. Per ADR-0008 rule 6 the bridge
 * NEVER touches operational tables.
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
 * vector 1 — tenantId is no longer a wire argument. Main
 * derives it from the registered desktopSession singleton.
 */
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
 * vector 1 — desktop session lifecycle bound to the JWT
 * access token. Renderer registers the token after login and clears
 * on logout; main validates against the embedded server.
 */
export interface SessionAPI {
  completeSetup: (input: {
    ownerName: string;
    email: string;
    password: string;
    businessName: string;
    siteName: string;
    countryCode: string;
    presetId: string;
  }) => Promise<{ ok: true; recoveryCodes?: string[] } | { ok: false; errorCode: string }>;
  ownerRecovery?: {
    status: () => Promise<{
      available: boolean;
      mode?: 'single_owner' | 'os_auth' | 'none';
      osAuthSupported?: boolean;
      osAuthEnabled?: boolean;
      passwordPolicy?: PasswordPolicy;
    }>;
    recover: (input: {
      email: string;
      newPassword: string;
    }) => Promise<{ ok: true } | { ok: false; errorCode: string; passwordPolicy?: PasswordPolicy }>;
    recoverWithOsAuth?: (input: {
      email: string;
      newPassword: string;
    }) => Promise<{ ok: true } | { ok: false; errorCode: string; passwordPolicy?: PasswordPolicy }>;
  };
  register: (accessToken: string) => Promise<{ ok: true }>;
  resume: () => Promise<{ token: string | null }>;
  clear: () => Promise<{ ok: true }>;
  localAuth?: {
    login: (input: {
      email: string;
      password: string;
    }) => Promise<HubAuthIpcResult<HubAccessGrant>>;
    refresh: () => Promise<HubAuthIpcResult<HubAccessGrant>>;
    switchStaff: (input: {
      targetUserId: string;
      pin: string;
    }) => Promise<HubAuthIpcResult<HubAccessGrant>>;
    logout: () => Promise<HubAuthIpcResult<{ ok: true }>>;
    clear: () => Promise<{ ok: true }>;
  };
  loginHub: (input: { email: string; password: string }) => Promise<HubAuthIpcResult>;
  refreshHub: () => Promise<HubAuthIpcResult>;
  switchStaffHub: (input: { targetUserId: string; pin: string }) => Promise<HubAuthIpcResult>;
  logoutHub: () => Promise<HubAuthIpcResult<{ ok: true }>>;
  requestHub: (input: HubApiRequest) => Promise<HubApiResponse>;
  openHubRealtime: (
    input: HubRealtimeInput,
    listener: (message: HubRealtimeMessage) => void
  ) => string;
  closeHubRealtime: (subscriptionId: string) => Promise<{ ok: boolean }>;
  clearHub: () => Promise<{ ok: true }>;
}

export interface HubApiRequest {
  path: string;
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  headers: Record<string, string>;
  body?: string;
}

export interface HubApiResponse {
  status: number;
  headers: Record<string, string>;
  body: string;
}

export interface HubRealtimeInput {
  collections: string;
  lastEventId?: string;
}

export type HubRealtimeMessage =
  | { kind: 'open' }
  | { kind: 'event'; event: { event: string; data: string; id?: string; retry?: number } }
  | { kind: 'closed' }
  | { kind: 'error'; message: string; status?: number };

export interface HubAccessGrant {
  token: string;
  sessionExpiresAt?: string;
}

export type HubAuthIpcResult<T = HubAccessGrant> =
  | { ok: true; data: T }
  | {
      ok: false;
      error: { message: string; errorCode?: string; trpcCode?: string; status?: number };
    };

export interface DesktopBridgeAPI extends ElectronAPI {
  sync: SyncAPI;
  session: SessionAPI;
}

declare global {
  // explicit `| undefined` on optional fields.
  interface Window {
    electron?: ElectronAPI | undefined;
    sync?: SyncAPI | undefined;
    session?: SessionAPI | undefined;
    api?: DesktopBridgeAPI | undefined;
  }
}
