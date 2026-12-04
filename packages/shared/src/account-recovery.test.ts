import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_ACCOUNT_RECOVERY_POLICY,
  extractRecoveryCodesFromText,
  formatRecoveryCode,
  formatRecoveryCodesFile,
  isValidRecoveryCode,
  normalizeAccountRecoveryPolicy,
  normalizeRecoveryCode,
  recoveryGuardrailBlocks,
  recoveryGuardrailBlocksFirstStaff,
  RECOVERY_CODE_BATCH_SIZE,
  RECOVERY_CODE_FILE_MAX_BYTES,
} from './account-recovery.ts';

describe('account-recovery shared helpers', () => {
  it('normalizes separators, casing and look-alike characters', () => {
    assert.equal(normalizeRecoveryCode(' ab0o1-il2c3 '), 'AB001112C3');
    assert.equal(formatRecoveryCode('ab0o1 il2c3 45678 9abcd'), 'AB001-112C3-45678-9ABCD');
  });

  it('rejects codes with invalid length or forbidden U character', () => {
    assert.equal(isValidRecoveryCode('23456-789AB-CDEFG-HJKMN'), true);
    assert.equal(isValidRecoveryCode('23456-789AB-CDEFG-HJKMU'), false);
    assert.equal(isValidRecoveryCode('23456-789AB'), false);
  });

  it('extracts unique grouped and compact codes from downloaded backup files', () => {
    const file = formatRecoveryCodesFile({
      heading: 'Códigos de recuperación de Puntovivo',
      codes: ['23456-789AB-CDEFG-HJKMN', 'PQRST-VWXYZ-01234-56789'],
      email: 'dueno@tienda.com',
      date: '2026-12-03',
      note: 'Cada código sirve una sola vez.',
    });

    assert.deepEqual(extractRecoveryCodesFromText(file), [
      '23456-789AB-CDEFG-HJKMN',
      'PQRST-VWXYZ-01234-56789',
    ]);
  });

  it('handles CRLF, look-alikes, compact codes and deduplicates', () => {
    const raw = [
      'saved these codes today',
      '1. ab0o1-il2c3-45678-9abcd',
      '2. AB001-112C3-45678-9ABCD',
      '3. PQRSTVWXYZ0123456789',
      '4. 12345 6789A BCDEF GHJKM',
      'email: owner@example.com',
      'not-a-code-UUUUU-UUUUU-UUUUU-UUUUU',
    ].join('\r\n');

    assert.deepEqual(extractRecoveryCodesFromText(raw), [
      'AB001-112C3-45678-9ABCD',
      'PQRST-VWXYZ-01234-56789',
      '12345-6789A-BCDEF-GHJKM',
    ]);
  });

  it('bounds scanned input size and batch size constant', () => {
    assert.equal(RECOVERY_CODE_BATCH_SIZE, 5);
    const huge = `${'x'.repeat(RECOVERY_CODE_FILE_MAX_BYTES + 100)}\n23456-789AB-CDEFG-HJKMN`;
    assert.deepEqual(extractRecoveryCodesFromText(huge), []);
  });

  it('normalizes account recovery policy with opt-in OS auth defaulting to false', () => {
    assert.deepEqual(DEFAULT_ACCOUNT_RECOVERY_POLICY, { allowOsAuth: false });
    assert.deepEqual(normalizeAccountRecoveryPolicy(undefined), { allowOsAuth: false });
    assert.deepEqual(normalizeAccountRecoveryPolicy(null), { allowOsAuth: false });
    assert.deepEqual(normalizeAccountRecoveryPolicy({ allowOsAuth: 'true' }), {
      allowOsAuth: false,
    });
    assert.deepEqual(normalizeAccountRecoveryPolicy({ allowOsAuth: true }), {
      allowOsAuth: true,
    });
  });

  it('blocks staff only next to a single active admin without confirmed codes', () => {
    const blocks = (activeUserCount: number, activeAdminCount: number, hasConfirmedCode: boolean) =>
      recoveryGuardrailBlocks({ activeUserCount, activeAdminCount, hasConfirmedCode });
    assert.equal(blocks(2, 1, false), true);
    assert.equal(blocks(3, 1, false), true);
    assert.equal(blocks(2, 1, true), false);
    assert.equal(blocks(1, 1, false), false);
    assert.equal(blocks(3, 2, false), false);
    assert.equal(blocks(2, 0, false), false);
  });

  it('gates creation only for the first staff account next to a lone admin', () => {
    const first = (activeUserCount: number, activeAdminCount: number, hasConfirmedCode: boolean) =>
      recoveryGuardrailBlocksFirstStaff({ activeUserCount, activeAdminCount, hasConfirmedCode });
    assert.equal(first(1, 1, false), true);
    assert.equal(first(1, 1, true), false);
    assert.equal(first(2, 1, false), false);
    assert.equal(first(1, 0, false), false);
  });
});
