/**
 * Local-only CLI escape hatch for issuing a 15-minute emergency recovery code
 * on standalone server installations without SMTP.
 *
 * Usage:
 *   PUNTOVIVO_EMERGENCY_RECOVERY=1 pnpm --filter @puntovivo/server run auth:emergency-recovery -- --email=admin@negocio.com [--output=/abs/path]
 */
import {
  accessSync,
  closeSync,
  constants,
  existsSync,
  fchmodSync,
  lstatSync,
  openSync,
  realpathSync,
  writeSync,
} from 'node:fs';
import { dirname, isAbsolute, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import Database from 'better-sqlite3';
import { closeDatabase, initDatabase } from '../db/index.js';
import { assertEncryptionKeyShape, getDefaultMigrationsFolder } from '../db/options.js';
import { rawSqliteClient } from '../db/raw-client.js';
import { assertSchemaMatchesApp } from '../db/schema-downgrade-guard.js';
import { configureAuditAnchorKey } from '../services/audit-anchor.js';
import { assertAuditAnchorHeadsTrusted } from '../services/audit-logs.js';
import {
  EMERGENCY_RECOVERY_ENV_FLAG,
  formatEmergencyRecoveryOutput,
  issueEmergencyRecoveryCode,
  type EmergencyRecoveryCodeResult,
} from '../services/installation/emergency-recovery.js';

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const PACKAGE_ROOT = resolve(SCRIPT_DIR, '..', '..');
const DESKTOP_AUDIT_ANCHOR_STATE_FILE = '.audit-anchor-state.enc';

export interface ServerEmergencyCliRequest {
  email: string;
  dbPath: string;
  encryptionKey: string | undefined;
  outputPath: string | null;
}

function hasFlag(argv: readonly string[], prefix: string): boolean {
  return argv.some(arg => arg === prefix || arg.startsWith(`${prefix}=`));
}

function readArgValue(argv: readonly string[], prefix: string): string | null {
  const inline = argv.find(arg => arg.startsWith(`${prefix}=`));
  if (inline) return inline.slice(prefix.length + 1);
  const index = argv.indexOf(prefix);
  if (index >= 0 && argv[index + 1] && !argv[index + 1]!.startsWith('--')) {
    return argv[index + 1]!;
  }
  return null;
}

export function parseServerEmergencyCliRequest(input: {
  argv: readonly string[];
  env: NodeJS.ProcessEnv;
  cwd?: string;
}): ServerEmergencyCliRequest {
  if (input.env[EMERGENCY_RECOVERY_ENV_FLAG] !== '1') {
    throw new Error(
      `Authorization required: set ${EMERGENCY_RECOVERY_ENV_FLAG}=1 before running emergency recovery`
    );
  }
  const email = readArgValue(input.argv, '--email')?.trim().toLowerCase() ?? '';
  if (!email || !email.includes('@')) {
    throw new Error('A valid administrator email is required (--email=admin@example.com)');
  }
  const outputRequested = hasFlag(input.argv, '--output');
  const rawOutput = readArgValue(input.argv, '--output');
  if (outputRequested && (!rawOutput || !isAbsolute(rawOutput))) {
    throw new Error('--output must be an absolute file path');
  }
  const dbFlagRequested = hasFlag(input.argv, '--db');
  const rawDbArg = readArgValue(input.argv, '--db')?.trim() ?? '';
  if (dbFlagRequested && !rawDbArg) {
    throw new Error('--db requires a non-empty database file path');
  }
  const rawDb = dbFlagRequested
    ? rawDbArg
    : input.env.DATABASE_URL?.trim() || join(PACKAGE_ROOT, 'data', 'local.db');
  const dbPath = isAbsolute(rawDb) ? rawDb : resolve(input.cwd ?? process.cwd(), rawDb);
  const encryptionKey = input.env.PUNTOVIVO_DB_KEY?.trim() || undefined;
  return { email, dbPath, encryptionKey, outputPath: outputRequested ? rawOutput : null };
}

/**
 * Authorization must come from the operator's shell: loadEnv later fills unset
 * keys from .env files, which must never be able to grant it.
 */
export function withShellAuthorization(
  env: NodeJS.ProcessEnv,
  shellValue: string | undefined
): NodeJS.ProcessEnv {
  return { ...env, [EMERGENCY_RECOVERY_ENV_FLAG]: shellValue };
}

function assertOutputPathReady(outputPath: string): void {
  const parentDir = dirname(outputPath);
  if (!existsSync(parentDir)) {
    throw new Error(`Output directory does not exist: ${parentDir}`);
  }
  // Checked before issuing: a failed write after the commit would lose the only copy of the code.
  try {
    accessSync(parentDir, constants.W_OK);
  } catch {
    throw new Error(`Output directory is not writable: ${parentDir}`);
  }
  try {
    lstatSync(outputPath);
    throw new Error(`Refusing to overwrite existing output path: ${outputPath}`);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code !== 'ENOENT') {
      throw error;
    }
  }
}

function writePrivateOutputFile(outputPath: string, content: string): void {
  const flags =
    constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | (constants.O_NOFOLLOW ?? 0);
  const fd = openSync(outputPath, flags, 0o600);
  try {
    writeSync(fd, content, 0, 'utf8');
    if (process.platform !== 'win32') {
      fchmodSync(fd, 0o600);
    }
  } finally {
    closeSync(fd);
  }
}

function outputWrittenMessage(outputPath: string): string {
  if (process.platform === 'win32') {
    return `Emergency recovery code written to ${outputPath} (inherits directory permissions; delete immediately after use)\n`;
  }
  return `Emergency recovery code written with 0600 permissions to ${outputPath}\n`;
}

/**
 * A running server keeps its WAL connection open, so an exclusive lock fails
 * while it is up. Refusing here keeps the CLI from writing under a live
 * server whose in-memory lockout cache would ignore the change.
 */
export function assertDatabaseNotInUse(dbPath: string, encryptionKey: string | undefined): void {
  const probe = new Database(dbPath, { timeout: 0 });
  try {
    if (encryptionKey !== undefined) {
      assertEncryptionKeyShape(encryptionKey);
      probe.pragma("cipher = 'sqlcipher'");
      probe.pragma('legacy = 4');
      probe.pragma(`key = "x'${encryptionKey}'"`);
    }
    probe.pragma('locking_mode = EXCLUSIVE');
    probe.exec('BEGIN EXCLUSIVE');
    probe.exec('COMMIT');
  } catch (error) {
    if ((error as { code?: string }).code?.startsWith('SQLITE_BUSY')) {
      throw new Error(
        `The database at ${dbPath} is open in another process. Stop the Puntovivo server, then run emergency recovery again.`,
        { cause: error }
      );
    }
    throw error;
  } finally {
    probe.close();
  }
}

export async function runServerEmergencyCli(input: {
  argv: readonly string[];
  env: NodeJS.ProcessEnv;
  cwd?: string;
  writeStdout?: (chunk: string) => void;
}): Promise<EmergencyRecoveryCodeResult> {
  const request = parseServerEmergencyCliRequest(input);
  if (!existsSync(request.dbPath)) {
    throw new Error(`Database file not found at ${request.dbPath}`);
  }
  if (existsSync(join(dirname(request.dbPath), DESKTOP_AUDIT_ANCHOR_STATE_FILE))) {
    throw new Error(
      'This database is managed by Puntovivo Desktop. Close Puntovivo Desktop and run its --issue-recovery-code CLI instead.'
    );
  }
  if (request.outputPath) {
    assertOutputPathReady(request.outputPath);
  }

  assertDatabaseNotInUse(request.dbPath, request.encryptionKey);

  const writeStdout = input.writeStdout ?? (chunk => process.stdout.write(chunk));
  configureAuditAnchorKey(request.encryptionKey);
  let dbOpened = false;
  try {
    const db = await initDatabase({
      dbPath: request.dbPath,
      seedData: false,
      runMigrations: false,
      ...(request.encryptionKey ? { encryptionKey: request.encryptionKey } : {}),
    });
    dbOpened = true;
    assertSchemaMatchesApp(rawSqliteClient(db)!, getDefaultMigrationsFolder());
    writeStdout(`Database: ${request.dbPath}\n`);
    assertAuditAnchorHeadsTrusted(db);
    const result = await issueEmergencyRecoveryCode(db, {
      email: request.email,
      source: 'server_cli',
    });
    const output = formatEmergencyRecoveryOutput(result);
    if (request.outputPath) {
      writePrivateOutputFile(request.outputPath, output);
      writeStdout(outputWrittenMessage(request.outputPath));
    } else {
      writeStdout(output);
    }
    return result;
  } finally {
    if (dbOpened) {
      closeDatabase();
    }
    configureAuditAnchorKey(undefined);
  }
}

function isDirectEntrypoint(): boolean {
  if (typeof process.argv[1] !== 'string' || process.argv[1].length === 0) return false;
  const resolved = resolve(process.argv[1]);
  try {
    return pathToFileURL(realpathSync(resolved)).href === import.meta.url;
  } catch {
    return pathToFileURL(resolved).href === import.meta.url;
  }
}

if (isDirectEntrypoint()) {
  const shellAuthorization = process.env[EMERGENCY_RECOVERY_ENV_FLAG];
  void import('../loadEnv.js')
    .then(() =>
      runServerEmergencyCli({
        argv: process.argv.slice(2),
        env: withShellAuthorization(process.env, shellAuthorization),
      })
    )
    .catch(error => {
      process.stderr.write(
        `[emergency-recovery] ${error instanceof Error ? error.message : String(error)}\n`
      );
      process.exit(1);
    });
}
