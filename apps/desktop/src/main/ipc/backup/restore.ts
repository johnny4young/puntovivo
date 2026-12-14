/**
 * validated restore, cross-device rekey, and pending-staging IPC flows.
 *
 * @module main/ipc/backup/restore
 */

import { app, dialog, type OpenDialogOptions } from 'electron';
import { randomUUID } from 'node:crypto';
import { constants } from 'node:fs';
import { access, chmod, copyFile, lstat, mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { writeDeviceIdToDir } from '../../device-id-store.js';
import {
  canOpenPreMigrationBackup,
  listPreMigrationBackupsAsync,
  SchemaNewerThanAppError,
  type PreMigrationBackupEntry,
} from '@puntovivo/server/desktop-main';
import {
  assertRestorableSchema,
  assertSqliteIntegrity,
  clearAuditHeadAnchors,
  extractBackupBundle,
  isCleartextSqliteFile,
  readAuditAnchorHeadPoints,
  reanchorAuditHeadAnchors,
  rekeySqliteDatabase,
  unwrapBackupKey,
  verifyExtractedBundleAuthenticity,
  type ExtractBackupBundleResult,
} from '../../backup/backup-bundle.js';
import { t } from '../../i18n';
// read authenticated identity from the main-process singleton,
// never from renderer-supplied arguments.
import * as desktopSession from '../../session/desktopSession.js';
import type { BackupIpcDeps, DesktopDatabaseActionResult } from './contracts.js';
import { backupLog } from './runtime.js';
import {
  preserveDatabaseCopy,
  runRecoverableDatabaseRestore,
} from '../../database-restore-transaction.js';

export async function handleRestoreDatabaseBackup(
  deps: BackupIpcDeps
): Promise<DesktopDatabaseActionResult> {
  desktopSession.requireOneOfRoles(['admin']);
  const mainWindow = deps.getMainWindow();
  const openDialogOptions: OpenDialogOptions = {
    title: t('backup.restoreDialogTitle'),
    properties: ['openFile'],
    filters: [
      {
        name: t('backup.fileFilterName'),
        // Accept legacy raw `.db` AND the new ZIP bundle.
        extensions: ['zip', 'db', 'sqlite', 'sqlite3'],
      },
    ],
  };
  const { canceled, filePaths } = mainWindow
    ? await dialog.showOpenDialog(mainWindow, openDialogOptions)
    : await dialog.showOpenDialog(openDialogOptions);

  const selectedBackupPath = filePaths[0];
  if (canceled || !selectedBackupPath) {
    return {
      success: false,
      cancelled: true,
    };
  }

  // VALIDATE the bundle BEFORE the swap. The integrity
  // check + format detection happens against an extracted staging
  // copy, so a corrupted file never touches the live DB.
  const stagingDir = await mkdtemp(join(tmpdir(), 'puntovivo-restore-'));
  let keepStaging = false;
  try {
    await access(selectedBackupPath);

    const extracted = await extractBackupBundle(selectedBackupPath, stagingDir);
    const encryptionKey = await deps.resolveDatabaseEncryptionKey();

    let openedWithLocalKey = false;
    try {
      await assertSqliteIntegrity(extracted.dbPath, { encryptionKey });
      openedWithLocalKey = true;
    } catch {
      // the staged DB does not open with THIS device's
      // key. Two legitimate shapes before giving up:
      // 1. A legacy pre-encryption bundle (cleartext): verify it
      // keyless and restore as-is — the one-shot migration on
      // the next boot encrypts it under the local key.
      // 2. A bundle from a DIFFERENT device: hold the staging copy
      // and ask the renderer to prompt for the source device's
      // backup key (completed via provideRestoreKey).
      if (await isCleartextSqliteFile(extracted.dbPath)) {
        await assertSqliteIntegrity(extracted.dbPath, {});
        // Symmetry with the foreign-key path: a hand-exported
        // plaintext copy of an anchored DB would otherwise carry
        // foreign head MACs into this install and read as tampering.
        clearAuditHeadAnchors(extracted.dbPath);
        reanchorAuditHeadAnchors(extracted.dbPath, undefined, await deps.resolveAuditAnchorKey());
        backupLog.info(
          { source: selectedBackupPath },
          'restore: legacy cleartext bundle accepted; next boot will encrypt it'
        );
      } else {
        keepStaging = true;
        const token = await stashPendingRestore(stagingDir, extracted, selectedBackupPath);
        backupLog.info(
          { source: selectedBackupPath },
          'restore: bundle is encrypted with a foreign key; prompting for it'
        );
        return {
          success: false,
          cancelled: false,
          needsKey: true,
          token,
        };
      }
    }

    // Authenticity runs OUTSIDE the wrong-key try: an unexpected
    // verifier error must fail the restore loudly, never masquerade
    // as a foreign-key bundle and prompt for a key that does not
    // exist.
    let unauthenticated = false;
    if (openedWithLocalKey && encryptionKey !== undefined) {
      const authenticity = await verifyExtractedBundleAuthenticity({
        manifest: extracted.manifest,
        dbPath: extracted.dbPath,
        deviceIdPath: extracted.deviceIdPath,
        keyWrapRaw: extracted.keyWrapRaw,
        encryptionKey,
      });
      if (authenticity.status === 'failed') {
        backupLog.error(
          { source: selectedBackupPath, reason: authenticity.reason },
          'restore rejected: bundle failed authenticity verification'
        );
        return {
          success: false,
          cancelled: false,
          error: t('backup.restoreBundleTampered'),
        };
      }
      if (authenticity.status === 'legacy-unsigned') {
        unauthenticated = true;
        // Only genuine pre-authenticity bundles reach this branch.
        // Current schemas with a stripped MAC fail above.
        backupLog.warn(
          {
            source: selectedBackupPath,
            schemaVersion: extracted.manifest?.schemaVersion ?? null,
          },
          'restore: bundle carries no verifiable manifest MAC; accepted as unauthenticated'
        );
      }
    }

    await swapRestoredDatabase(deps, extracted, openedWithLocalKey ? encryptionKey : undefined);

    backupLog.info({ source: selectedBackupPath, format: extracted.format }, 'backup restored');

    return {
      success: true,
      cancelled: false,
      path: selectedBackupPath,
      ...(unauthenticated ? { unauthenticated: true } : {}),
    };
  } catch (error) {
    const message = error instanceof Error ? error.message : t('backup.restoreFailed');
    backupLog.error({ err: error, source: selectedBackupPath }, 'failed to restore backup');
    return {
      success: false,
      cancelled: false,
      error: message,
    };
  } finally {
    if (!keepStaging) {
      await rm(stagingDir, { recursive: true, force: true });
    }
  }
}

/**
 * promote a validated staging DB into the live
 * location under a server restart, preserving the bundled device
 * identity when present. Shared by the direct restore path and the
 * foreign-key completion path (provideRestoreKey).
 */
async function swapRestoredDatabase(
  deps: BackupIpcDeps,
  extracted: ExtractBackupBundleResult,
  encryptionKey: string | undefined
): Promise<void> {
  const currentEncryptionKey = await deps.resolveDatabaseEncryptionKey();
  const targetAuditAnchorPoints = readAuditAnchorHeadPoints(extracted.dbPath, encryptionKey);
  try {
    assertRestorableSchema(extracted.dbPath, {
      encryptionKey,
      migrationsFolder: deps.migrationsPath,
    });
  } catch (error) {
    if (!(error instanceof SchemaNewerThanAppError)) throw error;
    throw new Error(t('backup.restoreNewerVersion'), { cause: error });
  }
  await deps.runExclusiveBackupOperation(() =>
    deps.runWithServerRestart(
      async () => {
        await runRecoverableDatabaseRestore({
          dbPath: deps.dbPath,
          targetDatabasePath: extracted.dbPath,
          currentEncryptionKey,
          auditAnchorStatePath: deps.auditAnchorStatePath,
          targetAuditAnchorPoints,
          replaceAuditAnchorState: deps.replaceAuditAnchorState,
          log: backupLog,
        });

        // preserve the bundled device identity when present;
        // legacy raw `.db` restores keep the destination identity
        // since the bundle didn't carry one.
        if (extracted.deviceIdPath) {
          try {
            const deviceId = (await readFile(extracted.deviceIdPath, 'utf8')).trim();
            if (deviceId) {
              await writeDeviceIdToDir(app.getPath('userData'), deviceId);
            }
          } catch (err) {
            backupLog.warn(
              { err },
              'restore: failed to preserve device-id from bundle; keeping destination identity'
            );
          }
        }
      },
      { reloadWindow: true }
    )
  );
  // The restored database carries the backup status of its own day; the local schedule is current.
  await deps.backupScheduler.republishStatus();
}

/**
 * single pending cross-device restore slot. Holding ONE
 * staging at a time is deliberate: the restore flow is operator-
 * driven and modal; a new restore invocation discards any previous
 * pending staging. The token is an opaque random id the renderer
 * must echo back so a stale/duplicated prompt cannot complete
 * someone else's staging.
 */
interface PendingRestore {
  token: string;
  stagingDir: string;
  extracted: ExtractBackupBundleResult;
  sourcePath: string;
}

let pendingRestore: PendingRestore | null = null;

async function stashPendingRestore(
  stagingDir: string,
  extracted: ExtractBackupBundleResult,
  sourcePath: string
): Promise<string> {
  await clearPendingRestore();
  const token = randomUUID();
  pendingRestore = { token, stagingDir, extracted, sourcePath };
  return token;
}

export async function clearPendingRestore(): Promise<void> {
  if (!pendingRestore) return;
  const stale = pendingRestore;
  pendingRestore = null;
  await rm(stale.stagingDir, { recursive: true, force: true });
}

/**
 * complete a cross-device restore with the SOURCE
 * device's backup key. Validates the staged DB with the foreign key,
 * rekeys it IN STAGING to this device's key (every install keeps
 * exactly one key envelope — the threat model does not change), and
 * promotes it through the same swap path as a direct restore.
 *
 * A wrong key returns a retryable error WITHOUT discarding the
 * staging; an invalid token or key shape discards nothing either —
 * only a successful completion (or a new restore invocation) clears
 * the slot.
 */
export async function handleProvideRestoreKey(
  deps: BackupIpcDeps,
  token: unknown,
  keyHex: unknown
): Promise<DesktopDatabaseActionResult> {
  desktopSession.requireOneOfRoles(['admin']);

  // Snapshot the slot ONCE so every later read (shape-error token,
  // integrity check, finally guard) sees the same pending restore
  // even if the module slot is concurrently replaced.
  const pending = pendingRestore;
  if (!pending || typeof token !== 'string' || token !== pending.token) {
    return {
      success: false,
      cancelled: false,
      error: t('backup.restoreKeyNoPending'),
    };
  }
  // The operator either pastes the source install's 64-hex key OR —
  // when the bundle carries a key-wrap — types the backup passphrase.
  // Anything that is not a hex key is treated as a passphrase attempt.
  const rawInput = typeof keyHex === 'string' ? keyHex.trim() : '';
  const isHexShaped = /^[0-9a-f]{64}$/i.test(rawInput);
  let foreignKey: string;
  let keyFromWrap = false;
  if (isHexShaped) {
    foreignKey = rawInput.toLowerCase();
  } else if (rawInput.length > 0 && pending.extracted.keyWrap) {
    const unwrapped = await unwrapBackupKey(pending.extracted.keyWrap, rawInput);
    if (unwrapped === null) {
      return {
        success: false,
        cancelled: false,
        needsKey: true,
        token: pending.token,
        error: t('backup.restorePassphraseMismatch'),
      };
    }
    foreignKey = unwrapped.toLowerCase();
    keyFromWrap = true;
  } else if (rawInput.length > 0) {
    // Passphrase-shaped input against a bundle that carries no wrap:
    // say so, instead of scolding about hex shape.
    return {
      success: false,
      cancelled: false,
      needsKey: true,
      token: pending.token,
      error: t('backup.restoreNoPassphraseWrap'),
    };
  } else {
    return {
      success: false,
      cancelled: false,
      needsKey: true,
      token: pending.token,
      error: t('backup.restoreKeyInvalidShape'),
    };
  }

  let keepPending = false;
  try {
    try {
      await assertSqliteIntegrity(pending.extracted.dbPath, {
        encryptionKey: foreignKey,
      });
    } catch {
      // A hex-shaped input that fails as a raw key may actually BE the
      // passphrase (hex-charset password generators exist): try the
      // wrap before declaring a mismatch.
      if (isHexShaped && !keyFromWrap && pending.extracted.keyWrap) {
        const unwrapped = await unwrapBackupKey(pending.extracted.keyWrap, rawInput);
        if (unwrapped !== null) {
          foreignKey = unwrapped.toLowerCase();
          keyFromWrap = true;
        }
      }
      if (!keyFromWrap) {
        // Wrong key for this bundle — keep the staging, let the
        // operator retry with a corrected key.
        keepPending = true;
        return {
          success: false,
          cancelled: false,
          needsKey: true,
          token: pending.token,
          error: t('backup.restoreKeyMismatch'),
        };
      }
      try {
        await assertSqliteIntegrity(pending.extracted.dbPath, {
          encryptionKey: foreignKey,
        });
      } catch {
        // The passphrase authenticated (GCM verified the wrap) yet the
        // unwrapped key does not open the DB: the payload was swapped
        // or the wrap was repacked. That is tampering, not user error.
        backupLog.error(
          { source: pending.sourcePath },
          'cross-device restore rejected: wrapped key does not open the bundle database'
        );
        return {
          success: false,
          cancelled: false,
          error: t('backup.restoreBundleTampered'),
        };
      }
    }

    // The key opens the bundle: now the manifest MAC must ALSO hold
    // under it. A failure here is not a wrong key — it is an altered
    // or repackaged bundle, and the staging is discarded.
    const authenticity = await verifyExtractedBundleAuthenticity({
      manifest: pending.extracted.manifest,
      dbPath: pending.extracted.dbPath,
      deviceIdPath: pending.extracted.deviceIdPath,
      keyWrapRaw: pending.extracted.keyWrapRaw,
      encryptionKey: foreignKey,
    });
    if (authenticity.status === 'failed') {
      backupLog.error(
        { source: pending.sourcePath, reason: authenticity.reason },
        'cross-device restore rejected: bundle failed authenticity verification'
      );
      return {
        success: false,
        cancelled: false,
        error: t('backup.restoreBundleTampered'),
      };
    }
    const unauthenticated = authenticity.status === 'legacy-unsigned';
    if (unauthenticated) {
      backupLog.warn(
        {
          source: pending.sourcePath,
          schemaVersion: pending.extracted.manifest?.schemaVersion ?? null,
        },
        'restore: bundle carries no verifiable manifest MAC; accepted as unauthenticated'
      );
    }

    const localKey = await deps.resolveDatabaseEncryptionKey();
    rekeySqliteDatabase(pending.extracted.dbPath, {
      fromKey: foreignKey,
      toKey: localKey,
    });
    // The source install's audit head MACs cannot verify under this
    // install's anchor secret. Replace them under the destination
    // secret while the staged database is still offline; a null head
    // is intentionally never tolerated by the live writer.
    clearAuditHeadAnchors(pending.extracted.dbPath, localKey);
    reanchorAuditHeadAnchors(
      pending.extracted.dbPath,
      localKey,
      await deps.resolveAuditAnchorKey()
    );
    await assertSqliteIntegrity(pending.extracted.dbPath, {
      encryptionKey: localKey,
    });

    await swapRestoredDatabase(deps, pending.extracted, localKey);
    backupLog.info(
      { source: pending.sourcePath },
      'cross-device backup restored and rekeyed to the local key'
    );
    return {
      success: true,
      cancelled: false,
      path: pending.sourcePath,
      ...(unauthenticated ? { unauthenticated: true } : {}),
    };
  } catch (error) {
    const message = error instanceof Error ? error.message : t('backup.restoreFailed');
    backupLog.error(
      { err: error, source: pending.sourcePath },
      'failed to complete cross-device restore'
    );
    return { success: false, cancelled: false, error: message };
  } finally {
    // Success or hard failure drops the staging; the wrong-key retry
    // path (keepPending) and the pre-try bad-shape return keep it.
    if (!keepPending && pendingRestore === pending) {
      await clearPendingRestore();
    }
  }
}

export interface PreMigrationBackupSummary {
  filename: string;
  sizeBytes: number;
  createdAt: string;
  /** Version whose upgrade the copy precedes, not the version that wrote its data. */
  appVersion: string | null;
  /** False when the copy does not open with this install's key, e.g. after a key rotation. */
  restorable: boolean;
}

export async function handleListPreMigrationBackups(
  deps: Pick<BackupIpcDeps, 'dbPath' | 'resolveDatabaseEncryptionKey'>
): Promise<{ success: boolean; backups: PreMigrationBackupSummary[]; error?: string }> {
  desktopSession.requireOneOfRoles(['admin']);
  try {
    const entries = await listPreMigrationBackupsAsync(deps.dbPath);
    const encryptionKey = await deps.resolveDatabaseEncryptionKey();
    return {
      success: true,
      backups: entries.map(entry => ({
        filename: entry.filename,
        sizeBytes: entry.sizeBytes,
        createdAt: entry.createdAt,
        appVersion: entry.appVersion,
        restorable: canOpenPreMigrationBackup(entry.path, encryptionKey),
      })),
    };
  } catch (error) {
    const message = error instanceof Error ? error.message : t('backup.restoreFailed');
    backupLog.error({ err: error }, 'failed to list pre-migration backups');
    return { success: false, backups: [], error: message };
  }
}

async function stagePreMigrationBackupFile(
  sourcePath: string,
  stagingDir: string,
  resolveEncryptionKey: () => Promise<string>
): Promise<{ stagedDbPath: string; encryptionKey: string }> {
  const sourceStat = await lstat(sourcePath);
  if (sourceStat.isSymbolicLink() || !sourceStat.isFile()) {
    throw new Error('Pre-migration backup must be a regular local file');
  }
  const stagedDbPath = join(stagingDir, 'puntovivo.db');
  await copyFile(sourcePath, stagedDbPath, constants.COPYFILE_EXCL);
  await chmod(stagedDbPath, 0o600);

  // Desktop pre-migration backups are always SQLCipher-encrypted with this install's key.
  // Never accept or re-anchor a planted cleartext file.
  const encryptionKey = await resolveEncryptionKey();
  await assertSqliteIntegrity(stagedDbPath, { encryptionKey });
  return { stagedDbPath, encryptionKey };
}

/**
 * Restore an automatic pre-migration backup chosen by its enumerated filename.
 * Rejects any filename not present in the device's `pre-migration/` listing so
 * the renderer can never request an arbitrary filesystem path.
 */
export async function handleRestorePreMigrationBackup(
  deps: BackupIpcDeps,
  filename: unknown
): Promise<DesktopDatabaseActionResult> {
  desktopSession.requireOneOfRoles(['admin']);
  if (typeof filename !== 'string' || filename.trim().length === 0) {
    return {
      success: false,
      cancelled: false,
      error: t('backup.preMigrationNotFound'),
    };
  }

  const entry: PreMigrationBackupEntry | undefined = (
    await listPreMigrationBackupsAsync(deps.dbPath)
  ).find(item => item.filename === filename);
  if (!entry) {
    return {
      success: false,
      cancelled: false,
      error: t('backup.preMigrationNotFound'),
    };
  }

  const stagingDir = await mkdtemp(join(tmpdir(), 'puntovivo-restore-premig-'));
  try {
    const { stagedDbPath, encryptionKey } = await stagePreMigrationBackupFile(
      entry.path,
      stagingDir,
      deps.resolveDatabaseEncryptionKey
    );
    await swapRestoredDatabase(deps, { dbPath: stagedDbPath, format: 'sqlite' }, encryptionKey);
    backupLog.info({ filename: entry.filename }, 'pre-migration backup restored');
    return {
      success: true,
      cancelled: false,
      path: entry.path,
    };
  } catch (error) {
    const message = error instanceof Error ? error.message : t('backup.restoreFailed');
    backupLog.error(
      { err: error, filename: entry.filename },
      'failed to restore pre-migration backup'
    );
    return {
      success: false,
      cancelled: false,
      error: message,
    };
  } finally {
    await rm(stagingDir, { recursive: true, force: true });
  }
}

/**
 * Find the newest pre-migration backup that opens under this install's SQLCipher
 * key AND whose schema is compatible with `migrationsPath`.
 */
export async function findCompatibleOfflinePreMigrationBackup(options: {
  dbPath: string;
  migrationsPath: string;
  resolveDatabaseEncryptionKey: () => Promise<string>;
}): Promise<PreMigrationBackupEntry | null> {
  const candidates = await listPreMigrationBackupsAsync(options.dbPath);
  for (const entry of candidates) {
    const stagingDir = await mkdtemp(join(tmpdir(), 'puntovivo-restore-probe-'));
    try {
      const { stagedDbPath, encryptionKey } = await stagePreMigrationBackupFile(
        entry.path,
        stagingDir,
        options.resolveDatabaseEncryptionKey
      );
      assertRestorableSchema(stagedDbPath, {
        encryptionKey,
        migrationsFolder: options.migrationsPath,
      });
      return entry;
    } catch {
      // Incompatible schema or corrupt candidate — check older backups.
    } finally {
      await rm(stagingDir, { recursive: true, force: true });
    }
  }
  return null;
}

/**
 * Offline recovery path used during desktop boot when the embedded server
 * refused to start because the database schema is newer than this app build.
 * Preserves a safety copy of the replaced newer database before swapping.
 */
export async function restorePreMigrationBackupOffline(options: {
  backupPath: string;
  dbPath: string;
  migrationsPath: string;
  auditAnchorStatePath: string;
  resolveDatabaseEncryptionKey: () => Promise<string>;
  replaceAuditAnchorState: BackupIpcDeps['replaceAuditAnchorState'];
}): Promise<{ preservedNewerDbPath: string }> {
  const stagingDir = await mkdtemp(join(tmpdir(), 'puntovivo-restore-downgrade-'));
  try {
    const { stagedDbPath, encryptionKey } = await stagePreMigrationBackupFile(
      options.backupPath,
      stagingDir,
      options.resolveDatabaseEncryptionKey
    );
    const targetAuditAnchorPoints = readAuditAnchorHeadPoints(stagedDbPath, encryptionKey);
    assertRestorableSchema(stagedDbPath, {
      encryptionKey,
      migrationsFolder: options.migrationsPath,
    });

    // The safety copy is the only way back to post-upgrade records, so no copy means no restore.
    const stamp = new Date().toISOString().replace(/[:.]/g, '-');
    const preservedNewerDbPath = await preserveDatabaseCopy({
      dbPath: options.dbPath,
      encryptionKey,
      destination: `${options.dbPath}.before-downgrade-restore-${stamp}.db`,
    });

    await runRecoverableDatabaseRestore({
      dbPath: options.dbPath,
      targetDatabasePath: stagedDbPath,
      currentEncryptionKey: encryptionKey,
      auditAnchorStatePath: options.auditAnchorStatePath,
      targetAuditAnchorPoints,
      replaceAuditAnchorState: options.replaceAuditAnchorState,
      log: backupLog,
    });
    backupLog.info(
      { backupPath: options.backupPath, preservedNewerDbPath },
      'offline downgrade recovery restored backup'
    );
    return { preservedNewerDbPath };
  } finally {
    await rm(stagingDir, { recursive: true, force: true });
  }
}

/**
 * discard the pending cross-device restore staging the
 * moment the operator dismisses the key prompt, instead of leaving
 * the staged copy in the tmpdir until the next restore attempt, the
 * app quit, or the startup sweep collects it. Admin-gated BEFORE the
 * token is even looked at (same hardening order as the sibling
 * handlers); a stale or foreign token is a silent no-op so a
 * duplicated prompt cannot discard a newer staging.
 */
export async function handleCancelRestoreStaging(token: unknown): Promise<{ success: boolean }> {
  desktopSession.requireOneOfRoles(['admin']);
  const pending = pendingRestore;
  if (!pending || typeof token !== 'string' || token !== pending.token) {
    return { success: false };
  }
  await clearPendingRestore();
  backupLog.info(
    { source: pending.sourcePath },
    'pending cross-device restore discarded by the operator'
  );
  return { success: true };
}
