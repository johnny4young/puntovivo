/**
 * SQLCipher key bootstrap.
 *
 * The embedded SQLite database is encrypted with a per-install
 * 32-byte key that lives only on disk inside an OS-keychain-sealed
 * envelope. The mechanics:
 *
 * 1. `getOrCreateDbKey(dataDir)` is called once at Electron main
 * startup, BEFORE `createServer()`. The function looks for
 * `<dataDir>/.dbkey.enc`.
 * 2. If the file is missing (fresh install, post-wipe), the module
 * generates a fresh 32-byte secret via `crypto.randomBytes`, asks
 * Electron's `safeStorage` to encrypt it with the platform
 * keychain (macOS Keychain, Windows DPAPI, Linux libsecret/KWallet), and
 * persists the ciphertext at the canonical path with `0600`
 * permissions.
 * 3. If the file exists, it is decrypted via `safeStorage.decryptStringAsync`
 * and the recovered hex is returned.
 * 4. The hex is forwarded to `createServer({ encryptionKey })` and
 * from there into `initDatabase`, which selects SQLCipher v4 and
 * issues `PRAGMA key` before any other file-touching PRAGMA so the
 * on-disk `local.db` is unreadable without it.
 *
 * Threat model defended:
 * - Device theft / stolen laptop → attacker has the encrypted DB
 * but not the OS user's keychain unlock.
 * - Disk side-channel / forensic image → same: keychain-sealed
 * envelope is unreadable without the live OS user session.
 *
 * Threat model NOT defended:
 * - A running process with the unlocked key. Once Electron is
 * running and safeStorage has handed the key over, the key sits
 * in process memory; a malicious agent inside the same process
 * can read it.  deliberately scopes to disk-at-rest.
 *
 * subsequently added cleartext migration and cross-device restore.
 * rejects Electron's Linux `basic_text` backend because
 * `isAsyncEncryptionAvailable()` alone does not prove that a keyring is in use.
 */
import { randomBytes } from 'node:crypto';
import {
  chmodSync,
  closeSync,
  existsSync,
  fsyncSync,
  mkdirSync,
  openSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join } from 'node:path';

/**
 * Narrow contract for the subset of Electron's `safeStorage` we
 * depend on. The Electron-specific import lives in `main/index.ts`
 * (the only file in the workspace that may pull from `electron`
 * outside of `import type`); this module accepts it as an argument
 * so the unit tests under `__tests__/db-key-store.test.ts` can pass
 * a deterministic stub without booting the Electron runtime — Node's
 * built-in test runner has no native module-mocking facility, and a
 * top-level `import { safeStorage } from 'electron'` crashes outside
 * of an actual Electron context.
 */
export interface SafeStorageLike {
  isAsyncEncryptionAvailable(): Promise<boolean>;
  encryptStringAsync(plain: string): Promise<Buffer>;
  decryptStringAsync(sealed: Buffer): Promise<{ result: string; shouldReEncrypt: boolean }>;
  getSelectedStorageBackend?: () =>
    | 'basic_text'
    | 'gnome_libsecret'
    | 'kwallet'
    | 'kwallet5'
    | 'kwallet6'
    | 'unknown';
}

/**
 * The formats a build still on the synchronous API can open, so a rollback
 * keeps reading every envelope. On Linux `v10` is Chromium's built-in
 * fallback key, which is obfuscation rather than a keyring seal.
 */
const SEALED_PREFIX: Partial<Record<NodeJS.Platform, string>> = {
  darwin: 'v10',
  win32: 'v10',
  linux: 'v11',
};

export function expectedSealedPrefix(platform: NodeJS.Platform): string | undefined {
  return SEALED_PREFIX[platform];
}

interface DbKeyStoreOptions {
  platform?: NodeJS.Platform;
  /** Envelope file name inside the data dir. Defaults to the SQLCipher key. */
  fileName?: string;
}

/**
 * File name inside the DB directory that holds the safeStorage-sealed
 * key envelope. Hidden + extension makes the role obvious to anyone
 * inspecting the data folder.
 */
export const DB_KEY_FILE = '.dbkey.enc';

/**
 * Sibling envelope holding the audit-chain anchor secret. Kept
 * SEPARATE from the SQLCipher key on purpose: the DB key rotates
 * (and travels conceptually with the DB through restores), while the
 * anchor secret is bound to THIS install for the lifetime of the
 * data directory — rotating the DB key must not invalidate every
 * stored audit head MAC.
 */
export const AUDIT_ANCHOR_KEY_FILE = '.anchorkey.enc';

/**
 * 64 hex characters → 32 raw bytes → 256-bit cipher key. Matches the
 * SQLCipher v4 default page key size. Server-side validation in
 * `packages/server/src/db/index.ts` rejects anything else, so changing
 * this constant requires bumping the assertion there too.
 */
const KEY_HEX_LENGTH = 64;

/**
 * Shared keychain-usability gate for every path that persists a
 * key envelope (first boot AND key rotation). Refuses cleartext
 * fallbacks and the Linux basic_text pseudo-backend.
 */
export async function assertSafeStorageUsable(
  safeStorage: SafeStorageLike,
  platform: NodeJS.Platform = process.platform
): Promise<void> {
  if (!(await safeStorage.isAsyncEncryptionAvailable())) {
    throw new Error(
      'OS keychain is unavailable; refusing to persist the SQLCipher key in cleartext. ' +
        'On Linux, install libsecret/gnome-keyring or KWallet; on macOS verify Keychain Access; ' +
        'on Windows verify DPAPI (current user profile).'
    );
  }

  // on Linux, Electron may return true above while selecting
  // `basic_text`, which is only obfuscation backed by a hard-coded password.
  // Fail closed instead of silently claiming keychain protection.
  if (platform === 'linux' && safeStorage.getSelectedStorageBackend?.() === 'basic_text') {
    throw new Error(
      'Linux safeStorage selected the insecure basic_text backend; refusing to persist the SQLCipher key. ' +
        'Install and unlock libsecret/gnome-keyring or KWallet, then restart Puntovivo.'
    );
  }
}

/**
 * Seal `plain` and refuse any format outside `SEALED_PREFIX`.
 * `isAsyncEncryptionAvailable()` resolves true even when only the Linux
 * fallback key is left, so the prefix is the real keyring check.
 */
export async function sealString(
  safeStorage: SafeStorageLike,
  plain: string,
  platform: NodeJS.Platform = process.platform
): Promise<Buffer> {
  const sealed = await safeStorage.encryptStringAsync(plain);
  const prefix = sealed.subarray(0, 3).toString('latin1');
  if (prefix === SEALED_PREFIX[platform]) return sealed;
  if (platform === 'linux' && prefix === 'v10') {
    throw new Error(
      'Linux safeStorage sealed with its built-in fallback key instead of the keyring; refusing to persist it. ' +
        'Install and unlock libsecret/gnome-keyring or KWallet, then restart Puntovivo.'
    );
  }
  throw new Error(
    `safeStorage sealed data as ${JSON.stringify(prefix)}, which earlier Puntovivo builds cannot read; refusing to persist it.`
  );
}

/** Never reseals on `shouldReEncrypt`: a new format would lock out a rollback build. */
export async function openString(safeStorage: SafeStorageLike, sealed: Buffer): Promise<string> {
  return (await safeStorage.decryptStringAsync(sealed)).result;
}

/** Electron rejects this way while the keychain withholds its key, e.g. when locked. */
export function isKeychainTemporarilyUnavailable(error: unknown): boolean {
  return error instanceof Error && /temporarily unavailable/i.test(error.message);
}

/** Flush a written file to disk before it is renamed into place or relied on. */
export function syncFileToDisk(path: string): void {
  // Windows backs fsync with FlushFileBuffers, which needs a writable handle;
  // a read-only descriptor fails there with EPERM although POSIX accepts it.
  const file = openSync(path, 'r+');
  try {
    fsyncSync(file);
  } finally {
    closeSync(file);
  }
}

/**
 * Flush a rename or unlink inside `directory`. Best effort: the change has
 * already happened, so a filesystem that refuses a directory fsync must not
 * turn it into a failure. Windows cannot fsync a directory at all.
 */
export function syncDirectoryToDisk(
  directory: string,
  platform: NodeJS.Platform = process.platform
): void {
  if (platform === 'win32') return;
  try {
    const handle = openSync(directory, 'r');
    try {
      fsyncSync(handle);
    } finally {
      closeSync(handle);
    }
  } catch {
    // The entry is in place; only its durability across power loss is unproven.
  }
}

/**
 * Seal `keyHex` with safeStorage and persist it at `envelopePath`
 * atomically: write to a `.tmp` sibling with exclusive create, chmod
 * 0600 BEFORE the rename so the final inode never has weaker
 * permissions, fsync it, then rename over the destination and fsync
 * the directory. A crash or power loss at any point leaves the
 * destination either absent, the previous envelope, or the
 * fully-written new one — never a truncated blob.
 */
export async function writeSealedEnvelope(
  envelopePath: string,
  keyHex: string,
  safeStorage: SafeStorageLike,
  platform: NodeJS.Platform = process.platform
): Promise<void> {
  const sealed = await sealString(safeStorage, keyHex, platform);
  const tmpPath = `${envelopePath}.tmp`;
  // A `.tmp` left by a crash mid-write is garbage by definition (the
  // canonical path never pointed at it); discard it rather than let
  // a permanent EEXIST brick every future envelope write — for the
  // anchor envelope that would mean failing EVERY boot.
  try {
    unlinkSync(tmpPath);
  } catch {
    // absent — the common case.
  }
  // `wx` flag — exclusive create, so two concurrent writers cannot
  // interleave into the same temp file.
  writeFileSync(tmpPath, sealed, { flag: 'wx' });
  try {
    chmodSync(tmpPath, 0o600);
  } catch {
    // POSIX-only; Windows applies ACL semantics via DPAPI binding +
    // the userData folder ACL. We tolerate `chmod` failures rather
    // than abort because the keychain seal remains effective.
  }
  try {
    // Without this a power loss can publish the name before its bytes.
    syncFileToDisk(tmpPath);
    renameSync(tmpPath, envelopePath);
  } catch (err) {
    // Best-effort cleanup of the temp file so the next attempt does
    // not hit the `wx` exclusive-create guard above.
    try {
      unlinkSync(tmpPath);
    } catch {
      // ignore — surfacing the rename error is more useful than this.
    }
    throw err;
  }
  syncDirectoryToDisk(dirname(envelopePath), platform);
}

/**
 * Decrypt and shape-validate a sealed envelope file. Shared by the
 * first-boot loader and the rotation recovery path.
 */
export async function readSealedEnvelope(
  envelopePath: string,
  safeStorage: SafeStorageLike
): Promise<string> {
  const sealed = readFileSync(envelopePath);
  const recovered = await openString(safeStorage, sealed);
  if (recovered.length !== KEY_HEX_LENGTH || !/^[0-9a-f]+$/i.test(recovered)) {
    // Deliberately says "key envelope", not "SQLCipher key": this
    // reader also serves the audit anchor and rotation staging
    // envelopes, and a wrong noun sends support down the wrong
    // recovery path.
    throw new Error(
      `key envelope at ${envelopePath} decrypted to an invalid shape; expected ${KEY_HEX_LENGTH} hex characters`
    );
  }
  return recovered;
}

/**
 * Resolve (or initialise) the SQLCipher key for the current install.
 *
 * @param dataDir Absolute path to the directory that holds the SQLite
 * DB file. The key envelope lives next to the DB so local diagnostics
 * can find both pieces, but app-level backup ZIPs intentionally keep
 * shipping only the encrypted DB plus device identity. Cross-device
 * restore asks an administrator for the source install's recovery key.
 *
 * @throws when Electron's `safeStorage` reports the platform keychain
 * is unavailable. We refuse to persist a key in cleartext as a
 * silent fallback — an unreachable keychain on Linux (no
 * libsecret / gnome-keyring / KWallet) is an operator-visible
 * error, not a confidentiality downgrade.
 *
 * @throws when the envelope file exists but `safeStorage.decryptStringAsync`
 * rejects it (corrupt, truncated, or sealed by a different OS user).
 * The message points at the canonical recovery path: wipe the data
 * directory and let the next boot regenerate, OR restore from a
 * matching backup. Surfacing the error is preferable to a silent
 * key regeneration that would orphan the existing encrypted DB.
 */
export async function getOrCreateDbKey(
  dataDir: string,
  safeStorage: SafeStorageLike,
  { platform = process.platform, fileName = DB_KEY_FILE }: DbKeyStoreOptions = {}
): Promise<string> {
  // safeStorage requires `app.ready`. Callers must await `app.whenReady()`
  // before invoking this function; we do not silently swallow the
  // race because a too-early call returns `false` from
  // `isAsyncEncryptionAvailable()` and would mis-trip the operator error.
  await assertSafeStorageUsable(safeStorage, platform);

  if (!existsSync(dataDir)) {
    mkdirSync(dataDir, { recursive: true });
  }

  const envelopePath = join(dataDir, fileName);

  if (existsSync(envelopePath)) {
    const sealed = readFileSync(envelopePath);
    let recovered: string;
    try {
      recovered = await openString(safeStorage, sealed);
    } catch (err) {
      if (isKeychainTemporarilyUnavailable(err)) {
        throw new Error(
          `the OS keychain did not release the key for the envelope at ${envelopePath}. ` +
            'Unlock the keychain and restart Puntovivo; nothing was discarded.',
          { cause: err }
        );
      }
      const reason = err instanceof Error ? err.message : String(err);
      throw new Error(
        `failed to decrypt the SQLCipher key envelope at ${envelopePath} (${reason}). ` +
          'This means the OS keychain rejected the sealed blob — typically because the ' +
          'envelope was sealed by a different OS user, the keychain entry was revoked, or ' +
          'the file is corrupt. Restore from a matching backup or wipe the data directory ' +
          'to regenerate (cleartext DBs from before  must be migrated separately ' +
          'in ).',
        { cause: err }
      );
    }
    if (recovered.length !== KEY_HEX_LENGTH || !/^[0-9a-f]+$/i.test(recovered)) {
      throw new Error(
        `SQLCipher key envelope at ${envelopePath} decrypted to an invalid shape; expected ${KEY_HEX_LENGTH} hex characters`
      );
    }
    return recovered;
  }

  // First boot on this install: mint a fresh 256-bit key, seal it,
  // and persist with `0600` so other OS users on the same machine
  // cannot copy the envelope file (defence-in-depth on top of the
  // keychain seal — the keychain already binds the unlock to the
  // active OS user session).
  //
  // The atomic write-then-rename semantics (SIGKILL between write and
  // rename leaves the canonical path untouched) live in
  // `writeSealedEnvelope`, shared with the key-rotation staging path.
  const freshKey = randomBytes(32).toString('hex');
  await writeSealedEnvelope(envelopePath, freshKey, safeStorage, platform);
  return freshKey;
}

/**
 * Helper for tests / diagnostics: returns the canonical envelope path
 * without touching disk. Kept exported so the integration test can
 * write its own fixture envelope before invoking `getOrCreateDbKey`.
 */
export function getDbKeyEnvelopePath(dataDir: string): string {
  return join(dataDir, DB_KEY_FILE);
}

/**
 * Convenience for the Electron main caller: from a full DB path (e.g.
 * `<userData>/data/local.db`), derive the directory the envelope
 * should live in (`<userData>/data/`). Centralising this avoids a
 * subtle bug where main/index.ts and the key store disagree on which
 * folder gets the envelope.
 */
export function getDbKeyDir(dbPath: string): string {
  return dirname(dbPath);
}
