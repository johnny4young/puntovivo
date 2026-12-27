/**
 * The only way main-thread code reaches the embedded server.
 *
 * Every argument and result is structured-clone safe so the same contract can
 * cross a worker boundary. Code that runs next to the server implements it in
 * `operations.ts`; main receives a handle from `server-lifecycle.ts`.
 */

import type { BackupRestoreDrillCounts } from '../backup/backup-bundle/inspection.ts';
import { BACKUP_STATUS_SETTING_KEY } from '../backup/status-publisher.ts';

/** The routes main may inject; the server side refuses any other. */
export const MAIN_INJECT_PATHS = [
  '/api/trpc/auth.login',
  '/api/trpc/auth.refresh',
  '/api/trpc/auth.switchStaff',
  '/api/trpc/auth.logout',
  '/api/trpc/auth.completeSetup',
  '/api/trpc/health.check',
] as const;

/** The only app_settings rows main reads and writes. */
export const MAIN_APP_SETTING_KEYS = [
  BACKUP_STATUS_SETTING_KEY,
  'receipt_print_settings',
  'theme_preference',
  'tray_settings',
] as const;

export type MainAppSettingKey = (typeof MAIN_APP_SETTING_KEYS)[number];

/** A fixed in-process HTTP request; main never gets a general network proxy. */
export interface InjectRequest {
  method: 'GET' | 'POST';
  url: string;
  headers: Record<string, string>;
  payload?: string | Record<string, unknown>;
  cookies?: Record<string, string>;
  remoteAddress?: string;
}

/** Status, headers and the raw body text of an injected request. */
export interface InjectResponse {
  statusCode: number;
  headers: Record<string, string | string[]>;
  body: string;
}

/** Audit events that main records itself; the server validates the list. */
export const MAIN_RECORDED_AUDIT_ACTIONS = [
  'backup.restore_drill',
  'backup.encryption_key_reveal',
  'security.db_key_rotation',
] as const;

export type MainRecordedAuditAction = (typeof MAIN_RECORDED_AUDIT_ACTIONS)[number];

export const MAIN_RECORDED_AUDIT_RESOURCE_TYPES = ['backup_snapshot', 'backup_key'] as const;

export type MainRecordedAuditResourceType = (typeof MAIN_RECORDED_AUDIT_RESOURCE_TYPES)[number];

/** The resource each main-recorded action is about. */
export const MAIN_RECORDED_AUDIT_RESOURCE: Record<
  MainRecordedAuditAction,
  MainRecordedAuditResourceType
> = {
  'backup.restore_drill': 'backup_snapshot',
  'backup.encryption_key_reveal': 'backup_key',
  'security.db_key_rotation': 'backup_key',
};

/** One audit row written in its own transaction, so the hash chain stays atomic. */
export interface MainAuditEvent {
  tenantId: string;
  actorId: string;
  action: MainRecordedAuditAction;
  resourceType: MainRecordedAuditResourceType;
  resourceId: string;
  metadata: Record<string, unknown>;
}

/** Identity of a verified access token, as the desktop session stores it. */
export interface VerifiedAccessToken {
  userId: string;
  tenantId: string;
  email: string;
  role: string;
  sessionVersion: number;
}

/** Only a stable error code (plus optional password policy) ever reaches the renderer. */
export type OwnerRecoveryResult =
  | { ok: true }
  | { ok: false; errorCode: string; passwordPolicy?: OwnerRecoveryPasswordPolicy };

/** Local-CLI emergency recovery code result (main-only, never exposed via IPC). */
export type EmergencyRecoveryResult =
  | { ok: true; code: string; email: string; expiresAt: string; ttlMinutes: number }
  | { ok: false; error: string };

/** Structural copy of tenant PasswordPolicy returned with local owner recovery status. */
export interface OwnerRecoveryPasswordPolicy {
  minLength: number;
  requireUppercase: boolean;
  requireLowercase: boolean;
  requireNumber: boolean;
  requireSpecialChar: boolean;
  expirationDays: number | null;
}

export type OwnerRecoveryMode = 'single_owner' | 'os_auth' | 'none';

export interface OwnerRecoveryStatus {
  available: boolean;
  mode?: OwnerRecoveryMode;
  osAuthSupported?: boolean;
  osAuthEnabled?: boolean;
  passwordPolicy?: OwnerRecoveryPasswordPolicy;
}

export type OsAuthRecoveryServerStatus =
  | { enabled: false }
  | { enabled: true; passwordPolicy: OwnerRecoveryPasswordPolicy };

/** Pending sync work and conflicts for the desktop status badge. */
export interface DesktopSyncStatusResult {
  isOnline: boolean;
  lastSync: string | null;
  pendingItems: number;
  conflicts: number;
}

/** Outcome of one time-bounded pass over the local sync queue. */
export interface DesktopSyncTriggerResult extends DesktopSyncStatusResult {
  success: boolean;
  synced: number;
  errors: string[];
  /** Healthy rows are still pending, so another pass will make progress. */
  hasMore: boolean;
}

/** Every operation main may ask of the server. */
export interface EmbeddedServerOperations {
  inject(request: InjectRequest): Promise<InjectResponse>;
  verifyAccessToken(token: string): Promise<VerifiedAccessToken | null>;
  /** Launcher-only first-run capability; null once an owner exists. */
  getSetupToken(): Promise<string | null>;
  getOwnerRecoveryStatus(): Promise<OwnerRecoveryStatus>;
  recoverOwner(input: unknown): Promise<OwnerRecoveryResult>;
  getOsAuthRecoveryStatus(): Promise<OsAuthRecoveryServerStatus>;
  recoverOwnerViaOsAuth(input: unknown): Promise<OwnerRecoveryResult>;
  issueEmergencyRecoveryCode(email: string): Promise<EmergencyRecoveryResult>;
  recordAudit(event: MainAuditEvent): Promise<void>;
  readAppSetting(key: MainAppSettingKey): Promise<unknown>;
  writeAppSetting(key: MainAppSettingKey, value: unknown): Promise<void>;
  getSyncStatus(tenantId: string): Promise<DesktopSyncStatusResult>;
  triggerSync(tenantId: string): Promise<DesktopSyncTriggerResult>;
  /** Live row counts of the restore-drill tables for one tenant. */
  readRestoreDrillCounts(tenantId: string): Promise<BackupRestoreDrillCounts>;
}

/** Every operation main may call; the worker refuses anything else. */
export const EMBEDDED_SERVER_OPERATIONS = [
  'inject',
  'verifyAccessToken',
  'getSetupToken',
  'getOwnerRecoveryStatus',
  'recoverOwner',
  'getOsAuthRecoveryStatus',
  'recoverOwnerViaOsAuth',
  'issueEmergencyRecoveryCode',
  'recordAudit',
  'readAppSetting',
  'writeAppSetting',
  'getSyncStatus',
  'triggerSync',
  'readRestoreDrillCounts',
] as const satisfies readonly (keyof EmbeddedServerOperations)[];

/** What the server worker serves: the host contract plus its own housekeeping. */
export interface ServerWorkerOperations extends EmbeddedServerOperations {
  /** Honoured only when the app runs under E2E or soak; see server-worker.ts. */
  testCrash(): Promise<void>;
  /** Same gate as testCrash: allocates until the heap limit ends the thread. */
  testOutOfMemory(): Promise<void>;
}

export const SERVER_WORKER_OPERATIONS = [
  ...EMBEDDED_SERVER_OPERATIONS,
  'testCrash',
  'testOutOfMemory',
] as const satisfies readonly (keyof ServerWorkerOperations)[];

/** What a started worker reports back. */
export interface ServerWorkerInfo {
  url: string;
}

/** The worker's start payload: what it needs to open the database and listen. */
export interface WorkerStartOptions {
  serverOptions: Record<string, unknown>;
  /** Present when the install has a durable anchor store (sealed key). */
  auditAnchorStore?: { dataDir: string; platform: NodeJS.Platform };
  /** False for local CLI runs: no network listener and no background workers. */
  listen?: boolean;
}

/** A started server as main sees it. */
export interface EmbeddedServerHost extends EmbeddedServerOperations {
  readonly url: string;
  close(): Promise<void>;
  /** Present only in E2E and soak runs: makes the worker throw an uncaught error. */
  simulateCrash?: () => void;
  simulateOutOfMemory?: () => void;
}
