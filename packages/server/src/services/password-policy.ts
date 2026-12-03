/**
 * Per-tenant password policy settings and enforcement.
 *
 * Reads and writes `tenants.settings.passwordPolicy` using the same
 * defensive merge + audit-log transaction pattern as `cash-close-settings.ts`.
 *
 * @module services/password-policy
 */

import { and, eq, sql } from 'drizzle-orm';
import {
  arePasswordPoliciesEqual,
  DEFAULT_PASSWORD_POLICY,
  evaluatePasswordExpiration,
  getPasswordViolations,
  isValidPasswordExpirationDays,
  normalizePasswordPolicy,
  PASSWORD_MAX_LENGTH,
  type PasswordPolicy,
  type PasswordRequirementKey,
} from '@puntovivo/shared/password-policy';

import type { DatabaseInstance } from '../db/index.js';
import { tenants, userPasswordMetadata } from '../db/schema.js';
import { throwServerError } from '../lib/errorCodes.js';
import { readTenantSettingsRow } from './tenant-settings-read.js';

export { DEFAULT_PASSWORD_POLICY, type PasswordPolicy };

export function formatPasswordViolationMessages(
  violations: readonly PasswordRequirementKey[],
  policy: PasswordPolicy
): string[] {
  return violations.map(violation => {
    switch (violation) {
      case 'minLength':
        return `Password must be at least ${policy.minLength} characters`;
      case 'maxLength':
        return `Password must be at most ${PASSWORD_MAX_LENGTH} characters`;
      case 'uppercase':
        return 'Password must contain at least one uppercase letter';
      case 'lowercase':
        return 'Password must contain at least one lowercase letter';
      case 'number':
        return 'Password must contain at least one number';
      case 'specialCharacter':
        return 'Password must contain at least one special character';
    }
  });
}

export function validatePasswordAgainstPolicy(
  password: string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): { valid: boolean; violations: PasswordRequirementKey[]; errors: string[] } {
  const violations = getPasswordViolations(password, policy);
  return {
    valid: violations.length === 0,
    violations,
    errors: formatPasswordViolationMessages(violations, policy),
  };
}

export function assertPasswordMeetsPolicy(
  password: string,
  policy: PasswordPolicy = DEFAULT_PASSWORD_POLICY
): void {
  const result = validatePasswordAgainstPolicy(password, policy);
  if (result.valid) return;
  throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'AUTH_PASSWORD_POLICY',
    message: `Password does not meet security requirements: ${result.errors.join(', ')}`,
    details: {
      errors: result.errors,
      violations: result.violations,
      policy,
    },
  });
}

/** Synchronous reader for callers inside a Drizzle SQLite transaction or middleware. */
export function resolvePasswordPolicySync(db: DatabaseInstance, tenantId: string): PasswordPolicy {
  const tenant = readTenantSettingsRow(db, tenantId);
  const blob = (tenant?.settings ?? {}) as Record<string, unknown>;
  return normalizePasswordPolicy(blob.passwordPolicy);
}

/** Sibling of `passwordPolicy` in tenant settings; set when expiration goes from off to on. */
export const PASSWORD_EXPIRATION_STARTED_AT_KEY = 'passwordExpirationStartedAt';

/**
 * Hot-path reader for `protectedProcedure` middleware: extracts only the
 * enforcement fields inside SQLite so every authenticated request avoids
 * transferring and JSON-parsing the full `tenants.settings` blob.
 */
function readTenantPasswordEnforcementSync(
  db: DatabaseInstance,
  tenantId: string
): {
  expirationDays: number | null;
  startedAt: string | null;
  requireChangeAfterAdminSet: boolean;
} {
  const row = db
    .select({
      expirationDays: sql<unknown>`json_extract(${tenants.settings}, '$.passwordPolicy.expirationDays')`,
      requireChangeAfterAdminSet: sql<unknown>`json_extract(${tenants.settings}, '$.passwordPolicy.requireChangeAfterAdminSet')`,
      startedAt: sql<unknown>`json_extract(${tenants.settings}, '$.passwordExpirationStartedAt')`,
    })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  return {
    expirationDays: isValidPasswordExpirationDays(row?.expirationDays) ? row.expirationDays : null,
    startedAt: typeof row?.startedAt === 'string' ? row.startedAt : null,
    // json_extract yields 1/0 for JSON booleans.
    requireChangeAfterAdminSet: row?.requireChangeAfterAdminSet === 1,
  };
}

export interface PasswordChangeState {
  expired: boolean;
  expiresAt: string | null;
  /** An administrator assigned the password and the tenant requires users to replace it. */
  mustChange: boolean;
}

const NO_PASSWORD_CHANGE: PasswordChangeState = {
  expired: false,
  expiresAt: null,
  mustChange: false,
};

/** Single evaluation shared by the request guard and `auth.me`. */
export function resolvePasswordChangeStateSync(
  db: DatabaseInstance,
  args: {
    userId: string;
    tenantId: string;
    authMethod?: string | undefined;
    readCreatedAt: () => string | null | undefined;
  }
): PasswordChangeState {
  // Staff who switched in by PIN never type their account password at the till.
  if (args.authMethod === 'staff_pin') return NO_PASSWORD_CHANGE;
  const enforcement = readTenantPasswordEnforcementSync(db, args.tenantId);
  if (enforcement.expirationDays === null && !enforcement.requireChangeAfterAdminSet) {
    return NO_PASSWORD_CHANGE;
  }
  const metadata = db
    .select({
      passwordChangedAt: userPasswordMetadata.passwordChangedAt,
      mustChangePassword: userPasswordMetadata.mustChangePassword,
    })
    .from(userPasswordMetadata)
    .where(
      and(
        eq(userPasswordMetadata.userId, args.userId),
        eq(userPasswordMetadata.tenantId, args.tenantId)
      )
    )
    .get();
  const expiration = evaluatePasswordExpiration({
    passwordChangedAt: metadata?.passwordChangedAt ?? null,
    createdAt: metadata ? null : (args.readCreatedAt() ?? null),
    expirationStartedAt: enforcement.startedAt,
    expirationDays: enforcement.expirationDays,
  });
  return {
    ...expiration,
    mustChange: enforcement.requireChangeAfterAdminSet && metadata?.mustChangePassword === true,
  };
}

/** `mustChange` marks a password an administrator assigned; any other change clears it. */
export function recordPasswordChangedAt(
  db: Pick<DatabaseInstance, 'insert'>,
  args: { userId: string; tenantId: string; changedAt: string; mustChange?: boolean }
): void {
  const mustChangePassword = args.mustChange ?? false;
  db.insert(userPasswordMetadata)
    .values({
      userId: args.userId,
      tenantId: args.tenantId,
      passwordChangedAt: args.changedAt,
      mustChangePassword,
    })
    .onConflictDoUpdate({
      target: userPasswordMetadata.userId,
      set: { passwordChangedAt: args.changedAt, mustChangePassword },
    })
    .run();
}

export async function resolvePasswordPolicy(
  db: DatabaseInstance,
  tenantId: string
): Promise<PasswordPolicy> {
  return resolvePasswordPolicySync(db, tenantId);
}

export function writePasswordPolicySync(
  db: DatabaseInstance,
  tenantId: string,
  patch: Partial<PasswordPolicy>
): { before: PasswordPolicy; after: PasswordPolicy; changed: boolean } {
  const tenant = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const settings = (tenant?.settings ?? {}) as Record<string, unknown>;
  const before = normalizePasswordPolicy(settings.passwordPolicy);
  const after = normalizePasswordPolicy({
    ...before,
    ...patch,
  });
  const changed = !arePasswordPoliciesEqual(before, after);
  if (!changed) return { before, after: before, changed: false };

  const now = new Date().toISOString();
  settings.passwordPolicy = after;
  // Turning expiration on starts every account's window now instead of expiring old passwords at once.
  if (after.expirationDays === null) delete settings[PASSWORD_EXPIRATION_STARTED_AT_KEY];
  else if (before.expirationDays === null) settings[PASSWORD_EXPIRATION_STARTED_AT_KEY] = now;
  db.update(tenants).set({ settings, updatedAt: now }).where(eq(tenants.id, tenantId)).run();

  return { before, after, changed: true };
}
