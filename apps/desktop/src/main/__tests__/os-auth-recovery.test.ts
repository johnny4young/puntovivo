import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import type { PuntovivoServer } from '@puntovivo/server';
import { createServerOperations } from '../server-host/operations.ts';
import { execFile } from 'node:child_process';
import {
  createOsAuthProvider,
  resolveWindowsPowerShellPath,
  WINDOWS_AS_TASK_LOOKUP,
} from '../session/os-auth-prompt.ts';
import { createOwnerRecoveryHandlers } from '../session/owner-recovery.ts';

const DEFAULT_POLICY = {
  minLength: 4,
  requireUppercase: false,
  requireLowercase: false,
  requireNumber: false,
  requireSpecialChar: false,
  expirationDays: null,
};

describe('createOsAuthProvider', () => {
  it('supports macOS Touch ID and maps user cancellation cleanly', async () => {
    const reasons: string[] = [];
    const okProvider = createOsAuthProvider({
      platform: 'darwin',
      systemPreferences: {
        canPromptTouchID: () => true,
        promptTouchID: async reason => {
          reasons.push(reason);
        },
      },
    });
    assert.equal(await okProvider.isSupported(), true);
    assert.deepEqual(await okProvider.verify('Reset password'), { verified: true });
    assert.deepEqual(reasons, ['Reset password']);

    const cancelledProvider = createOsAuthProvider({
      platform: 'darwin',
      systemPreferences: {
        canPromptTouchID: () => true,
        promptTouchID: async () => {
          throw new Error('User cancelled');
        },
      },
    });
    assert.deepEqual(await cancelledProvider.verify('Reset password'), {
      verified: false,
      errorCode: 'AUTH_OS_AUTH_CANCELLED',
    });

    const unavailableProvider = createOsAuthProvider({
      platform: 'darwin',
      systemPreferences: { canPromptTouchID: () => false },
    });
    assert.equal(await unavailableProvider.isSupported(), false);
    assert.deepEqual(await unavailableProvider.verify('Reset password'), {
      verified: false,
      errorCode: 'AUTH_OS_AUTH_UNAVAILABLE',
    });
  });

  it('supports Windows Hello via absolute system PowerShell, -Sta, WinRT enums, and TTL caching', async () => {
    const capturedCalls: Array<{
      file: string;
      args: readonly string[];
      env: NodeJS.ProcessEnv | undefined;
    }> = [];
    let fakeNow = 1_000;
    const winProvider = createOsAuthProvider({
      platform: 'win32',
      env: { SystemRoot: 'C:\\Windows' },
      now: () => fakeNow,
      supportCacheTtlMs: 30_000,
      execFileAsync: async (file, args, opts) => {
        capturedCalls.push({ file, args, env: opts.env });
        if (args.some(a => a.includes('CheckAvailabilityAsync'))) {
          return { stdout: 'Available\r\n', stderr: '' };
        }
        return { stdout: 'Verified\r\n', stderr: '' };
      },
    });

    assert.equal(
      resolveWindowsPowerShellPath({ SystemRoot: 'D:\\Win' }),
      'D:\\Win\\System32\\WindowsPowerShell\\v1.0\\powershell.exe'
    );
    const [first, second] = await Promise.all([
      winProvider.isSupported(),
      winProvider.isSupported(),
    ]);
    assert.equal(first, true);
    assert.equal(second, true);
    assert.equal(await winProvider.isSupported(), true);
    assert.equal(capturedCalls.length, 1);
    assert.equal(
      capturedCalls[0]?.file,
      'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe'
    );
    assert.equal(capturedCalls[0]?.args.includes('-Sta'), true);
    assert.equal(
      capturedCalls[0]?.args.some(a =>
        a.includes(
          'UserConsentVerifierAvailability, Windows.Security.Credentials.UI, ContentType = WindowsRuntime'
        )
      ),
      true
    );

    assert.deepEqual(await winProvider.verify('Reset $(evil) password\nline2'), { verified: true });
    assert.equal(
      capturedCalls[1]?.file,
      'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe'
    );
    assert.equal(capturedCalls[1]?.args.includes('-Sta'), true);
    assert.equal(
      capturedCalls[1]?.args.some(a =>
        a.includes(
          'UserConsentVerificationResult, Windows.Security.Credentials.UI, ContentType = WindowsRuntime'
        )
      ),
      true
    );
    assert.equal(
      capturedCalls[1]?.args.some(arg => arg.includes('$(evil)')),
      false
    );
    assert.equal(capturedCalls[1]?.env?.PUNTOVIVO_OS_AUTH_REASON, 'Reset $(evil) password line2');

    fakeNow += 31_000;
    assert.equal(await winProvider.isSupported(), true);
    assert.equal(capturedCalls.length, 3);

    const cancelledWin = createOsAuthProvider({
      platform: 'win32',
      execFileAsync: async () => ({ stdout: 'Canceled\r\n', stderr: '' }),
    });
    assert.deepEqual(await cancelledWin.verify('Reset'), {
      verified: false,
      errorCode: 'AUTH_OS_AUTH_CANCELLED',
    });
  });

  it('passes the generic AsTask type name to PowerShell without a double-quoted backtick', async () => {
    const scripts: string[] = [];
    const provider = createOsAuthProvider({
      platform: 'win32',
      env: { SystemRoot: 'C:\\Windows' },
      execFileAsync: async (_file, args) => {
        scripts.push(args.at(-1) ?? '');
        return { stdout: 'Available\r\n', stderr: '' };
      },
    });
    await provider.isSupported();
    await provider.verify('Reset');
    assert.equal(scripts.length, 2);
    for (const script of scripts) {
      assert.equal(script.includes(WINDOWS_AS_TASK_LOOKUP), true);
      assert.equal(script.includes("'IAsyncOperation`1'"), true);
      assert.equal(script.includes('"IAsyncOperation`1"'), false);
    }
  });

  it(
    'finds the generic AsTask method under real Windows PowerShell',
    { skip: process.platform !== 'win32' },
    async () => {
      const script = [
        '$ErrorActionPreference = "Stop"',
        'Add-Type -AssemblyName System.Runtime.WindowsRuntime',
        WINDOWS_AS_TASK_LOOKUP,
        'if ($null -eq $asTaskGeneric) { exit 3 }',
        'Write-Output $asTaskGeneric.IsGenericMethodDefinition',
      ].join('; ');
      const stdout = await new Promise<string>((resolve, reject) => {
        execFile(
          resolveWindowsPowerShellPath(),
          ['-NoProfile', '-NonInteractive', '-Sta', '-Command', script],
          { timeout: 60_000, windowsHide: true, encoding: 'utf8' },
          (error, out) => (error ? reject(error) : resolve(String(out)))
        );
      });
      assert.equal(stdout.trim(), 'True');
    }
  );

  it('maps a Touch ID rejection to unavailable once the sensor can no longer prompt', async () => {
    let canPrompt = true;
    const provider = createOsAuthProvider({
      platform: 'darwin',
      systemPreferences: {
        canPromptTouchID: () => canPrompt,
        promptTouchID: async () => {
          canPrompt = false;
          throw new Error('Biometry is locked out');
        },
      },
    });
    assert.deepEqual(await provider.verify('Reset password'), {
      verified: false,
      errorCode: 'AUTH_OS_AUTH_UNAVAILABLE',
    });
  });

  it('fails closed on Linux / unsupported platforms', async () => {
    const linuxProvider = createOsAuthProvider({ platform: 'linux' });
    assert.equal(await linuxProvider.isSupported(), false);
    assert.deepEqual(await linuxProvider.verify('Reset'), {
      verified: false,
      errorCode: 'AUTH_OS_AUTH_UNAVAILABLE',
    });
  });
});

describe('createOwnerRecoveryHandlers with OS auth', () => {
  function makeFixture(opts: {
    osAuthSupported: boolean;
    osAuthEnabled: boolean;
    verifyResult?: { verified: true } | { verified: false; errorCode: 'AUTH_OS_AUTH_CANCELLED' };
  }) {
    const frame = { url: 'puntovivo-app://app/index.html#/login' };
    const sender = { isDestroyed: () => false, mainFrame: frame };
    const window = { isDestroyed: () => false, webContents: sender };
    const event = { sender, senderFrame: frame };
    const serverCalls: unknown[] = [];
    let verifyCalls = 0;

    const server = {
      localOwnerRecovery: {
        isAvailable: () => false,
        getStatus: () => ({ available: false as const }),
        getOsAuthStatus: () =>
          opts.osAuthEnabled
            ? { enabled: true as const, passwordPolicy: DEFAULT_POLICY }
            : { enabled: false as const },
        recover: async () => ({ recovered: true }),
        recoverWithOsAuth: async (input: unknown) => {
          serverCalls.push(input);
          return { recovered: true };
        },
      },
    };

    const handlers = createOwnerRecoveryHandlers({
      getMainWindow: () => window,
      getServerHost: () => createServerOperations(server as unknown as PuntovivoServer),
      isHubClient: false,
      isDev: false,
      webDevServerUrl: 'http://localhost:3000',
      osAuth: {
        isSupported: async () => opts.osAuthSupported,
        verify: async () => {
          verifyCalls += 1;
          return opts.verifyResult ?? { verified: true };
        },
      },
    });

    return { event, handlers, serverCalls, getVerifyCalls: () => verifyCalls };
  }

  it('exposes mode os_auth only when both OS support and tenant opt-in are enabled', async () => {
    const enabled = makeFixture({ osAuthSupported: true, osAuthEnabled: true });
    assert.deepEqual(await enabled.handlers.status(enabled.event), {
      available: true,
      mode: 'os_auth',
      osAuthSupported: true,
      osAuthEnabled: true,
      passwordPolicy: DEFAULT_POLICY,
    });

    const disabled = makeFixture({ osAuthSupported: true, osAuthEnabled: false });
    assert.deepEqual(await disabled.handlers.status(disabled.event), {
      available: false,
      mode: 'none',
      osAuthSupported: true,
      osAuthEnabled: false,
    });

    const unsupported = makeFixture({ osAuthSupported: false, osAuthEnabled: true });
    assert.deepEqual(await unsupported.handlers.status(unsupported.event), {
      available: false,
      mode: 'none',
      osAuthSupported: false,
      osAuthEnabled: true,
    });
  });

  it('verifies OS auth in main BEFORE calling server and blocks when cancelled', async () => {
    const cancelled = makeFixture({
      osAuthSupported: true,
      osAuthEnabled: true,
      verifyResult: { verified: false, errorCode: 'AUTH_OS_AUTH_CANCELLED' },
    });
    const resCancelled = await cancelled.handlers.recoverWithOsAuth(cancelled.event, {
      email: 'owner@store.com',
      newPassword: 'FreshPassword42!',
    });
    assert.deepEqual(resCancelled, { ok: false, errorCode: 'AUTH_OS_AUTH_CANCELLED' });
    assert.equal(cancelled.getVerifyCalls(), 1);
    assert.equal(cancelled.serverCalls.length, 0);

    const verified = makeFixture({
      osAuthSupported: true,
      osAuthEnabled: true,
      verifyResult: { verified: true },
    });
    const payload = { email: 'owner@store.com', newPassword: 'FreshPassword42!' };
    const resOk = await verified.handlers.recoverWithOsAuth(verified.event, payload);
    assert.deepEqual(resOk, { ok: true });
    assert.equal(verified.getVerifyCalls(), 1);
    assert.deepEqual(verified.serverCalls, [payload]);
  });

  it('rejects untrusted frames or disabled policy without prompting OS auth', async () => {
    const disabled = makeFixture({ osAuthSupported: true, osAuthEnabled: false });
    assert.deepEqual(
      await disabled.handlers.recoverWithOsAuth(disabled.event, {
        email: 'owner@store.com',
        newPassword: 'FreshPassword42!',
      }),
      { ok: false, errorCode: 'AUTH_OS_AUTH_DISABLED' }
    );
    assert.equal(disabled.getVerifyCalls(), 0);
    assert.equal(disabled.serverCalls.length, 0);

    const enabled = makeFixture({ osAuthSupported: true, osAuthEnabled: true });
    const badFrameEvent = { ...enabled.event, senderFrame: { url: 'https://evil.example/' } };
    assert.deepEqual(
      await enabled.handlers.recoverWithOsAuth(badFrameEvent, {
        email: 'owner@store.com',
        newPassword: 'FreshPassword42!',
      }),
      { ok: false, errorCode: 'AUTH_OS_AUTH_UNAVAILABLE' }
    );
    assert.equal(enabled.getVerifyCalls(), 0);
  });

  it('prevents concurrent OS-auth prompts via single-flight mutex', async () => {
    let releasePrompt!: () => void;
    const promptBarrier = new Promise<void>(resolve => {
      releasePrompt = resolve;
    });
    let verifyCalls = 0;

    const frame = { url: 'puntovivo-app://app/index.html#/login' };
    const sender = { isDestroyed: () => false, mainFrame: frame };
    const window = { isDestroyed: () => false, webContents: sender };
    const event = { sender, senderFrame: frame };
    const server = {
      localOwnerRecovery: {
        isAvailable: () => false,
        getStatus: () => ({ available: false as const }),
        getOsAuthStatus: () => ({ enabled: true as const, passwordPolicy: DEFAULT_POLICY }),
        recover: async () => ({ recovered: true }),
        recoverWithOsAuth: async () => ({ recovered: true }),
      },
    };
    const handlers = createOwnerRecoveryHandlers({
      getMainWindow: () => window,
      getServerHost: () => createServerOperations(server as unknown as PuntovivoServer),
      isHubClient: false,
      isDev: false,
      webDevServerUrl: 'http://localhost:3000',
      osAuth: {
        isSupported: async () => true,
        verify: async () => {
          verifyCalls += 1;
          await promptBarrier;
          return { verified: true };
        },
      },
    });

    const first = handlers.recoverWithOsAuth(event, {
      email: 'owner@store.com',
      newPassword: 'FreshPassword42!',
    });
    await new Promise(resolve => setTimeout(resolve, 10));
    const second = await handlers.recoverWithOsAuth(event, {
      email: 'owner@store.com',
      newPassword: 'FreshPassword42!',
    });
    assert.deepEqual(second, { ok: false, errorCode: 'AUTH_LOCAL_RECOVERY_BUSY' });
    assert.equal(verifyCalls, 1);

    releasePrompt();
    assert.deepEqual(await first, { ok: true });
  });
});
