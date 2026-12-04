/**
 * CLI argument & environment authorization parser for desktop emergency
 * administrator recovery (`--issue-recovery-code`).
 *
 * Requires both an explicit CLI flag and `PUNTOVIVO_EMERGENCY_RECOVERY=1` so
 * stray desktop links or protocol launches can never trigger recovery issuance.
 */
import { isAbsolute } from 'node:path';

export const EMERGENCY_RECOVERY_ARGUMENT = '--issue-recovery-code';
export const EMERGENCY_RECOVERY_ENVIRONMENT_FLAG = 'PUNTOVIVO_EMERGENCY_RECOVERY';

export interface DesktopEmergencyRecoveryRequest {
  email: string;
  outputPath: string | null;
}

function hasFlag(argv: readonly string[], prefix: string): boolean {
  return argv.some(arg => arg === prefix || arg.startsWith(`${prefix}=`));
}

function readValue(argv: readonly string[], prefix: string): string | null {
  const inline = argv.find(value => value.startsWith(`${prefix}=`));
  if (inline) return inline.slice(prefix.length + 1);
  const index = argv.indexOf(prefix);
  if (index >= 0 && argv[index + 1] && !argv[index + 1]!.startsWith('--')) {
    return argv[index + 1]!;
  }
  return null;
}

export function isEmergencyRecoveryRequested(argv: readonly string[]): boolean {
  return argv.includes(EMERGENCY_RECOVERY_ARGUMENT);
}

export function parseEmergencyRecoveryRequest(input: {
  argv: readonly string[];
  env: NodeJS.ProcessEnv;
}): DesktopEmergencyRecoveryRequest | null {
  if (!isEmergencyRecoveryRequested(input.argv)) return null;
  if (input.env[EMERGENCY_RECOVERY_ENVIRONMENT_FLAG] !== '1') {
    throw new Error(
      `emergency recovery requires ${EMERGENCY_RECOVERY_ENVIRONMENT_FLAG}=1 authorization`
    );
  }
  const email = readValue(input.argv, '--email')?.trim().toLowerCase() ?? '';
  if (!email || !email.includes('@')) {
    throw new Error('emergency recovery requires a valid administrator email (--email=...)');
  }
  const outputRequested = hasFlag(input.argv, '--output');
  const rawOutput = readValue(input.argv, '--output');
  if (outputRequested && (!rawOutput || !isAbsolute(rawOutput))) {
    throw new Error('emergency recovery --output must be an absolute file path');
  }
  return { email, outputPath: outputRequested ? rawOutput : null };
}

export const EMERGENCY_RECOVERY_APP_RUNNING_REASON =
  'Puntovivo is currently running. Close it before issuing an emergency recovery code.';

/** How a second launch exits; emergency mode must report failure, not a hand-off. */
export function secondInstanceExit(emergencyRequested: boolean): { code: number; message: string } {
  return emergencyRequested
    ? { code: 2, message: `[emergency-recovery] ${EMERGENCY_RECOVERY_APP_RUNNING_REASON}\n` }
    : { code: 0, message: 'Puntovivo is already running for this user; switching to it.\n' };
}

export interface EmergencyRecoveryRuntime {
  platform: NodeJS.Platform;
  isPackaged: boolean;
}

/**
 * A packaged Windows build is a GUI-subsystem process: cmd.exe returns to its
 * prompt before the app prints and never sees its exit code, and a shortcut or
 * Run launch has no console at all, so results also go to a native dialog.
 */
export function emergencyRecoveryUsesNativeDialog(runtime: EmergencyRecoveryRuntime): boolean {
  return runtime.platform === 'win32' && runtime.isPackaged;
}

export function reportEmergencyRecoveryFailure(
  reason: string,
  input: EmergencyRecoveryRuntime & {
    writeStderr: (chunk: string) => void;
    showErrorBox: (reason: string) => void;
  }
): void {
  input.writeStderr(`[emergency-recovery] ${reason}\n`);
  if (emergencyRecoveryUsesNativeDialog(input)) {
    input.showErrorBox(reason);
  }
}
