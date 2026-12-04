/**
 * Executes a single local-CLI emergency recovery code issuance against the
 * embedded server host and cleanly shuts the host down before exiting.
 */
import {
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
  writeStdout?: (chunk: string) => void;
}): Promise<{ email: string; code: string; expiresAt: string; ttlMinutes: number }> {
  if (input.request.outputPath) {
    assertOutputPathReady(input.request.outputPath);
  }
  const writeStdout = input.writeStdout ?? (chunk => process.stdout.write(chunk));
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
      writeStdout(outputWrittenMessage(input.request.outputPath));
    } else {
      writeStdout(formatted);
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
