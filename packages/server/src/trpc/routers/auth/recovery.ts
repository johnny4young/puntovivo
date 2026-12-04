/**
 * Auth router — forgotten-password recovery codes.
 *
 * Admins hold a batch of one-use recovery codes while signed in; anyone holding
 * a code (or a time-bounded local-CLI emergency code) can set a new password
 * from the sign-in screen without consuming the rest of the batch. Every
 * failure branch returns the same error and pays the same Argon2 cost, so the
 * procedure cannot enumerate accounts.
 *
 * @module trpc/routers/auth/recovery
 */
import { and, desc, eq, gte, isNotNull, isNull, sql } from 'drizzle-orm';
import { publicProcedure } from '../../init.js';
import { adminProcedure } from '../../middleware/roles.js';
import { rateLimitFor } from '../../middleware/procedureRateLimit.js';
import {
  accountRecoveryCodes,
  auditLogs,
  tenants,
  userPasswordMetadata,
  users,
} from '../../../db/schema.js';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  acknowledgeEmergencyRecoveryInput,
  generateRecoveryCodeInput,
  recoverWithCodeInput,
  updateAccountRecoveryPolicyInput,
} from '../../schemas/auth.js';
import { readAccountRecoveryPolicyFromSettings } from '../../../services/installation/owner-recovery.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import {
  getDummyPasswordHash,
  hashPasswordSecurely,
  verifyPasswordSecurely,
} from '../../../security/passwords.js';
import {
  checkIp as checkLoginIp,
  checkUsername as checkLoginUsername,
  registerFailure as registerLoginFailure,
  registerSuccess as registerLoginSuccess,
} from '../../../security/loginRateLimit.js';
import {
  applyRecoveredPassword,
  generateRecoveryCodeBatch,
  hashRecoveryCodeBatch,
  limitRecoveryVerification,
  normalizeRecoveryCode,
  RECOVERY_CODE_BATCH_SIZE,
  recoveryAttemptKey,
  replaceRecoveryCodeBatch,
} from '../../../security/accountRecovery.js';
import { writeAuditLog } from '../../../services/audit-logs.js';
import {
  assertPasswordMeetsPolicy,
  resolvePasswordPolicySync,
} from '../../../services/password-policy.js';

// An emergency row without an expiry is malformed, so it never verifies.
function isRecoveryCodeLive(
  row: { kind: 'standard' | 'emergency'; expiresAt: string | null },
  nowIso: string
): boolean {
  return row.expiresAt === null ? row.kind !== 'emergency' : row.expiresAt > nowIso;
}

interface EmergencyRecoveryNotice {
  at: string;
  email: string;
  self: boolean;
  recoveredUserId: string;
  method: 'emergency_code' | 'os_auth';
}

/**
 * Every recovery in the tenant this admin has not acknowledged yet. Each ack names
 * the recovered user and the notice timestamp, so a later recovery (even of the
 * actor's own account) can never hide an earlier one from the other admins.
 */
function pendingEmergencyRecoveryNotices(
  db: DatabaseInstance,
  tenantId: string,
  viewerId: string
): EmergencyRecoveryNotice[] {
  const rows = db
    .select({
      at: userPasswordMetadata.emergencyRecoveryNoticeAt,
      userId: users.id,
      email: users.email,
    })
    .from(userPasswordMetadata)
    .innerJoin(users, eq(users.id, userPasswordMetadata.userId))
    .where(
      and(
        eq(userPasswordMetadata.tenantId, tenantId),
        eq(users.tenantId, tenantId),
        isNotNull(userPasswordMetadata.emergencyRecoveryNoticeAt)
      )
    )
    .orderBy(desc(userPasswordMetadata.emergencyRecoveryNoticeAt))
    .all();

  const notices: EmergencyRecoveryNotice[] = [];
  for (const row of rows) {
    if (!row.at) continue;
    const acknowledged = db
      .select({ id: auditLogs.id })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'auth.emergency_recovery_acknowledged'),
          eq(auditLogs.actorId, viewerId),
          eq(auditLogs.resourceId, row.userId),
          sql`json_extract(${auditLogs.metadata}, '$.noticeAt') = ${row.at}`
        )
      )
      .limit(1)
      .get();
    if (acknowledged) continue;
    // The OS-auth reset writes its audit row in the same transaction that raised the notice.
    const viaOsAuth = db
      .select({ id: auditLogs.id })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'auth.owner_recovered_via_os_auth'),
          eq(auditLogs.resourceId, row.userId),
          gte(auditLogs.createdAt, row.at)
        )
      )
      .limit(1)
      .get();
    notices.push({
      at: row.at,
      email: row.email,
      self: row.userId === viewerId,
      recoveredUserId: row.userId,
      method: viaOsAuth ? 'os_auth' : 'emergency_code',
    });
  }
  return notices;
}

function invalidRecovery(): never {
  throwServerError({
    trpcCode: 'UNAUTHORIZED',
    errorCode: 'AUTH_RECOVERY_INVALID',
    message: 'The email or recovery code is incorrect',
  });
}

function recoveryBusy(): never {
  throwServerError({
    trpcCode: 'TOO_MANY_REQUESTS',
    errorCode: 'AUTH_RATE_LIMIT_EXCEEDED',
    message: 'Too many recovery attempts in progress. Try again shortly.',
  });
}

export const recoveryProcedures = {
  recoveryCodeStatus: adminProcedure.query(({ ctx }) => {
    const rows = ctx.db
      .select({
        createdAt: accountRecoveryCodes.createdAt,
        confirmedAt: accountRecoveryCodes.confirmedAt,
      })
      .from(accountRecoveryCodes)
      .where(
        and(
          eq(accountRecoveryCodes.userId, ctx.user!.id),
          eq(accountRecoveryCodes.tenantId, ctx.tenantId),
          eq(accountRecoveryCodes.kind, 'standard')
        )
      )
      .orderBy(desc(accountRecoveryCodes.createdAt))
      .all();

    const activeCounts = ctx.db
      .select({
        activeUserCount: sql<number>`count(*)`,
        activeAdminCount: sql<number>`sum(case when ${users.role} = 'admin' then 1 else 0 end)`,
      })
      .from(users)
      .where(and(eq(users.tenantId, ctx.tenantId), eq(users.isActive, true)))
      .get();

    const notices = pendingEmergencyRecoveryNotices(ctx.db, ctx.tenantId, ctx.user!.id);

    const tenant = ctx.db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, ctx.tenantId))
      .get();

    const remainingCount = rows.length;
    const confirmedRow = rows.find(row => row.confirmedAt !== null);
    const policy = readAccountRecoveryPolicyFromSettings(tenant?.settings);

    return {
      configured: remainingCount > 0,
      confirmed: Boolean(confirmedRow),
      remainingCount,
      batchSize: RECOVERY_CODE_BATCH_SIZE,
      createdAt: rows[0]?.createdAt ?? null,
      confirmedAt: confirmedRow?.confirmedAt ?? null,
      activeAdminCount: Number(activeCounts?.activeAdminCount ?? 0),
      activeUserCount: Number(activeCounts?.activeUserCount ?? 0),
      emergencyRecoveryNotices: notices.map(notice => ({
        at: notice.at,
        email: notice.email,
        self: notice.self,
        method: notice.method,
        recoveredUserId: notice.recoveredUserId,
      })),
      allowOsAuth: policy.allowOsAuth,
    };
  }),

  updateAccountRecoveryPolicy: adminProcedure
    .use(
      rateLimitFor({
        name: 'auth.updateAccountRecoveryPolicy',
        max: 10,
        windowMs: 15 * 60_000,
        keyBy: ['userId'],
      })
    )
    .input(updateAccountRecoveryPolicyInput)
    .mutation(async ({ ctx, input }) => {
      const actorId = ctx.user!.id;
      if (input.allowOsAuth) {
        const user = ctx.db
          .select({ passwordHash: users.passwordHash })
          .from(users)
          .where(and(eq(users.id, actorId), eq(users.tenantId, ctx.tenantId)))
          .get();
        if (
          !input.currentPassword ||
          !user ||
          !(await verifyPasswordSecurely(user.passwordHash, input.currentPassword))
        ) {
          throwServerError({
            trpcCode: 'UNAUTHORIZED',
            errorCode: 'AUTH_CURRENT_PASSWORD_INCORRECT',
            message: 'Current password is incorrect',
          });
        }
      }

      ctx.db.transaction(
        tx => {
          const tenant = tx
            .select({ settings: tenants.settings })
            .from(tenants)
            .where(eq(tenants.id, ctx.tenantId))
            .get();
          const currentSettings =
            typeof tenant?.settings === 'object' &&
            tenant.settings !== null &&
            !Array.isArray(tenant.settings)
              ? (tenant.settings as Record<string, unknown>)
              : {};
          const before = readAccountRecoveryPolicyFromSettings(currentSettings);
          const nextSettings = {
            ...currentSettings,
            accountRecovery: { allowOsAuth: input.allowOsAuth },
          };
          tx.update(tenants)
            .set({ settings: nextSettings, updatedAt: new Date().toISOString() })
            .where(eq(tenants.id, ctx.tenantId))
            .run();
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId,
            action: 'account_recovery.policy_update',
            resourceType: 'tenant',
            resourceId: ctx.tenantId,
            before: { allowOsAuth: before.allowOsAuth },
            after: { allowOsAuth: input.allowOsAuth },
          });
        },
        { behavior: 'immediate' }
      );
      return { allowOsAuth: input.allowOsAuth };
    }),

  acknowledgeEmergencyRecovery: adminProcedure
    .input(acknowledgeEmergencyRecoveryInput)
    .mutation(({ ctx, input }) => {
      const actorId = ctx.user!.id;
      ctx.db.transaction(
        tx => {
          // Only notices the admin was shown and that are still current; a newer
          // recovery of the same user keeps its own notice until it is seen.
          const seen = new Set(input.notices.map(n => `${n.recoveredUserId}\u0000${n.at}`));
          for (const notice of pendingEmergencyRecoveryNotices(tx, ctx.tenantId, actorId)) {
            if (!seen.has(`${notice.recoveredUserId}\u0000${notice.at}`)) continue;
            // The audit row is the per-admin dismissal record and the evidence a reviewer sees.
            writeAuditLog({
              tx,
              tenantId: ctx.tenantId,
              actorId,
              action: 'auth.emergency_recovery_acknowledged',
              resourceType: 'user',
              resourceId: notice.recoveredUserId,
              metadata: { noticeAt: notice.at },
            });
          }
        },
        { behavior: 'immediate' }
      );
      return { acknowledged: true as const };
    }),

  generateRecoveryCode: adminProcedure
    .use(
      rateLimitFor({
        name: 'auth.generateRecoveryCode',
        max: 5,
        windowMs: 15 * 60_000,
        keyBy: ['userId'],
      })
    )
    .input(generateRecoveryCodeInput)
    .mutation(async ({ ctx, input }) => {
      const actorId = ctx.user!.id;
      const user = ctx.db
        .select({ passwordHash: users.passwordHash })
        .from(users)
        .where(and(eq(users.id, actorId), eq(users.tenantId, ctx.tenantId)))
        .get();
      if (!user || !(await verifyPasswordSecurely(user.passwordHash, input.currentPassword))) {
        throwServerError({
          trpcCode: 'UNAUTHORIZED',
          errorCode: 'AUTH_CURRENT_PASSWORD_INCORRECT',
          message: 'Current password is incorrect',
        });
      }

      const codes = generateRecoveryCodeBatch(RECOVERY_CODE_BATCH_SIZE);
      const entries = await hashRecoveryCodeBatch(codes);
      ctx.db.transaction(
        tx => {
          const now = new Date().toISOString();
          replaceRecoveryCodeBatch(tx, {
            userId: actorId,
            tenantId: ctx.tenantId,
            entries,
            now,
            confirmedAt: null,
          });
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId,
            action: 'auth.recovery_code.generated',
            resourceType: 'user',
            resourceId: actorId,
            metadata: { batchSize: codes.length },
          });
        },
        { behavior: 'immediate' }
      );
      return { code: codes[0]!, codes };
    }),

  confirmRecoveryCodes: adminProcedure.mutation(({ ctx }) => {
    const actorId = ctx.user!.id;
    const now = new Date().toISOString();
    return ctx.db.transaction(
      tx => {
        const updated = tx
          .update(accountRecoveryCodes)
          .set({ confirmedAt: now })
          .where(
            and(
              eq(accountRecoveryCodes.userId, actorId),
              eq(accountRecoveryCodes.tenantId, ctx.tenantId),
              eq(accountRecoveryCodes.kind, 'standard'),
              isNull(accountRecoveryCodes.confirmedAt)
            )
          )
          .run();

        if (updated.changes > 0) {
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId,
            action: 'auth.recovery_code.confirmed',
            resourceType: 'user',
            resourceId: actorId,
            metadata: { confirmedCount: updated.changes },
          });
        }

        const counts = tx
          .select({
            remainingCount: sql<number>`count(*)`,
            confirmedCount: sql<number>`sum(case when ${accountRecoveryCodes.confirmedAt} is not null then 1 else 0 end)`,
          })
          .from(accountRecoveryCodes)
          .where(
            and(
              eq(accountRecoveryCodes.userId, actorId),
              eq(accountRecoveryCodes.tenantId, ctx.tenantId),
              eq(accountRecoveryCodes.kind, 'standard')
            )
          )
          .get();

        const remainingCount = Number(counts?.remainingCount ?? 0);
        const confirmedCount = Number(counts?.confirmedCount ?? 0);
        return { confirmed: remainingCount > 0 && confirmedCount > 0, remainingCount };
      },
      { behavior: 'immediate' }
    );
  }),

  recoverWithCode: publicProcedure.input(recoverWithCodeInput).mutation(async ({ ctx, input }) => {
    const { email, recoveryCode, newPassword } = input;
    const ip = ctx.req.ip;
    const attemptKey = recoveryAttemptKey(email);
    checkLoginIp(ctx.db, ip);
    checkLoginUsername(ctx.db, attemptKey);
    if (!limitRecoveryVerification.hasRoom()) recoveryBusy();
    // Count the attempt as failed before it queues, so a burst meets the throttle at once;
    // a matching code clears the email bucket again.
    registerLoginFailure(ctx.db, ip, attemptKey);

    const { target, matchedRow } = await limitRecoveryVerification.run(async () => {
      const dummyHash = await getDummyPasswordHash();
      const target = ctx.db
        .select({
          id: users.id,
          tenantId: users.tenantId,
          role: users.role,
          isActive: users.isActive,
          tenantActive: tenants.isActive,
        })
        .from(users)
        .innerJoin(tenants, eq(tenants.id, users.tenantId))
        .where(eq(users.email, email))
        .get();

      const checkNowIso = new Date().toISOString();
      const candidateRows = target
        ? ctx.db
            .select({
              id: accountRecoveryCodes.id,
              codeHash: accountRecoveryCodes.codeHash,
              kind: accountRecoveryCodes.kind,
              expiresAt: accountRecoveryCodes.expiresAt,
            })
            .from(accountRecoveryCodes)
            .where(
              and(
                eq(accountRecoveryCodes.userId, target.id),
                eq(accountRecoveryCodes.tenantId, target.tenantId)
              )
            )
            .all()
            .filter(row => isRecoveryCodeLive(row, checkNowIso))
        : [];

      const normalizedCode = normalizeRecoveryCode(recoveryCode);
      // Evaluate a fixed number of sequential Argon2id verifications (5 standard +
      // 1 emergency slot) without short-circuiting so timing cannot enumerate
      // accounts or emergency-code presence.
      const slotCount = Math.max(RECOVERY_CODE_BATCH_SIZE + 1, candidateRows.length);
      let matchedIndex = -1;
      for (let index = 0; index < slotCount; index += 1) {
        const matched = await verifyPasswordSecurely(
          candidateRows[index]?.codeHash ?? dummyHash,
          normalizedCode
        );
        if (matched && index < candidateRows.length && matchedIndex === -1) {
          matchedIndex = index;
        }
      }
      const matchedRow = matchedIndex >= 0 ? candidateRows[matchedIndex] : undefined;

      if (
        !target ||
        !matchedRow ||
        !target.isActive ||
        !target.tenantActive ||
        target.role !== 'admin'
      ) {
        invalidRecovery();
      }
      return { target, matchedRow };
    });
    registerLoginSuccess(ctx.db, attemptKey);

    // Enforce the tenant's configured password policy only after the recovery
    // code verified, so unauthenticated probes cannot enumerate tenant policy.
    const policy = resolvePasswordPolicySync(ctx.db, target.tenantId);
    assertPasswordMeetsPolicy(newPassword, policy);

    const passwordHash = await hashPasswordSecurely(newPassword);
    const consumedCodeKind = matchedRow.kind;
    const remainingCount = ctx.db.transaction(
      tx => {
        const now = new Date().toISOString();
        const current = tx
          .select({
            codeHash: accountRecoveryCodes.codeHash,
            kind: accountRecoveryCodes.kind,
            expiresAt: accountRecoveryCodes.expiresAt,
          })
          .from(accountRecoveryCodes)
          .where(
            and(
              eq(accountRecoveryCodes.id, matchedRow.id),
              eq(accountRecoveryCodes.userId, target.id),
              eq(accountRecoveryCodes.tenantId, target.tenantId)
            )
          )
          .get();
        // A concurrent regeneration, consumption or expiry invalidated this code.
        if (current?.codeHash !== matchedRow.codeHash || !isRecoveryCodeLive(current, now)) {
          invalidRecovery();
        }
        if (
          !applyRecoveredPassword(tx, {
            tenantId: target.tenantId,
            userId: target.id,
            passwordHash,
            now,
            consumedCodeId: matchedRow.id,
            consumedCodeKind,
          })
        ) {
          invalidRecovery();
        }
        const remaining = tx
          .select({ count: sql<number>`count(*)` })
          .from(accountRecoveryCodes)
          .where(
            and(
              eq(accountRecoveryCodes.userId, target.id),
              eq(accountRecoveryCodes.tenantId, target.tenantId),
              eq(accountRecoveryCodes.kind, 'standard')
            )
          )
          .get();
        const remainingAfter = Number(remaining?.count ?? 0);
        writeAuditLog({
          tx,
          tenantId: target.tenantId,
          actorId: target.id,
          action: 'auth.recovered_with_code',
          resourceType: 'user',
          resourceId: target.id,
          metadata: { remainingCount: remainingAfter, codeKind: consumedCodeKind },
        });
        return remainingAfter;
      },
      { behavior: 'immediate' }
    );
    registerLoginSuccess(ctx.db, email);
    return { success: true as const, remainingCount };
  }),
};
