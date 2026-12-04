/**
 * Main-process OS authentication verifier (Touch ID on macOS, Windows Hello on
 * Windows). Resolves Windows PowerShell by absolute system path, passes reason
 * via environment variable, caches availability checks, and never trusts the
 * renderer.
 */
import { execFile } from 'node:child_process';
import { win32 } from 'node:path';

export type OsAuthVerifyResult =
  | { verified: true }
  | { verified: false; errorCode: 'AUTH_OS_AUTH_CANCELLED' | 'AUTH_OS_AUTH_UNAVAILABLE' };

export interface OsAuthProvider {
  isSupported: () => Promise<boolean>;
  verify: (reason: string) => Promise<OsAuthVerifyResult>;
}

export interface TouchIdSystemPreferences {
  canPromptTouchID?: () => boolean;
  promptTouchID?: (reason: string) => Promise<void>;
}

type ExecFileResult = { stdout: string; stderr: string };
export type ExecFileAsync = (
  file: string,
  args: readonly string[],
  options: { timeout: number; windowsHide: boolean; env?: NodeJS.ProcessEnv }
) => Promise<ExecFileResult>;

// Single quotes matter: inside a double-quoted PowerShell string the backtick escapes, so the
// generic type name IAsyncOperation`1 would collapse to IAsyncOperation1 and match nothing.
export const WINDOWS_AS_TASK_LOOKUP =
  "$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]";

const WINDOWS_CHECK_AVAILABILITY_SCRIPT = [
  '$ErrorActionPreference = "Stop"',
  'Add-Type -AssemblyName System.Runtime.WindowsRuntime',
  '$null = [Windows.Security.Credentials.UI.UserConsentVerifier, Windows.Security.Credentials.UI, ContentType = WindowsRuntime]',
  '$availabilityType = [Windows.Security.Credentials.UI.UserConsentVerifierAvailability, Windows.Security.Credentials.UI, ContentType = WindowsRuntime]',
  WINDOWS_AS_TASK_LOOKUP,
  '$op = [Windows.Security.Credentials.UI.UserConsentVerifier]::CheckAvailabilityAsync()',
  '$task = $asTaskGeneric.MakeGenericMethod($availabilityType).Invoke($null, @($op))',
  '$task.Wait()',
  'Write-Output $task.Result.ToString()',
].join('; ');

const WINDOWS_REQUEST_VERIFICATION_SCRIPT = [
  '$ErrorActionPreference = "Stop"',
  'Add-Type -AssemblyName System.Runtime.WindowsRuntime',
  '$null = [Windows.Security.Credentials.UI.UserConsentVerifier, Windows.Security.Credentials.UI, ContentType = WindowsRuntime]',
  '$resultType = [Windows.Security.Credentials.UI.UserConsentVerificationResult, Windows.Security.Credentials.UI, ContentType = WindowsRuntime]',
  WINDOWS_AS_TASK_LOOKUP,
  '$reason = if ($env:PUNTOVIVO_OS_AUTH_REASON) { $env:PUNTOVIVO_OS_AUTH_REASON } else { "Verify your identity to reset your Puntovivo administrator password" }',
  '$op = [Windows.Security.Credentials.UI.UserConsentVerifier]::RequestVerificationAsync($reason)',
  '$task = $asTaskGeneric.MakeGenericMethod($resultType).Invoke($null, @($op))',
  '$task.Wait()',
  'Write-Output $task.Result.ToString()',
].join('; ');

const WINDOWS_CHECK_TIMEOUT_MS = 8_000;
const WINDOWS_VERIFY_TIMEOUT_MS = 60_000;
const DEFAULT_SUPPORT_CACHE_TTL_MS = 30_000;

export function resolveWindowsPowerShellPath(env: NodeJS.ProcessEnv = process.env): string {
  const systemRoot = env.SystemRoot?.trim() || env.SYSTEMROOT?.trim() || 'C:\\Windows';
  return win32.join(systemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
}

function defaultExecFileAsync(
  file: string,
  args: readonly string[],
  options: { timeout: number; windowsHide: boolean; env?: NodeJS.ProcessEnv }
): Promise<ExecFileResult> {
  return new Promise((resolve, reject) => {
    execFile(file, [...args], { ...options, encoding: 'utf8' }, (error, stdout, stderr) => {
      if (error) {
        reject(error);
        return;
      }
      resolve({ stdout: String(stdout ?? ''), stderr: String(stderr ?? '') });
    });
  });
}

function sanitizeReason(reason: string): string {
  const cleaned = reason.replace(/[\r\n\0]+/g, ' ').trim();
  return cleaned.length > 0
    ? cleaned.slice(0, 200)
    : 'Verify your identity to reset your Puntovivo administrator password';
}

export function createOsAuthProvider(options: {
  platform?: NodeJS.Platform;
  systemPreferences?: TouchIdSystemPreferences;
  execFileAsync?: ExecFileAsync;
  env?: NodeJS.ProcessEnv;
  now?: () => number;
  supportCacheTtlMs?: number;
}): OsAuthProvider {
  const platform = options.platform ?? process.platform;
  const execFileAsync = options.execFileAsync ?? defaultExecFileAsync;
  const env = options.env ?? process.env;
  const now = options.now ?? (() => Date.now());
  const cacheTtlMs = options.supportCacheTtlMs ?? DEFAULT_SUPPORT_CACHE_TTL_MS;

  if (platform === 'darwin') {
    return {
      isSupported: async () => {
        try {
          return Boolean(options.systemPreferences?.canPromptTouchID?.());
        } catch {
          return false;
        }
      },
      verify: async reason => {
        try {
          if (!options.systemPreferences?.canPromptTouchID?.()) {
            return { verified: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
          }
          if (!options.systemPreferences.promptTouchID) {
            return { verified: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
          }
          await options.systemPreferences.promptTouchID(sanitizeReason(reason));
          return { verified: true };
        } catch {
          // Lockout or a removed enrollment also rejects; only a still-usable sensor means cancel.
          try {
            if (!options.systemPreferences?.canPromptTouchID?.()) {
              return { verified: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
            }
          } catch {
            return { verified: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
          }
          return { verified: false, errorCode: 'AUTH_OS_AUTH_CANCELLED' };
        }
      },
    };
  }

  if (platform === 'win32') {
    const powershellPath = resolveWindowsPowerShellPath(env);
    let cachedSupport: { value: boolean; expiresAt: number } | null = null;
    let inFlightSupport: Promise<boolean> | null = null;

    return {
      isSupported: async () => {
        const current = now();
        if (cachedSupport && current < cachedSupport.expiresAt) {
          return cachedSupport.value;
        }
        if (inFlightSupport) return inFlightSupport;
        inFlightSupport = execFileAsync(
          powershellPath,
          ['-NoProfile', '-NonInteractive', '-Sta', '-Command', WINDOWS_CHECK_AVAILABILITY_SCRIPT],
          { timeout: WINDOWS_CHECK_TIMEOUT_MS, windowsHide: true }
        )
          .then(({ stdout }) => stdout.trim() === 'Available')
          .catch(() => false)
          .then(supported => {
            cachedSupport = { value: supported, expiresAt: now() + cacheTtlMs };
            inFlightSupport = null;
            return supported;
          });
        return inFlightSupport;
      },
      verify: async reason => {
        try {
          const { stdout } = await execFileAsync(
            powershellPath,
            [
              '-NoProfile',
              '-NonInteractive',
              '-Sta',
              '-Command',
              WINDOWS_REQUEST_VERIFICATION_SCRIPT,
            ],
            {
              timeout: WINDOWS_VERIFY_TIMEOUT_MS,
              windowsHide: true,
              env: { ...env, PUNTOVIVO_OS_AUTH_REASON: sanitizeReason(reason) },
            }
          );
          const result = stdout.trim();
          if (result === 'Verified') return { verified: true };
          if (
            result === 'DeviceNotPresent' ||
            result === 'NotConfiguredForUser' ||
            result === 'DisabledByPolicy'
          ) {
            cachedSupport = { value: false, expiresAt: now() + cacheTtlMs };
            return { verified: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' };
          }
          return { verified: false, errorCode: 'AUTH_OS_AUTH_CANCELLED' };
        } catch {
          return { verified: false, errorCode: 'AUTH_OS_AUTH_CANCELLED' };
        }
      },
    };
  }

  return {
    isSupported: async () => false,
    verify: async () => ({ verified: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' }),
  };
}
