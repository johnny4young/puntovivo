import { describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  EMERGENCY_RECOVERY_ARGUMENT,
  EMERGENCY_RECOVERY_ENVIRONMENT_FLAG,
  emergencyRecoveryUsesNativeDialog,
  isEmergencyRecoveryRequested,
  parseEmergencyRecoveryRequest,
  reportEmergencyRecoveryFailure,
  secondInstanceExit,
} from '../emergency-recovery/mode.ts';
import {
  formatDesktopEmergencyRecoveryOutput,
  runDesktopEmergencyRecovery,
} from '../emergency-recovery/run.ts';
import { EMERGENCY_RECOVERY_ENV_FLAG, formatEmergencyRecoveryOutput } from '@puntovivo/server';

describe('desktop emergency recovery CLI mode', () => {
  it('returns null when --issue-recovery-code is not present', () => {
    assert.equal(isEmergencyRecoveryRequested(['puntovivo']), false);
    assert.equal(parseEmergencyRecoveryRequest({ argv: ['puntovivo'], env: {} }), null);
  });

  it('fails closed when authorization env, valid email, or absolute --output is missing', () => {
    assert.throws(
      () =>
        parseEmergencyRecoveryRequest({
          argv: ['puntovivo', EMERGENCY_RECOVERY_ARGUMENT, '--email=owner@store.com'],
          env: {},
        }),
      /PUNTOVIVO_EMERGENCY_RECOVERY=1/
    );

    assert.throws(
      () =>
        parseEmergencyRecoveryRequest({
          argv: ['puntovivo', EMERGENCY_RECOVERY_ARGUMENT, '--email=invalid'],
          env: { [EMERGENCY_RECOVERY_ENVIRONMENT_FLAG]: '1' },
        }),
      /valid administrator email/
    );

    assert.throws(
      () =>
        parseEmergencyRecoveryRequest({
          argv: [
            'puntovivo',
            EMERGENCY_RECOVERY_ARGUMENT,
            '--email=owner@store.com',
            '--output=relative.txt',
          ],
          env: { [EMERGENCY_RECOVERY_ENVIRONMENT_FLAG]: '1' },
        }),
      /absolute file path/
    );

    assert.throws(
      () =>
        parseEmergencyRecoveryRequest({
          argv: ['puntovivo', EMERGENCY_RECOVERY_ARGUMENT, '--email=owner@store.com', '--output'],
          env: { [EMERGENCY_RECOVERY_ENVIRONMENT_FLAG]: '1' },
        }),
      /absolute file path/
    );
  });

  it('parses inline and space-separated arguments', () => {
    const outPath = join(tmpdir(), 'puntovivo-desktop-emerg.txt');
    const parsed = parseEmergencyRecoveryRequest({
      argv: [
        'puntovivo',
        EMERGENCY_RECOVERY_ARGUMENT,
        '--email',
        'Owner@Store.com',
        '--output',
        outPath,
      ],
      env: { [EMERGENCY_RECOVERY_ENVIRONMENT_FLAG]: '1' },
    });
    assert.deepEqual(parsed, { email: 'owner@store.com', outputPath: outPath });
  });

  it('writes 0600 file on success and always stops the embedded server', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-'));
    try {
      const outPath = join(dir, 'code.txt');
      let stopped = 0;
      const chunks: string[] = [];

      const result = await runDesktopEmergencyRecovery({
        request: { email: 'owner@store.com', outputPath: outPath },
        startServer: async () => ({
          issueEmergencyRecoveryCode: async email => ({
            ok: true,
            email,
            code: 'ABCD-EFGH-JKLM-NPQR',
            expiresAt: '2026-12-03T12:15:00.000Z',
            ttlMinutes: 15,
          }),
        }),
        stopServer: async () => {
          stopped += 1;
        },
        writeStdout: async chunk => {
          chunks.push(chunk);
        },
      });

      assert.equal(stopped, 1);
      assert.equal(result.code, 'ABCD-EFGH-JKLM-NPQR');
      assert.equal(existsSync(outPath), true);
      const written = readFileSync(outPath, 'utf8');
      assert.match(written, /ABCD-EFGH-JKLM-NPQR/);
      assert.match(
        chunks.join(''),
        process.platform === 'win32' ? /inherits directory permissions/ : /0600 permissions/
      );
      if (process.platform !== 'win32') {
        assert.equal(statSync(outPath).mode & 0o777, 0o600);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('mirrors the server CLI authorization flag and output format', () => {
    assert.equal(EMERGENCY_RECOVERY_ENVIRONMENT_FLAG, EMERGENCY_RECOVERY_ENV_FLAG);
    const result = {
      email: 'owner@store.com',
      code: 'ABCDE-FGHJK-MNPQR-STVWX',
      expiresAt: '2026-12-03T12:15:00.000Z',
      ttlMinutes: 15,
    };
    assert.equal(
      formatDesktopEmergencyRecoveryOutput(result),
      formatEmergencyRecoveryOutput(result)
    );
  });

  it('exits a second launch with a failure code and one message in emergency mode', () => {
    assert.equal(secondInstanceExit(true).code, 2);
    assert.match(secondInstanceExit(true).message, /Close it before issuing/);
    assert.deepEqual(secondInstanceExit(false), {
      code: 0,
      message: 'Puntovivo is already running for this user; switching to it.\n',
    });
  });

  it('waits for the printed code to flush before stopping the server', async () => {
    const events: string[] = [];
    await runDesktopEmergencyRecovery({
      request: { email: 'owner@store.com', outputPath: null },
      startServer: async () => ({
        issueEmergencyRecoveryCode: async email => ({
          ok: true,
          email,
          code: 'ABCDE-FGHJK-MNPQR-STVWX',
          expiresAt: '2026-12-03T12:15:00.000Z',
          ttlMinutes: 15,
        }),
      }),
      stopServer: async () => {
        events.push('stopped');
      },
      writeStdout: async chunk => {
        await new Promise(resolve => setTimeout(resolve, 20));
        events.push(chunk.includes('ABCDE-FGHJK-MNPQR-STVWX') ? 'flushed' : 'other');
      },
    });
    assert.deepEqual(events, ['flushed', 'stopped']);
  });

  it('refuses an unwritable output directory before issuing a code', async () => {
    if (process.platform === 'win32') return;
    const dir = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-ro-'));
    chmodSync(dir, 0o500);
    let started = 0;
    try {
      await assert.rejects(
        () =>
          runDesktopEmergencyRecovery({
            request: { email: 'owner@store.com', outputPath: join(dir, 'code.txt') },
            startServer: async () => {
              started += 1;
              throw new Error('should not start');
            },
            stopServer: async () => undefined,
          }),
        /not writable/
      );
      assert.equal(started, 0);
    } finally {
      chmodSync(dir, 0o700);
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('never writes an output file on failure and still stops the embedded server', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-fail-'));
    try {
      const outPath = join(dir, 'never-created.txt');
      let stopped = 0;

      await assert.rejects(
        () =>
          runDesktopEmergencyRecovery({
            request: { email: 'missing@store.com', outputPath: outPath },
            startServer: async () => ({
              issueEmergencyRecoveryCode: async () => ({
                ok: false,
                error: 'No active administrator account matches that email address',
              }),
            }),
            stopServer: async () => {
              stopped += 1;
            },
          }),
        /No active administrator/
      );

      assert.equal(stopped, 1);
      assert.equal(existsSync(outPath), false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('refuses existing output files and symlinks before starting the server', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-excl-'));
    try {
      const existing = join(dir, 'existing.txt');
      writeFileSync(existing, 'do-not-overwrite', 'utf8');
      let started = 0;

      await assert.rejects(
        () =>
          runDesktopEmergencyRecovery({
            request: { email: 'owner@store.com', outputPath: existing },
            startServer: async () => {
              started += 1;
              throw new Error('should not start');
            },
            stopServer: async () => undefined,
          }),
        /Refusing to overwrite existing output path/
      );
      assert.equal(started, 0);
      assert.equal(readFileSync(existing, 'utf8'), 'do-not-overwrite');

      if (process.platform !== 'win32') {
        const link = join(dir, 'link.txt');
        symlinkSync(existing, link);
        await assert.rejects(
          () =>
            runDesktopEmergencyRecovery({
              request: { email: 'owner@store.com', outputPath: link },
              startServer: async () => {
                started += 1;
                throw new Error('should not start');
              },
              stopServer: async () => undefined,
            }),
          /Refusing to overwrite existing output path/
        );
        assert.equal(started, 0);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('uses a native dialog only on packaged Windows builds', () => {
    assert.equal(emergencyRecoveryUsesNativeDialog({ platform: 'win32', isPackaged: true }), true);
    assert.equal(
      emergencyRecoveryUsesNativeDialog({ platform: 'win32', isPackaged: false }),
      false
    );
    assert.equal(
      emergencyRecoveryUsesNativeDialog({ platform: 'darwin', isPackaged: true }),
      false
    );
    assert.equal(emergencyRecoveryUsesNativeDialog({ platform: 'linux', isPackaged: true }), false);
  });

  it('reports failures on stderr everywhere and also in a dialog on packaged Windows', () => {
    for (const [platform, isPackaged, dialogs] of [
      ['win32', true, 1],
      ['win32', false, 0],
      ['darwin', true, 0],
      ['linux', true, 0],
    ] as const) {
      const stderr: string[] = [];
      const shown: string[] = [];
      reportEmergencyRecoveryFailure('No active administrator', {
        platform,
        isPackaged,
        writeStderr: chunk => stderr.push(chunk),
        showErrorBox: reason => shown.push(reason),
      });
      assert.deepEqual(stderr, ['[emergency-recovery] No active administrator\n']);
      assert.equal(shown.length, dialogs, `${platform} packaged=${isPackaged}`);
      if (dialogs) assert.equal(shown[0], 'No active administrator');
    }
  });

  function issuingHost() {
    return async () => ({
      issueEmergencyRecoveryCode: async (email: string) => ({
        ok: true as const,
        email,
        code: 'WXYZ-ABCD-EFGH-JKLM',
        expiresAt: '2026-12-04T12:15:00.000Z',
        ttlMinutes: 15,
      }),
    });
  }

  it('saves the code to a private userData file and shows its path on packaged Windows without --output', async () => {
    const userData = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-win-'));
    try {
      const chunks: string[] = [];
      const notices: { outputPath: string; ttlMinutes: number }[] = [];
      await runDesktopEmergencyRecovery({
        request: { email: 'owner@store.com', outputPath: null },
        startServer: issuingHost(),
        stopServer: async () => undefined,
        writeStdout: async chunk => {
          chunks.push(chunk);
        },
        now: () => new Date('2026-12-04T12:00:00.000Z'),
        presentation: {
          platform: 'win32',
          isPackaged: true,
          userDataPath: userData,
          showSaved: async notice => {
            notices.push(notice);
          },
        },
      });

      const expectedPath = join(userData, 'emergency-recovery-code-2026-12-04T12-00-00-000Z.txt');
      assert.match(readFileSync(expectedPath, 'utf8'), /WXYZ-ABCD-EFGH-JKLM/);
      assert.deepEqual(notices, [
        { outputPath: expectedPath, expiresAt: '2026-12-04T12:15:00.000Z', ttlMinutes: 15 },
      ]);
      // Neither the console nor the dialog carries the code itself.
      assert.doesNotMatch(chunks.join(''), /WXYZ-ABCD-EFGH-JKLM/);
      assert.ok(chunks.join('').includes(expectedPath));
      if (process.platform !== 'win32') {
        assert.equal(statSync(expectedPath).mode & 0o777, 0o600);
      }
    } finally {
      rmSync(userData, { recursive: true, force: true });
    }
  });

  it('keeps an explicit --output on packaged Windows and still shows the dialog', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-win-out-'));
    try {
      const outPath = join(dir, 'chosen.txt');
      const notices: string[] = [];
      await runDesktopEmergencyRecovery({
        request: { email: 'owner@store.com', outputPath: outPath },
        startServer: issuingHost(),
        stopServer: async () => undefined,
        writeStdout: async () => undefined,
        presentation: {
          platform: 'win32',
          isPackaged: true,
          userDataPath: join(dir, 'unused-user-data'),
          showSaved: async notice => {
            notices.push(notice.outputPath);
          },
        },
      });
      assert.deepEqual(notices, [outPath]);
      assert.match(readFileSync(outPath, 'utf8'), /WXYZ-ABCD-EFGH-JKLM/);
      assert.equal(existsSync(join(dir, 'unused-user-data')), false);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  for (const [platform, isPackaged] of [
    ['darwin', true],
    ['linux', true],
    ['win32', false],
  ] as const) {
    it(`prints the code and shows no dialog on ${platform} (packaged=${isPackaged})`, async () => {
      const userData = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-console-'));
      try {
        const chunks: string[] = [];
        let dialogs = 0;
        await runDesktopEmergencyRecovery({
          request: { email: 'owner@store.com', outputPath: null },
          startServer: issuingHost(),
          stopServer: async () => undefined,
          writeStdout: async chunk => {
            chunks.push(chunk);
          },
          presentation: {
            platform,
            isPackaged,
            userDataPath: userData,
            showSaved: async () => {
              dialogs += 1;
            },
          },
        });
        assert.match(chunks.join(''), /Code:\s+WXYZ-ABCD-EFGH-JKLM/);
        assert.equal(dialogs, 0);
        assert.deepEqual(readdirSync(userData), []);
      } finally {
        rmSync(userData, { recursive: true, force: true });
      }
    });
  }

  it('stops the server before showing the dialog so the database is released while it waits', async () => {
    const userData = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-emerg-order-'));
    try {
      const events: string[] = [];
      await runDesktopEmergencyRecovery({
        request: { email: 'owner@store.com', outputPath: null },
        startServer: issuingHost(),
        stopServer: async () => {
          events.push('stopped');
        },
        writeStdout: async () => undefined,
        presentation: {
          platform: 'win32',
          isPackaged: true,
          userDataPath: userData,
          showSaved: async () => {
            events.push('dialog');
          },
        },
      });
      assert.deepEqual(events, ['stopped', 'dialog']);
    } finally {
      rmSync(userData, { recursive: true, force: true });
    }
  });
});
