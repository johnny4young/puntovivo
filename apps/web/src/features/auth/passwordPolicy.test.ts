import { describe, expect, it } from 'vitest';
import { PASSWORD_POLICY_PRESETS } from '@puntovivo/shared/password-policy';
import { getPasswordRequirementKey } from './passwordPolicy';

describe('password policy', () => {
  it('accepts a 4-character password under the flexible default policy', () => {
    expect(getPasswordRequirementKey('1990')).toBeNull();
    expect(getPasswordRequirementKey('199')).toBe('minLength');
  });

  it('enforces all character classes when the strict policy is active', () => {
    const strict = PASSWORD_POLICY_PRESETS.strict;
    expect(getPasswordRequirementKey('StrongPassword123!', strict)).toBeNull();
    expect(getPasswordRequirementKey('Short1!', strict)).toBe('minLength');
    expect(getPasswordRequirementKey('StrongPassword123', strict)).toBe('specialCharacter');
  });
});
