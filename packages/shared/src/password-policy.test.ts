import assert from 'node:assert/strict';
import test from 'node:test';

import {
  arePasswordPoliciesEqual,
  DEFAULT_PASSWORD_POLICY,
  evaluatePasswordExpiration,
  getFirstPasswordViolation,
  getPasswordViolations,
  matchPasswordPolicyPreset,
  normalizePasswordPolicy,
  PASSWORD_MAX_LENGTH,
  PASSWORD_POLICY_PRESETS,
} from './password-policy.ts';

test('default policy allows a 4-character offline test password such as a birth year', () => {
  assert.deepEqual(DEFAULT_PASSWORD_POLICY, {
    minLength: 4,
    requireUppercase: false,
    requireLowercase: false,
    requireNumber: false,
    requireSpecialChar: false,
    expirationDays: null,
    requireChangeAfterAdminSet: false,
  });
  assert.deepEqual(getPasswordViolations('1990'), []);
  assert.equal(getFirstPasswordViolation('1990'), null);
  assert.deepEqual(getPasswordViolations('199'), ['minLength']);
});

test('presets cannot be mutated through the shared default reference', () => {
  assert.throws(() => {
    (DEFAULT_PASSWORD_POLICY as { minLength: number }).minLength = 8;
  }, TypeError);
  assert.equal(PASSWORD_POLICY_PRESETS.flexible.minLength, 4);
});

test('enforces configured complexity requirements and max length', () => {
  const strict = PASSWORD_POLICY_PRESETS.strict;
  assert.deepEqual(getPasswordViolations('short', strict), [
    'minLength',
    'uppercase',
    'number',
    'specialCharacter',
  ]);
  assert.deepEqual(getPasswordViolations('ValidPass123!', strict), []);
  assert.deepEqual(getPasswordViolations('a'.repeat(PASSWORD_MAX_LENGTH + 1)), ['maxLength']);
});

test('normalizes missing or out-of-range settings safely back to defaults', () => {
  assert.deepEqual(normalizePasswordPolicy(null), DEFAULT_PASSWORD_POLICY);
  assert.deepEqual(normalizePasswordPolicy([]), DEFAULT_PASSWORD_POLICY);
  assert.deepEqual(
    normalizePasswordPolicy({
      minLength: 2,
      requireUppercase: 'yes',
      requireNumber: true,
      expirationDays: 0,
    }),
    {
      ...DEFAULT_PASSWORD_POLICY,
      requireNumber: true,
    }
  );
  assert.deepEqual(
    normalizePasswordPolicy({
      minLength: 10,
      requireUppercase: true,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: false,
      expirationDays: 90,
      requireChangeAfterAdminSet: true,
    }),
    {
      minLength: 10,
      requireUppercase: true,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: false,
      expirationDays: 90,
      requireChangeAfterAdminSet: true,
    }
  );
});

test('matches presets and detects custom combinations', () => {
  assert.equal(matchPasswordPolicyPreset(PASSWORD_POLICY_PRESETS.flexible), 'flexible');
  assert.equal(matchPasswordPolicyPreset(PASSWORD_POLICY_PRESETS.standard), 'standard');
  assert.equal(matchPasswordPolicyPreset(PASSWORD_POLICY_PRESETS.strict), 'strict');
  assert.equal(
    matchPasswordPolicyPreset({ ...PASSWORD_POLICY_PRESETS.flexible, minLength: 6 }),
    null
  );
  assert.equal(
    arePasswordPoliciesEqual(PASSWORD_POLICY_PRESETS.flexible, DEFAULT_PASSWORD_POLICY),
    true
  );
});

test('evaluates password expiration from passwordChangedAt with createdAt fallback', () => {
  const now = new Date('2026-12-03T12:00:00.000Z');
  assert.deepEqual(
    evaluatePasswordExpiration({
      passwordChangedAt: '2026-01-01T00:00:00.000Z',
      expirationDays: null,
      now,
    }),
    { expired: false, expiresAt: null }
  );

  const fresh = evaluatePasswordExpiration({
    passwordChangedAt: '2026-11-20T12:00:00.000Z',
    expirationDays: 30,
    now,
  });
  assert.equal(fresh.expired, false);
  assert.equal(fresh.expiresAt, '2026-12-20T12:00:00.000Z');

  const expired = evaluatePasswordExpiration({
    passwordChangedAt: null,
    createdAt: '2026-09-01T12:00:00.000Z',
    expirationDays: 90,
    now,
  });
  assert.equal(expired.expired, true);
  assert.equal(expired.expiresAt, '2026-11-30T12:00:00.000Z');

  const sqliteDefault = evaluatePasswordExpiration({
    passwordChangedAt: '2026-11-20 12:00:00',
    expirationDays: 30,
    now,
  });
  assert.equal(sqliteDefault.expiresAt, '2026-12-20T12:00:00.000Z');

  const graceFromEnablement = evaluatePasswordExpiration({
    passwordChangedAt: null,
    createdAt: '2026-01-01T00:00:00.000Z',
    expirationStartedAt: '2026-11-25T00:00:00.000Z',
    expirationDays: 30,
    now,
  });
  assert.equal(graceFromEnablement.expired, false);
  assert.equal(graceFromEnablement.expiresAt, '2026-12-25T00:00:00.000Z');
});
