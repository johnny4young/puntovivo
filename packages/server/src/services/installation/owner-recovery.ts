import { and, eq, isNotNull } from 'drizzle-orm';
import {
  normalizeAccountRecoveryPolicy,
  type AccountRecoveryPolicy,
} from '@puntovivo/shared/account-recovery';
import { DEFAULT_PASSWORD_POLICY, type PasswordPolicy } from '@puntovivo/shared/password-policy';
import type { DatabaseInstance } from '../../db/index.js';
import { accountRecoveryCodes, tenants, users } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { hashPasswordSecurely } from '../../security/passwords.js';
import { registerSuccess as registerLoginSuccess } from '../../security/loginRateLimit.js';
import { applyRecoveredPassword } from '../../security/accountRecovery.js';
import { localOwnerRecoveryInput } from '../../trpc/schemas/auth.js';
import { writeAuditLog } from '../audit-logs.js';
import { assertPasswordMeetsPolicy, resolvePasswordPolicySync } from '../password-policy.js';

export type LocalOwnerRecoveryStatus =
  | { available: false }
  | { available: true; passwordPolicy: PasswordPolicy };

export type OsAuthRecoveryStatus =
  | { enabled: false }
  | { enabled: true; passwordPolicy: PasswordPolicy };

/** Process-owned capability; only privileged launchers may call it, never HTTP handlers. */
export interface LocalOwnerRecoveryController {
  isAvailable: () => boolean;
  getStatus: () => LocalOwnerRecoveryStatus;
  recover: (input: unknown) => Promise<{ recovered: true }>;
  getOsAuthStatus: () => OsAuthRecoveryStatus;
  recoverWithOsAuth: (input: unknown) => Promise<{ recovered: true }>;
}

type RecoveryReader = Pick<DatabaseInstance, 'select'>;

interface EligibleOwner {
  id: string;
  tenantId: string;
  email: string;
}

export function readAccountRecoveryPolicyFromSettings(settings: unknown): AccountRecoveryPolicy {
  if (typeof settings !== 'object' || settings === null || Array.isArray(settings)) {
    return normalizeAccountRecoveryPolicy(undefined);
  }
  return normalizeAccountRecoveryPolicy((settings as Record<string, unknown>).accountRecovery);
}

/**
 * Sitting at the computer is the only proof an unconfirmed installation can offer,
 * so it only counts when nobody else could be impersonating the owner: one
 * active user, an admin, without any confirmed recovery codes of their own.
 */
function findEligibleOwner(reader: RecoveryReader): EligibleOwner | null {
  const active = reader
    .select({ id: users.id, tenantId: users.tenantId, email: users.email, role: users.role })
    .from(users)
    .where(eq(users.isActive, true))
    .limit(2)
    .all();
  const owner = active.length === 1 ? active[0] : undefined;
  if (!owner || owner.role !== 'admin') return null;
  const tenant = reader
    .select({ isActive: tenants.isActive })
    .from(tenants)
    .where(eq(tenants.id, owner.tenantId))
    .get();
  if (!tenant?.isActive) return null;
  const confirmedCode = reader
    .select({ id: accountRecoveryCodes.id })
    .from(accountRecoveryCodes)
    .where(
      and(
        eq(accountRecoveryCodes.userId, owner.id),
        eq(accountRecoveryCodes.kind, 'standard'),
        isNotNull(accountRecoveryCodes.confirmedAt)
      )
    )
    .limit(1)
    .get();
  return confirmedCode ? null : { id: owner.id, tenantId: owner.tenantId, email: owner.email };
}

function findOsAuthEnabledTenantIds(reader: RecoveryReader): string[] {
  const activeAdmins = reader
    .select({
      tenantId: tenants.id,
      settings: tenants.settings,
    })
    .from(users)
    .innerJoin(tenants, eq(tenants.id, users.tenantId))
    .where(and(eq(users.isActive, true), eq(users.role, 'admin'), eq(tenants.isActive, true)))
    .all();

  const ids = new Set<string>();
  for (const row of activeAdmins) {
    if (readAccountRecoveryPolicyFromSettings(row.settings).allowOsAuth) {
      ids.add(row.tenantId);
    }
  }
  return [...ids];
}

function findOsAuthEligibleAdmin(reader: RecoveryReader, email: string): EligibleOwner | null {
  const target = reader
    .select({
      id: users.id,
      tenantId: users.tenantId,
      email: users.email,
      role: users.role,
      isActive: users.isActive,
      tenantActive: tenants.isActive,
      settings: tenants.settings,
    })
    .from(users)
    .innerJoin(tenants, eq(tenants.id, users.tenantId))
    .where(eq(users.email, email))
    .get();

  if (
    !target ||
    !target.isActive ||
    !target.tenantActive ||
    target.role !== 'admin' ||
    !readAccountRecoveryPolicyFromSettings(target.settings).allowOsAuth
  ) {
    return null;
  }
  return { id: target.id, tenantId: target.tenantId, email: target.email };
}

function unavailable(): never {
  throwServerError({
    trpcCode: 'FORBIDDEN',
    errorCode: 'AUTH_LOCAL_RECOVERY_UNAVAILABLE',
    message: 'This installation cannot reset the owner password from this computer',
  });
}

function osAuthDisabled(): never {
  throwServerError({
    trpcCode: 'FORBIDDEN',
    errorCode: 'AUTH_OS_AUTH_DISABLED',
    message: 'OS authentication recovery is not enabled for this business',
  });
}

export function createLocalOwnerRecovery(db: DatabaseInstance): LocalOwnerRecoveryController {
  let hashing = false;
  let attempts = 0;
  let windowStartedAt = Date.now();

  function assertNotBusy(): void {
    if (Date.now() - windowStartedAt >= 60_000) {
      attempts = 0;
      windowStartedAt = Date.now();
    }
    if (hashing || attempts >= 5) {
      throwServerError({
        trpcCode: 'TOO_MANY_REQUESTS',
        errorCode: 'AUTH_LOCAL_RECOVERY_BUSY',
        message: 'Password recovery is busy; retry shortly',
      });
    }
  }

  return {
    isAvailable: () => findEligibleOwner(db) !== null,
    getStatus: () => {
      const owner = findEligibleOwner(db);
      if (!owner) return { available: false };
      return {
        available: true,
        passwordPolicy: resolvePasswordPolicySync(db, owner.tenantId),
      };
    },
    getOsAuthStatus: () => {
      const tenantIds = findOsAuthEnabledTenantIds(db);
      if (tenantIds.length === 0) return { enabled: false };
      return {
        enabled: true,
        passwordPolicy:
          tenantIds.length === 1
            ? resolvePasswordPolicySync(db, tenantIds[0]!)
            : { ...DEFAULT_PASSWORD_POLICY },
      };
    },
    async recover(input) {
      const parsed = localOwnerRecoveryInput.safeParse(input);
      if (!parsed.success) {
        const policy = parsed.error.issues.some(issue => issue.path[0] === 'newPassword');
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: policy ? 'AUTH_PASSWORD_POLICY' : 'AUTH_LOCAL_RECOVERY_EMAIL_MISMATCH',
          message: 'Enter the owner email and a password that meets the policy',
        });
      }
      assertNotBusy();

      const owner = findEligibleOwner(db);
      if (!owner) unavailable();
      // Policy rejections are input validation, so they must not spend the attempt budget.
      assertPasswordMeetsPolicy(
        parsed.data.newPassword,
        resolvePasswordPolicySync(db, owner.tenantId)
      );
      attempts += 1;
      if (owner.email.toLowerCase() !== parsed.data.email) {
        throwServerError({
          trpcCode: 'UNAUTHORIZED',
          errorCode: 'AUTH_LOCAL_RECOVERY_EMAIL_MISMATCH',
          message: 'This email does not belong to the owner of this installation',
        });
      }

      hashing = true;
      try {
        const passwordHash = await hashPasswordSecurely(parsed.data.newPassword);
        db.transaction(
          tx => {
            if (findEligibleOwner(tx)?.id !== owner.id) unavailable();
            const now = new Date().toISOString();
            if (
              !applyRecoveredPassword(tx, {
                tenantId: owner.tenantId,
                userId: owner.id,
                passwordHash,
                now,
              })
            ) {
              unavailable();
            }
            writeAuditLog({
              tx,
              tenantId: owner.tenantId,
              actorId: owner.id,
              action: 'auth.owner_recovered_locally',
              resourceType: 'user',
              resourceId: owner.id,
            });
          },
          { behavior: 'immediate' }
        );
        registerLoginSuccess(db, owner.email);
        return { recovered: true };
      } finally {
        hashing = false;
      }
    },
    async recoverWithOsAuth(input) {
      const parsed = localOwnerRecoveryInput.safeParse(input);
      if (!parsed.success) {
        const policy = parsed.error.issues.some(issue => issue.path[0] === 'newPassword');
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: policy ? 'AUTH_PASSWORD_POLICY' : 'AUTH_OS_AUTH_EMAIL_MISMATCH',
          message: 'Enter an administrator email and a password that meets the policy',
        });
      }
      assertNotBusy();

      const enabledTenants = findOsAuthEnabledTenantIds(db);
      if (enabledTenants.length === 0) osAuthDisabled();

      // Spend attempt budget uniformly after OS auth succeeded so email existence
      // and tenant password policy cannot be probed at zero budget cost.
      attempts += 1;
      const target = findOsAuthEligibleAdmin(db, parsed.data.email);
      if (!target) {
        throwServerError({
          trpcCode: 'UNAUTHORIZED',
          errorCode: 'AUTH_OS_AUTH_EMAIL_MISMATCH',
          message: 'This email does not belong to an eligible administrator on this computer',
        });
      }

      assertPasswordMeetsPolicy(
        parsed.data.newPassword,
        resolvePasswordPolicySync(db, target.tenantId)
      );

      hashing = true;
      try {
        const passwordHash = await hashPasswordSecurely(parsed.data.newPassword);
        db.transaction(
          tx => {
            if (findOsAuthEligibleAdmin(tx, target.email)?.id !== target.id) osAuthDisabled();
            const now = new Date().toISOString();
            if (
              !applyRecoveredPassword(tx, {
                tenantId: target.tenantId,
                userId: target.id,
                passwordHash,
                now,
                preserveRecoveryCodes: true,
                // Any admin of an opted-in business can be reset here, so the others must hear of it.
                alertAdmins: true,
              })
            ) {
              osAuthDisabled();
            }
            writeAuditLog({
              tx,
              tenantId: target.tenantId,
              actorId: target.id,
              action: 'auth.owner_recovered_via_os_auth',
              resourceType: 'user',
              resourceId: target.id,
            });
          },
          { behavior: 'immediate' }
        );
        registerLoginSuccess(db, target.email);
        return { recovered: true };
      } finally {
        hashing = false;
      }
    },
  };
}
