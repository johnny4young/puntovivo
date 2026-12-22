/**
 * Electron database-path and SQLCipher bootstrap.
 *
 * Keeps every key-source and first-boot migration invariant together while
 * delaying path resolution until after index.ts pins the application name.
 */

import type { App, SafeStorage } from 'electron';
import { existsSync, statSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { listPreMigrationBackupsAsync } from '@puntovivo/server/desktop-main';
import { join } from 'node:path';
import type { PuntovivoLogger } from '@puntovivo/server';
import type { AuditAnchorStore } from '@puntovivo/server/audit-anchor';
import type { AuditAnchorPoint } from '@puntovivo/server/audit-anchor';
import {
  resolveBackupProtectionStatus,
  type BackupProtectionStatus,
  type SafeStorageBackend,
} from './backup-protection.ts';
import {
  AUDIT_ANCHOR_KEY_FILE,
  DB_KEY_FILE,
  getDbKeyDir,
  getDbKeyEnvelopePath,
  getOrCreateDbKey,
} from './db-key-store.ts';
import {
  getDbKeyRotationStagingPath,
  resolvePendingDbKeyRotation,
  rotateDbKeyNow,
} from './db-key-rotation.ts';
import { migrateCleartextDatabase } from './db-migrate-encryption.ts';
import {
  createSafeStorageAuditAnchorStore,
  getAuditAnchorStatePath,
  type DesktopAuditAnchorStore,
} from './audit-anchor-store.ts';
import { recoverInterruptedDatabaseRestore } from './database-restore-transaction.ts';

export interface DbKeyRotationStatus {
  /** False for env-key installs (dev shared DB, E2E) that cannot rotate an envelope. */
  supported: boolean;
  /** A staged rotation is waiting for boot-time resolution. */
  pending: boolean;
  /** Last write of the canonical envelope (first boot OR last rotation). */
  envelopeUpdatedAt: string | null;
}

export interface EncryptionSetup {
  dbPath: string;
  auditAnchorStatePath: string;
  devSharedDbPath: string | undefined;
  migrationsPath: string;
  resolveDatabaseEncryptionKey: () => Promise<string>;
  prepareDatabaseEncryption: () => Promise<string>;
  /**
   * Per-install audit-chain anchor secret. Deliberately NOT the
   * SQLCipher key: the DB key rotates, the anchor secret does not,
   * so rotating never invalidates stored audit head MACs.
   */
  resolveAuditAnchorKey: () => Promise<string>;
  /** Durable freshness state; unavailable only to shared env-key dev/E2E installs. */
  resolveAuditAnchorStore: () => Promise<AuditAnchorStore | undefined>;
  /** Where the server worker opens that state, after any legacy conversion. */
  resolveAuditAnchorStoreLocation: () => Promise<
    { dataDir: string; platform: NodeJS.Platform } | undefined
  >;
  replaceAuditAnchorState: (
    points: ReadonlyArray<{ tenantId: string } & AuditAnchorPoint>
  ) => Promise<void>;
  getBackupProtectionStatus: () => BackupProtectionStatus;
  /** Offline key rotation; the caller stops the embedded server around it. */
  rotateDatabaseKey: () => Promise<void>;
  getKeyRotationStatus: () => DbKeyRotationStatus;
}

interface EncryptionSetupDeps {
  app: Pick<App, 'isPackaged' | 'getPath' | 'getAppPath'>;
  safeStorage: SafeStorage;
  log: PuntovivoLogger;
  env?: NodeJS.ProcessEnv;
  cwd?: string;
  resourcesPath?: string;
  platform?: NodeJS.Platform;
  /** Resolves once the OS key that seals new envelopes is on disk (see os-key-gate.ts). */
  waitForOsKey?: () => Promise<void>;
  /** Explicit override for unit tests executed outside Vite builds. */
  e2eBuildEnabled?: boolean;
}

function resolveDevMigrationsPath(app: EncryptionSetupDeps['app'], cwd: string): string {
  const candidates = [
    join(app.getAppPath(), 'migrations'),
    join(
      app.getAppPath(),
      '..',
      '..',
      '..',
      '..',
      'packages',
      'server',
      'dist',
      'db',
      'migrations'
    ),
    join(app.getAppPath(), '..', '..', 'packages', 'server', 'dist', 'db', 'migrations'),
    join(cwd, 'packages', 'server', 'dist', 'db', 'migrations'),
  ];

  return (
    candidates.find(candidate => existsSync(join(candidate, 'meta', '_journal.json'))) ??
    candidates[0]!
  );
}

export function createEncryptionSetup({
  app,
  safeStorage,
  log,
  env = process.env,
  cwd = process.cwd(),
  resourcesPath = process.resourcesPath,
  platform = process.platform,
  waitForOsKey = () => Promise.resolve(),
  e2eBuildEnabled,
}: EncryptionSetupDeps): EncryptionSetup {
  // development may opt into the shared encrypted DB; packaged builds always
  // resolve under userData regardless of inherited shell variables.
  const devSharedDbPath = !app.isPackaged && env.DATABASE_URL ? env.DATABASE_URL : undefined;
  const dbPath = devSharedDbPath ?? join(app.getPath('userData'), 'data', 'local.db');
  const auditAnchorStatePath = getAuditAnchorStatePath(getDbKeyDir(dbPath));
  // Packaged Drizzle resources versus the Rolldown development-bundle path.
  const migrationsPath = app.isPackaged
    ? join(resourcesPath, 'migrations')
    : resolveDevMigrationsPath(app, cwd);
  let cachedEncryptionKey: string | null = null;
  let keySource: 'environment' | 'safe_storage' | null = null;
  let prepared = false;

  function resolveTestOrDevDatabaseEncryptionKey(): string | undefined {
    const e2eBuild =
      typeof __PUNTOVIVO_E2E_BUILD__ === 'boolean'
        ? __PUNTOVIVO_E2E_BUILD__
        : (e2eBuildEnabled ?? false);
    const isE2e = env.PUNTOVIVO_E2E === '1';
    if (app.isPackaged) {
      if (!e2eBuild || !isE2e) return undefined;
    } else if (!isE2e && !devSharedDbPath) {
      return undefined;
    }

    const key = env.PUNTOVIVO_DB_KEY;
    if (key === undefined) {
      if (devSharedDbPath) {
        throw new Error(
          'Shared dev DB (DATABASE_URL) requires PUNTOVIVO_DB_KEY (64-character hex). ' +
            'pnpm dev:desktop injects both via the dev-launcher; set them together when ' +
            'launching electron-forge directly.'
        );
      }
      if (app.isPackaged && e2eBuild && isE2e) {
        throw new Error('Packaged Electron E2E requires an ephemeral PUNTOVIVO_DB_KEY');
      }
      return undefined;
    }
    if (!/^[0-9a-f]{64}$/i.test(key)) {
      throw new Error('PUNTOVIVO_DB_KEY must be a 64-character hex string in Electron test/dev');
    }
    return key;
  }

  async function getOrCreateSealedKey(fileName: string): Promise<string> {
    const dataDir = getDbKeyDir(dbPath);
    if (!existsSync(join(dataDir, fileName))) await waitForOsKey();
    return getOrCreateDbKey(dataDir, safeStorage, { platform, fileName });
  }

  async function resolveDatabaseEncryptionKey(): Promise<string> {
    if (cachedEncryptionKey) return cachedEncryptionKey;
    const testOrDevKey = resolveTestOrDevDatabaseEncryptionKey();
    if (testOrDevKey) {
      cachedEncryptionKey = testOrDevKey;
      keySource = 'environment';
    } else {
      // A crash-interrupted key rotation must converge BEFORE the
      // canonical envelope is read, or the recovered key could open
      // nothing.
      await resolvePendingDbKeyRotation({ dbPath, safeStorage, log });
      cachedEncryptionKey = await getOrCreateSealedKey(DB_KEY_FILE);
      keySource = 'safe_storage';
    }
    return cachedEncryptionKey;
  }

  let cachedAnchorKey: string | null = null;

  async function resolveAuditAnchorKey(): Promise<string> {
    if (cachedAnchorKey) return cachedAnchorKey;
    // Ensure keySource is resolved first so env-key installs (dev
    // shared DB, E2E) reuse the stable env key instead of minting an
    // envelope next to a database they do not own.
    const encryptionKey = await resolveDatabaseEncryptionKey();
    if (keySource === 'environment') {
      cachedAnchorKey = encryptionKey;
    } else {
      cachedAnchorKey = await getOrCreateSealedKey(AUDIT_ANCHOR_KEY_FILE);
    }
    return cachedAnchorKey;
  }

  let cachedAnchorStore: Promise<DesktopAuditAnchorStore> | null = null;

  async function resolveAuditAnchorStore(): Promise<DesktopAuditAnchorStore | undefined> {
    const anchorSecret = await resolveAuditAnchorKey();
    if (keySource !== 'safe_storage') return undefined;
    if (!cachedAnchorStore) {
      const created = createSafeStorageAuditAnchorStore({
        dataDir: getDbKeyDir(dbPath),
        safeStorage,
        anchorSecret,
        platform,
      });
      // A failed creation must not stick for the rest of the process.
      created.catch(() => {
        if (cachedAnchorStore === created) cachedAnchorStore = null;
      });
      cachedAnchorStore = created;
    }
    return cachedAnchorStore;
  }

  async function resolveAuditAnchorStoreLocation(): Promise<
    { dataDir: string; platform: NodeJS.Platform } | undefined
  > {
    // Creating the main-side store runs the one-time safeStorage conversion.
    return (await resolveAuditAnchorStore())
      ? { dataDir: getDbKeyDir(dbPath), platform }
      : undefined;
  }

  async function replaceAuditAnchorState(
    points: ReadonlyArray<{ tenantId: string } & AuditAnchorPoint>
  ): Promise<void> {
    (await resolveAuditAnchorStore())?.replaceAll(points);
  }

  async function rotateDatabaseKey(): Promise<void> {
    const currentKey = await resolveDatabaseEncryptionKey();
    if (keySource !== 'safe_storage') {
      // Env-key installs (dev shared DB, E2E) have no envelope to
      // rotate; the closed code keeps diagnostics out of the renderer.
      throw new Error('DB_KEY_ROTATION_UNSUPPORTED');
    }
    const newKey = await rotateDbKeyNow({
      dbPath,
      safeStorage,
      currentKey,
      log,
      platform,
    });
    cachedEncryptionKey = newKey;
    for (const stale of await listPreMigrationBackupsAsync(dbPath)) {
      try {
        await rm(stale.path, { force: true });
      } catch (err) {
        log.warn(
          { err, path: stale.path },
          'failed to remove pre-migration backup encrypted under retired key'
        );
      }
    }
  }

  function getKeyRotationStatus(): DbKeyRotationStatus {
    const supported = keySource === 'safe_storage';
    let envelopeUpdatedAt: string | null = null;
    if (supported) {
      try {
        envelopeUpdatedAt = statSync(getDbKeyEnvelopePath(getDbKeyDir(dbPath))).mtime.toISOString();
      } catch {
        envelopeUpdatedAt = null;
      }
    }
    return {
      supported,
      pending: existsSync(getDbKeyRotationStagingPath(getDbKeyDir(dbPath))),
      envelopeUpdatedAt,
    };
  }

  async function prepareDatabaseEncryption(): Promise<string> {
    // A restore interrupted after replacing either the DB or its external
    // freshness anchor must converge before a key, migration or server reader
    // can observe the mismatched pair.
    await recoverInterruptedDatabaseRestore({ dbPath, auditAnchorStatePath, log });
    const encryptionKey = await resolveDatabaseEncryptionKey();
    // one-shot cleartext migration before createServer opens the DB.
    await migrateCleartextDatabase({
      dbPath,
      encryptionKey,
      skipReason: devSharedDbPath
        ? 'dev-shared DATABASE_URL database (already encrypted with the dev key)'
        : undefined,
      log,
    });
    prepared = true;
    return encryptionKey;
  }

  function getBackupProtectionStatus(): BackupProtectionStatus {
    let safeStorageBackend: SafeStorageBackend | undefined;
    if (platform === 'linux' && keySource === 'safe_storage') {
      try {
        safeStorageBackend = safeStorage.getSelectedStorageBackend();
      } catch {
        safeStorageBackend = 'unknown';
      }
    }

    return resolveBackupProtectionStatus({
      prepared,
      keySource,
      platform,
      safeStorageBackend,
    });
  }

  return {
    dbPath,
    auditAnchorStatePath,
    devSharedDbPath,
    migrationsPath,
    resolveDatabaseEncryptionKey,
    prepareDatabaseEncryption,
    resolveAuditAnchorKey,
    resolveAuditAnchorStore,
    resolveAuditAnchorStoreLocation,
    replaceAuditAnchorState,
    getBackupProtectionStatus,
    rotateDatabaseKey,
    getKeyRotationStatus,
  };
}
