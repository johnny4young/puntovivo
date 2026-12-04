import { randomInt } from 'node:crypto';
import { and, eq, isNotNull, isNull, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import {
  normalizeRecoveryCode,
  RECOVERY_CODE_ALPHABET,
  RECOVERY_CODE_BATCH_SIZE,
  RECOVERY_CODE_GROUP_LENGTH,
  RECOVERY_CODE_GROUPS,
  recoveryGuardrailBlocks,
  recoveryGuardrailBlocksFirstStaff,
} from '@puntovivo/shared/account-recovery';
import type { DatabaseInstance } from '../db/index.js';
import { accountRecoveryCodes, devices, userPasswordMetadata, users } from '../db/schema.js';
import { parkDraftsForIdentityChange } from '../application/sales/parkDraftsForIdentityChange.js';
import { createConcurrencyLimit } from '../lib/concurrency-limit.js';
import { throwServerError } from '../lib/errorCodes.js';
import { recordPasswordChangedAt } from '../services/password-policy.js';
import { hashPasswordSecurely } from './passwords.js';
import { revokeRefreshFamiliesForUser } from './refreshTokenFamilies.js';

export { normalizeRecoveryCode, RECOVERY_CODE_BATCH_SIZE };

/** 100 random bits shown once as XXXXX-XXXXX-XXXXX-XXXXX. */
export function generateRecoveryCode(): string {
  return Array.from({ length: RECOVERY_CODE_GROUPS }, () =>
    Array.from(
      { length: RECOVERY_CODE_GROUP_LENGTH },
      () => RECOVERY_CODE_ALPHABET[randomInt(RECOVERY_CODE_ALPHABET.length)]
    ).join('')
  ).join('-');
}

/** Generates a batch of unique recovery codes. */
export function generateRecoveryCodeBatch(count = RECOVERY_CODE_BATCH_SIZE): string[] {
  const seen = new Set<string>();
  const codes: string[] = [];
  while (codes.length < count) {
    const code = generateRecoveryCode();
    if (seen.has(code)) continue;
    seen.add(code);
    codes.push(code);
  }
  return codes;
}

export interface HashedRecoveryCodeEntry {
  id: string;
  codeHash: string;
}

/**
 * Hashes a batch of recovery codes sequentially with Argon2id prior to entering
 * a sync SQLite transaction so peak native memory stays bounded to one hash
 * (64 MiB) on memory-constrained POS hardware.
 */
export async function hashRecoveryCodeBatch(
  codes: readonly string[]
): Promise<HashedRecoveryCodeEntry[]> {
  const entries: HashedRecoveryCodeEntry[] = [];
  for (const code of codes) {
    entries.push({
      id: nanoid(),
      codeHash: await hashPasswordSecurely(normalizeRecoveryCode(code)),
    });
  }
  return entries;
}

/** Replaces every existing recovery code for an admin with a fresh batch inside a transaction. */
export function replaceRecoveryCodeBatch(
  tx: DatabaseInstance,
  args: {
    userId: string;
    tenantId: string;
    entries: readonly HashedRecoveryCodeEntry[];
    now: string;
    confirmedAt: string | null;
  }
): void {
  const { userId, tenantId, entries, now, confirmedAt } = args;
  tx.delete(accountRecoveryCodes)
    .where(
      and(eq(accountRecoveryCodes.userId, userId), eq(accountRecoveryCodes.tenantId, tenantId))
    )
    .run();
  if (entries.length === 0) return;
  tx.insert(accountRecoveryCodes)
    .values(
      entries.map(entry => ({
        id: entry.id,
        userId,
        tenantId,
        codeHash: entry.codeHash,
        kind: 'standard' as const,
        createdAt: now,
        confirmedAt,
        expiresAt: null,
      }))
    )
    .run();
}

// Argon2 shares the 4-thread libuv pool: two recovery slots (64 MiB each) leave the
// rest to sign-in and file I/O, and a short queue keeps a burst from waiting forever.
export const RECOVERY_VERIFICATION_SLOTS = 2;
export const RECOVERY_VERIFICATION_QUEUE = 4;
export const limitRecoveryVerification = createConcurrencyLimit(
  RECOVERY_VERIFICATION_SLOTS,
  RECOVERY_VERIFICATION_QUEUE
);

/** Login rate-limit key for recovery attempts, separate from password failures. */
export function recoveryAttemptKey(email: string): string {
  return `recovery:${email}`;
}

export interface RecoveredPasswordArgs {
  tenantId: string;
  userId: string;
  passwordHash: string;
  now: string;
  /** When set, removes only this matched code and leaves the remaining batch usable. */
  consumedCodeId?: string;
  /** Marks that this recovery used a CLI-issued emergency code so the next login alerts the admin. */
  consumedCodeKind?: 'standard' | 'emergency';
  /** When true (OS-auth recovery), keeps the admin's confirmed standard recovery codes intact. */
  preserveRecoveryCodes?: boolean;
  /** Raises the sign-in notice every admin must acknowledge (emergency codes always do). */
  alertAdmins?: boolean;
}

/**
 * Replaces a forgotten password inside the caller's write transaction and ends
 * every session and device binding the old identity held. When `consumedCodeId`
 * is provided, only that one-use code is removed (and any remaining unconfirmed
 * sibling codes are marked confirmed because the user proved possession). With
 * `preserveRecoveryCodes` only emergency codes are removed; otherwise (local owner
 * recovery) every recovery code for the user is removed.
 */
export function applyRecoveredPassword(tx: DatabaseInstance, args: RecoveredPasswordArgs): boolean {
  const {
    tenantId,
    userId,
    passwordHash,
    now,
    consumedCodeId,
    consumedCodeKind,
    preserveRecoveryCodes,
    alertAdmins,
  } = args;
  const updated = tx
    .update(users)
    .set({
      passwordHash,
      sessionVersion: sql`${users.sessionVersion} + 1`,
      updatedAt: now,
    })
    .where(and(eq(users.id, userId), eq(users.tenantId, tenantId), eq(users.isActive, true)))
    .run();
  if (updated.changes !== 1) return false;
  recordPasswordChangedAt(tx, { userId, tenantId, changedAt: now });

  parkDraftsForIdentityChange(tx, { tenantId, actorId: userId, reason: 'password_change', now });
  tx.update(devices)
    .set({
      activeUserId: null,
      identityVersion: sql`${devices.identityVersion} + 1`,
      updatedAt: now,
    })
    .where(
      and(
        eq(devices.tenantId, tenantId),
        eq(devices.activeUserId, userId),
        eq(devices.isActive, true)
      )
    )
    .run();
  revokeRefreshFamiliesForUser(tx, userId);

  if (consumedCodeId) {
    tx.delete(accountRecoveryCodes)
      .where(
        and(
          eq(accountRecoveryCodes.id, consumedCodeId),
          eq(accountRecoveryCodes.userId, userId),
          eq(accountRecoveryCodes.tenantId, tenantId)
        )
      )
      .run();
    if (consumedCodeKind !== 'emergency') {
      tx.update(accountRecoveryCodes)
        .set({ confirmedAt: now })
        .where(
          and(
            eq(accountRecoveryCodes.userId, userId),
            eq(accountRecoveryCodes.tenantId, tenantId),
            eq(accountRecoveryCodes.kind, 'standard'),
            isNull(accountRecoveryCodes.confirmedAt)
          )
        )
        .run();
    }
  } else if (preserveRecoveryCodes) {
    tx.delete(accountRecoveryCodes)
      .where(
        and(
          eq(accountRecoveryCodes.userId, userId),
          eq(accountRecoveryCodes.tenantId, tenantId),
          eq(accountRecoveryCodes.kind, 'emergency')
        )
      )
      .run();
  } else {
    tx.delete(accountRecoveryCodes)
      .where(
        and(eq(accountRecoveryCodes.userId, userId), eq(accountRecoveryCodes.tenantId, tenantId))
      )
      .run();
  }
  if (alertAdmins || (consumedCodeId && consumedCodeKind === 'emergency')) {
    tx.insert(userPasswordMetadata)
      .values({
        userId,
        tenantId,
        passwordChangedAt: now,
        mustChangePassword: false,
        emergencyRecoveryNoticeAt: now,
      })
      .onConflictDoUpdate({
        target: userPasswordMetadata.userId,
        set: { emergencyRecoveryNoticeAt: now },
      })
      .run();
  }
  return true;
}

/**
 * Pre-insert invariant for `users.create`: the first active non-admin may only join a
 * lone admin that holds a confirmed recovery code.
 */
export function assertRecoveryCodesBeforeMultiUser(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    targetRole: string;
    targetIsActive: boolean;
  }
): void {
  if (!args.targetIsActive || args.targetRole === 'admin') return;
  assertRecoveryGuardrail(tx, args.tenantId, 'first-staff');
}

/**
 * Post-update invariant for `users.update`: when a role demotion, activation or
 * deactivation leaves the tenant with >1 active user and exactly 1 active admin,
 * that admin must hold a confirmed recovery code.
 */
export function assertSingleAdminHasRecoveryCodesAfterUpdate(
  tx: DatabaseInstance,
  tenantId: string
): void {
  assertRecoveryGuardrail(tx, tenantId, 'after-update');
}

function assertRecoveryGuardrail(
  tx: DatabaseInstance,
  tenantId: string,
  moment: 'first-staff' | 'after-update'
): void {
  const activeUsers = tx
    .select({ id: users.id, role: users.role })
    .from(users)
    .where(and(eq(users.tenantId, tenantId), eq(users.isActive, true)))
    .all();
  const activeAdmins = activeUsers.filter(row => row.role === 'admin');
  const soleAdmin = activeAdmins.length === 1 ? activeAdmins[0] : undefined;

  const hasConfirmedCode = soleAdmin
    ? Boolean(
        tx
          .select({ id: accountRecoveryCodes.id })
          .from(accountRecoveryCodes)
          .where(
            and(
              eq(accountRecoveryCodes.userId, soleAdmin.id),
              eq(accountRecoveryCodes.tenantId, tenantId),
              eq(accountRecoveryCodes.kind, 'standard'),
              isNotNull(accountRecoveryCodes.confirmedAt)
            )
          )
          .limit(1)
          .get()
      )
    : false;

  const state = {
    activeUserCount: activeUsers.length,
    activeAdminCount: activeAdmins.length,
    hasConfirmedCode,
  };
  const blocked =
    moment === 'first-staff'
      ? recoveryGuardrailBlocksFirstStaff(state)
      : recoveryGuardrailBlocks(state);
  if (blocked) {
    throwServerError({
      trpcCode: 'PRECONDITION_FAILED',
      errorCode: 'AUTH_RECOVERY_CODES_REQUIRED',
      message: 'Confirm your recovery codes before adding additional staff accounts',
    });
  }
}
