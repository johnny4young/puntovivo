import { describe, it } from 'node:test';
import { strict as assert } from 'node:assert';
import {
  existsSync,
  mkdtempSync,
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
  isEmergencyRecoveryRequested,
  parseEmergencyRecoveryRequest,
} from '../emergency-recovery/mode.ts';
import { runDesktopEmergencyRecovery } from '../emergency-recovery/run.ts';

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
        writeStdout: chunk => chunks.push(chunk),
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
});
