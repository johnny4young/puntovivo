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

/**
 * Hot-path reader for `protectedProcedure` middleware: extracts only
 * `expirationDays` inside SQLite so every authenticated request avoids
 * transferring and JSON-parsing the full `tenants.settings` blob.
 */
export function readTenantPasswordExpirationDaysSync(
  db: DatabaseInstance,
  tenantId: string
): number | null {
  const row = db
    .select({
      expirationDays: sql<unknown>`json_extract(${tenants.settings}, '$.passwordPolicy.expirationDays')`,
    })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  return isValidPasswordExpirationDays(row?.expirationDays) ? row.expirationDays : null;
}

export function readPasswordChangedAtSync(
  db: DatabaseInstance,
  userId: string,
  tenantId: string
): string | null {
  const row = db
    .select({ passwordChangedAt: userPasswordMetadata.passwordChangedAt })
    .from(userPasswordMetadata)
    .where(
      and(eq(userPasswordMetadata.userId, userId), eq(userPasswordMetadata.tenantId, tenantId))
    )
    .get();
  return row?.passwordChangedAt ?? null;
}

export function recordPasswordChangedAt(
  db: Pick<DatabaseInstance, 'insert'>,
  args: { userId: string; tenantId: string; changedAt: string }
): void {
  db.insert(userPasswordMetadata)
    .values({
      userId: args.userId,
      tenantId: args.tenantId,
      passwordChangedAt: args.changedAt,
    })
    .onConflictDoUpdate({
      target: userPasswordMetadata.userId,
      set: { passwordChangedAt: args.changedAt },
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

  settings.passwordPolicy = after;
  db.update(tenants)
    .set({ settings, updatedAt: new Date().toISOString() })
    .where(eq(tenants.id, tenantId))
    .run();

  return { before, after, changed: true };
}
