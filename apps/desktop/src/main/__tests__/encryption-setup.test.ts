import { afterEach, beforeEach, describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import { existsSync } from 'node:fs';
import { copyFile, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { App, SafeStorage } from 'electron';
import type { PuntovivoLogger } from '@puntovivo/server';
import Database from 'better-sqlite3';
import { createEncryptionSetup } from '../encryption-setup.ts';
import { getDatabaseRestoreTransactionPaths } from '../database-restore-transaction.ts';
import { sealForTest, unsealForTest } from './helpers/safe-storage.ts';

const KEY = 'ab'.repeat(32);
const silentLog = {
  info() {},
  warn() {},
  error() {},
  debug() {},
  trace() {},
  fatal() {},
  child() {
    return this;
  },
} as unknown as PuntovivoLogger;

function makeApp(dataDir: string, isPackaged: boolean) {
  return {
    isPackaged,
    getPath: () => dataDir,
    getAppPath: () => dataDir,
  } as Pick<App, 'isPackaged' | 'getPath' | 'getAppPath'>;
}

function makeSafeStorage(): SafeStorage {
  const syncApiRemoved = () => {
    throw new Error('the synchronous safeStorage API must not be used');
  };
  return {
    isEncryptionAvailable: syncApiRemoved,
    isAsyncEncryptionAvailable: () => Promise.resolve(true),
    encryptString: syncApiRemoved,
    encryptStringAsync: plain => Promise.resolve(sealForTest(plain, 'darwin')),
    decryptString: syncApiRemoved,
    decryptStringAsync: sealed =>
      Promise.resolve({
        result: unsealForTest(sealed),
        shouldReEncrypt: false,
      }),
    getSelectedStorageBackend: () => 'unknown',
    setUsePlainTextEncryption: () => {},
  };
}

describe('createEncryptionSetup backup protection status', () => {
  let dir: string;

  beforeEach(async () => {
    dir = await mkdtemp(join(tmpdir(), 'puntovivo-encryption-setup-'));
  });

  afterEach(async () => {
    await rm(dir, { recursive: true, force: true });
  });

  it('does not attest encryption until preparation completes', async () => {
    const setup = createEncryptionSetup({
      app: makeApp(dir, false),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: {
        DATABASE_URL: join(dir, 'shared.db'),
        PUNTOVIVO_DB_KEY: KEY,
      },
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
    });

    assert.equal(setup.getBackupProtectionStatus().databaseEncrypted, false);
    await setup.prepareDatabaseEncryption();
    assert.deepEqual(setup.getBackupProtectionStatus(), {
      protected: false,
      databaseEncrypted: true,
      backupEncryption: 'sqlcipher',
      keyStorage: 'environment',
      provider: 'environment',
      recoveryKeyAvailable: true,
    });
  });

  it('attests packaged macOS keychain custody without returning the key', async () => {
    const setup = createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: {},
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
    });

    await setup.prepareDatabaseEncryption();
    const status = setup.getBackupProtectionStatus();
    assert.equal(status.protected, true);
    assert.equal(status.provider, 'macos_keychain');
    assert.equal((status as unknown as Record<string, unknown>).key, undefined);
  });

  it('retries a failed audit anchor store and reuses a created one', async () => {
    const safeStorage = makeSafeStorage();
    const setup = createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage,
      log: silentLog,
      env: {},
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
    });
    await setup.resolveAuditAnchorKey();

    safeStorage.isAsyncEncryptionAvailable = () => Promise.resolve(false);
    await assert.rejects(setup.resolveAuditAnchorStore(), /OS keychain is unavailable/);

    safeStorage.isAsyncEncryptionAvailable = () => Promise.resolve(true);
    const store = await setup.resolveAuditAnchorStore();
    assert.ok(store);
    assert.equal(await setup.resolveAuditAnchorStore(), store);
  });

  it('uses an ephemeral environment key only for packaged E2E', async () => {
    const setup = createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage: {
        ...makeSafeStorage(),
        isAsyncEncryptionAvailable: () => {
          throw new Error('packaged E2E must not access safeStorage');
        },
        encryptStringAsync: () => {
          throw new Error('packaged E2E must not access safeStorage');
        },
        decryptStringAsync: () => {
          throw new Error('packaged E2E must not access safeStorage');
        },
      },
      log: silentLog,
      env: {
        PUNTOVIVO_E2E: '1',
        PUNTOVIVO_DB_KEY: KEY,
      },
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
      e2eBuildEnabled: true,
    });

    await setup.prepareDatabaseEncryption();
    assert.deepEqual(setup.getBackupProtectionStatus(), {
      protected: false,
      databaseEncrypted: true,
      backupEncryption: 'sqlcipher',
      keyStorage: 'environment',
      provider: 'environment',
      recoveryKeyAvailable: true,
    });
  });

  it('rejects packaged E2E without an explicit ephemeral key', async () => {
    const setup = createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: { PUNTOVIVO_E2E: '1' },
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
      e2eBuildEnabled: true,
    });

    await assert.rejects(
      setup.prepareDatabaseEncryption(),
      /Packaged Electron E2E requires an ephemeral PUNTOVIVO_DB_KEY/
    );
  });

  it('recovers an interrupted DB and audit-anchor restore before boot preparation', async () => {
    const dbPath = join(dir, 'shared.db');
    const previousPath = join(dir, 'previous.db');
    for (const [path, marker] of [
      [dbPath, 'restored'],
      [previousPath, 'previous'],
    ] as const) {
      const database = new Database(path);
      database.exec('CREATE TABLE marker (value TEXT NOT NULL)');
      database.prepare('INSERT INTO marker (value) VALUES (?)').run(marker);
      database.close();
    }

    const setup = createEncryptionSetup({
      app: makeApp(dir, false),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: { DATABASE_URL: dbPath, PUNTOVIVO_DB_KEY: KEY },
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
    });
    const paths = getDatabaseRestoreTransactionPaths(dbPath, setup.auditAnchorStatePath);
    await copyFile(previousPath, paths.previousDatabase);
    await writeFile(setup.auditAnchorStatePath, 'restored-anchor');
    await writeFile(paths.previousAuditAnchor, 'previous-anchor');
    await writeFile(
      paths.journal,
      JSON.stringify({
        version: 1,
        state: 'prepared',
        hadDatabase: true,
        hadAuditAnchor: true,
      })
    );

    await setup.prepareDatabaseEncryption();

    const recovered = new Database(dbPath, { readonly: true });
    assert.equal(
      (recovered.prepare('SELECT value FROM marker').get() as { value: string }).value,
      'previous'
    );
    recovered.close();
    assert.equal(await readFile(setup.auditAnchorStatePath, 'utf8'), 'previous-anchor');
  });
});

describe('createEncryptionSetup first seal on Windows', () => {
  let dir: string;

  beforeEach(async () => {
    dir = await mkdtemp(join(tmpdir(), 'puntovivo-encryption-setup-win-'));
  });

  afterEach(async () => {
    await rm(dir, { recursive: true, force: true });
  });

  function packagedWindowsSetup(waitForOsKey: () => Promise<void>) {
    return createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: {},
      cwd: dir,
      resourcesPath: dir,
      platform: 'win32',
      waitForOsKey,
    });
  }

  it('waits for the OS key before writing either new envelope', async () => {
    const envelopesSeenByGate: boolean[] = [];
    const setup = packagedWindowsSetup(async () => {
      envelopesSeenByGate.push(existsSync(join(dir, 'data', '.dbkey.enc')));
    });

    await setup.resolveAuditAnchorKey();

    assert.deepEqual(envelopesSeenByGate, [false, true]);
    assert.ok(existsSync(join(dir, 'data', '.anchorkey.enc')));
  });

  it('opens existing envelopes without waiting', async () => {
    await packagedWindowsSetup(async () => {}).resolveAuditAnchorKey();

    const reopened = packagedWindowsSetup(() => Promise.reject(new Error('must not wait')));
    await reopened.resolveAuditAnchorKey();
  });

  it('seals nothing when the OS key never reaches disk', async () => {
    const setup = packagedWindowsSetup(() => Promise.reject(new Error('key not saved')));

    await assert.rejects(setup.resolveDatabaseEncryptionKey(), /key not saved/);
    assert.equal(existsSync(join(dir, 'data', '.dbkey.enc')), false);
  });

  it('ignores PUNTOVIVO_E2E and PUNTOVIVO_DB_KEY in packaged production builds', async () => {
    const setup = createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: { PUNTOVIVO_E2E: '1', PUNTOVIVO_DB_KEY: KEY },
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
      e2eBuildEnabled: false,
    });

    const resolvedKey = await setup.resolveDatabaseEncryptionKey();
    assert.notEqual(resolvedKey, KEY);
    assert.equal(existsSync(join(dir, 'data', '.dbkey.enc')), true);
  });

  it('accepts PUNTOVIVO_DB_KEY in packaged E2E test builds when PUNTOVIVO_E2E=1', async () => {
    const setup = createEncryptionSetup({
      app: makeApp(dir, true),
      safeStorage: makeSafeStorage(),
      log: silentLog,
      env: { PUNTOVIVO_E2E: '1', PUNTOVIVO_DB_KEY: KEY },
      cwd: dir,
      resourcesPath: dir,
      platform: 'darwin',
      e2eBuildEnabled: true,
    });

    const resolvedKey = await setup.resolveDatabaseEncryptionKey();
    assert.equal(resolvedKey, KEY);
    assert.equal(existsSync(join(dir, 'data', '.dbkey.enc')), false);
  });
});
