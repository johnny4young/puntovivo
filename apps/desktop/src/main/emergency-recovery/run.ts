/**
 * Executes a single local-CLI emergency recovery code issuance against the
 * embedded server host and cleanly shuts the host down before exiting.
 */
import {
  accessSync,
  closeSync,
  constants,
  existsSync,
  fchmodSync,
  lstatSync,
  openSync,
  writeSync,
} from 'node:fs';
import { dirname } from 'node:path';
import type { EmbeddedServerHost } from '../server-host/contract.ts';
import type { DesktopEmergencyRecoveryRequest } from './mode.ts';

// Main cannot import @puntovivo/server, so this mirrors its formatter; a contract test pins both.
export function formatDesktopEmergencyRecoveryOutput(result: {
  email: string;
  code: string;
  expiresAt: string;
  ttlMinutes: number;
}): string {
  return [
    'Puntovivo — Emergency Administrator Recovery Code',
    `Account:    ${result.email}`,
    `Code:       ${result.code}`,
    `Expires at: ${result.expiresAt} (${result.ttlMinutes} minutes, single use)`,
    'Open Puntovivo -> Forgot password -> enter this code and set a new password.',
    '',
  ].join('\n');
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

export async function runDesktopEmergencyRecovery(input: {
  request: DesktopEmergencyRecoveryRequest;
  startServer: () => Promise<Pick<EmbeddedServerHost, 'issueEmergencyRecoveryCode'>>;
  stopServer: () => Promise<void>;
  writeStdout?: (chunk: string) => Promise<void>;
}): Promise<{ email: string; code: string; expiresAt: string; ttlMinutes: number }> {
  if (input.request.outputPath) {
    assertOutputPathReady(input.request.outputPath);
  }
  // Resolves once the chunk is flushed: the caller exits right after, and console
  // and pipe writes can be asynchronous, which would drop the only copy of the code.
  const writeStdout =
    input.writeStdout ??
    (chunk =>
      new Promise<void>((resolve, reject) => {
        process.stdout.write(chunk, error => (error ? reject(error) : resolve()));
      }));
  let started = false;
  try {
    const host = await input.startServer();
    started = true;
    const outcome = await host.issueEmergencyRecoveryCode(input.request.email);
    if (!outcome.ok) {
      throw new Error(outcome.error);
    }
    const formatted = formatDesktopEmergencyRecoveryOutput(outcome);
    if (input.request.outputPath) {
      writePrivateOutputFile(input.request.outputPath, formatted);
      await writeStdout(outputWrittenMessage(input.request.outputPath));
    } else {
      await writeStdout(formatted);
    }
    return {
      email: outcome.email,
      code: outcome.code,
      expiresAt: outcome.expiresAt,
      ttlMinutes: outcome.ttlMinutes,
    };
  } finally {
    if (started) {
      await input.stopServer().catch(() => undefined);
    }
  }
}
