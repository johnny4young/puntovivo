export const PASSWORD_MIN_LENGTH_FLOOR = 4;
export const PASSWORD_MIN_LENGTH_CEILING = 64;
export const PASSWORD_MAX_LENGTH = 128;
export const PASSWORD_EXPIRATION_MIN_DAYS = 1;
export const PASSWORD_EXPIRATION_MAX_DAYS = 3650;

export const PASSWORD_POLICY_PRESET_IDS = ['flexible', 'standard', 'strict'] as const;
export type PasswordPolicyPresetId = (typeof PASSWORD_POLICY_PRESET_IDS)[number];

export interface PasswordPolicy {
  minLength: number;
  requireUppercase: boolean;
  requireLowercase: boolean;
  requireNumber: boolean;
  requireSpecialChar: boolean;
  expirationDays: number | null;
  /** Passwords an administrator assigns (new account or reset) must be changed at next sign-in. */
  requireChangeAfterAdminSet: boolean;
}

export type PasswordRequirementKey =
  'minLength' | 'maxLength' | 'uppercase' | 'lowercase' | 'number' | 'specialCharacter';

// Frozen: the default is shared by reference across every caller in the process.
export const PASSWORD_POLICY_PRESETS: Readonly<Record<PasswordPolicyPresetId, PasswordPolicy>> =
  Object.freeze({
    flexible: Object.freeze({
      minLength: 4,
      requireUppercase: false,
      requireLowercase: false,
      requireNumber: false,
      requireSpecialChar: false,
      expirationDays: null,
      requireChangeAfterAdminSet: false,
    }),
    standard: Object.freeze({
      minLength: 8,
      requireUppercase: false,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: false,
      expirationDays: null,
      requireChangeAfterAdminSet: false,
    }),
    strict: Object.freeze({
      minLength: 12,
      requireUppercase: true,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: true,
      expirationDays: 90,
      requireChangeAfterAdminSet: true,
    }),
  });

export const DEFAULT_PASSWORD_POLICY: PasswordPolicy = PASSWORD_POLICY_PRESETS.flexible;

const MS_PER_DAY = 86_400_000;

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

export function isValidPasswordMinLength(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isInteger(value) &&
    value >= PASSWORD_MIN_LENGTH_FLOOR &&
    value <= PASSWORD_MIN_LENGTH_CEILING
  );
}

export function isValidPasswordExpirationDays(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isInteger(value) &&
    value >= PASSWORD_EXPIRATION_MIN_DAYS &&
    value <= PASSWORD_EXPIRATION_MAX_DAYS
  );
}

/** Normalize an untyped tenant settings blob into a total, safe PasswordPolicy. */
export function normalizePasswordPolicy(raw: unknown): PasswordPolicy {
  const record = asRecord(raw);
  if (!record) return { ...DEFAULT_PASSWORD_POLICY };

  const minLength = isValidPasswordMinLength(record.minLength)
    ? record.minLength
    : DEFAULT_PASSWORD_POLICY.minLength;
  const requireUppercase =
    typeof record.requireUppercase === 'boolean'
      ? record.requireUppercase
      : DEFAULT_PASSWORD_POLICY.requireUppercase;
  const requireLowercase =
    typeof record.requireLowercase === 'boolean'
      ? record.requireLowercase
      : DEFAULT_PASSWORD_POLICY.requireLowercase;
  const requireNumber =
    typeof record.requireNumber === 'boolean'
      ? record.requireNumber
      : DEFAULT_PASSWORD_POLICY.requireNumber;
  const requireSpecialChar =
    typeof record.requireSpecialChar === 'boolean'
      ? record.requireSpecialChar
      : DEFAULT_PASSWORD_POLICY.requireSpecialChar;
  const expirationDays =
    record.expirationDays === null
      ? null
      : isValidPasswordExpirationDays(record.expirationDays)
        ? record.expirationDays
        : DEFAULT_PASSWORD_POLICY.expirationDays;
  const requireChangeAfterAdminSet =
    typeof record.requireChangeAfterAdminSet === 'boolean'
      ? record.requireChangeAfterAdminSet
      : DEFAULT_PASSWORD_POLICY.requireChangeAfterAdminSet;

  return {
    minLength,
    requireUppercase,
    requireLowercase,
    requireNumber,
    requireSpecialChar,
    expirationDays,
    requireChangeAfterAdminSet,
  };
}

export function arePasswordPoliciesEqual(a: PasswordPolicy, b: PasswordPolicy): boolean {
  return (
    a.minLength === b.minLength &&
    a.requireUppercase === b.requireUppercase &&
    a.requireLowercase === b.requireLowercase &&
    a.requireNumber === b.requireNumber &&
    a.requireSpecialChar === b.requireSpecialChar &&
    a.expirationDays === b.expirationDays &&
    a.requireChangeAfterAdminSet === b.requireChangeAfterAdminSet
  );
}

export function matchPasswordPolicyPreset(policy: PasswordPolicy): PasswordPolicyPresetId | null {
  for (const id of PASSWORD_POLICY_PRESET_IDS) {
    if (arePasswordPoliciesEqual(policy, PASSWORD_POLICY_PRESETS[id])) {
      return id;
    }
  }
  return null;
}

export function getPasswordViolations(
  password: string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): PasswordRequirementKey[] {
  const violations: PasswordRequirementKey[] = [];

  if (password.length < policy.minLength) {
    violations.push('minLength');
  }
  if (password.length > PASSWORD_MAX_LENGTH) {
    violations.push('maxLength');
  }
  if (policy.requireUppercase && !/[A-Z]/.test(password)) {
    violations.push('uppercase');
  }
  if (policy.requireLowercase && !/[a-z]/.test(password)) {
    violations.push('lowercase');
  }
  if (policy.requireNumber && !/[0-9]/.test(password)) {
    violations.push('number');
  }
  if (policy.requireSpecialChar && !/[^A-Za-z0-9]/.test(password)) {
    violations.push('specialCharacter');
  }

  return violations;
}

export function getFirstPasswordViolation(
  password: string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): PasswordRequirementKey | null {
  return getPasswordViolations(password, policy)[0] ?? null;
}

export interface PasswordExpirationEvaluation {
  expired: boolean;
  expiresAt: string | null;
}

// SQLite `datetime('now')` defaults carry no zone; read them as UTC, not local time.
function parseStoredTimestamp(value: string | null | undefined): number {
  if (!value) return Number.NaN;
  return Date.parse(
    /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/.test(value) ? `${value.replace(' ', 'T')}Z` : value
  );
}

export function evaluatePasswordExpiration(input: {
  passwordChangedAt?: string | null;
  createdAt?: string | null;
  /** When the tenant turned expiration on: no password expires sooner than one window after it. */
  expirationStartedAt?: string | null;
  expirationDays: number | null;
  now?: Date;
}): PasswordExpirationEvaluation {
  if (!isValidPasswordExpirationDays(input.expirationDays)) {
    return { expired: false, expiresAt: null };
  }

  const changedMs = parseStoredTimestamp(input.passwordChangedAt ?? input.createdAt);
  if (!Number.isFinite(changedMs)) {
    return { expired: false, expiresAt: null };
  }
  const startedMs = parseStoredTimestamp(input.expirationStartedAt);
  const baseMs = Number.isFinite(startedMs) ? Math.max(changedMs, startedMs) : changedMs;

  const expiresAtMs = baseMs + input.expirationDays * MS_PER_DAY;
  const nowMs = (input.now ?? new Date()).getTime();
  return {
    expired: nowMs >= expiresAtMs,
    expiresAt: new Date(expiresAtMs).toISOString(),
  };
}
