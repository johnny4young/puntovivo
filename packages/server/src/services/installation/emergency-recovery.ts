/**
 * Local-only emergency administrator recovery code issuer.
 *
 * Only reachable from explicit local CLI entry points (packaged Electron CLI or
 * standalone server CLI) — never exposed over HTTP or tRPC. Issues a single-use
 * recovery code valid for 15 minutes without touching existing standard batch
 * codes, and records an immutable audit event.
 */
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { EMERGENCY_RECOVERY_TTL_MINUTES } from '@puntovivo/shared/account-recovery';
import type { DatabaseInstance } from '../../db/index.js';
import { accountRecoveryCodes, tenants, users } from '../../db/schema.js';
import {
  generateRecoveryCode,
  normalizeRecoveryCode,
  recoveryAttemptKey,
} from '../../security/accountRecovery.js';
import { registerSuccess as clearLoginLockout } from '../../security/loginRateLimit.js';
import { hashPasswordSecurely } from '../../security/passwords.js';
import { writeAuditLog } from '../audit-logs.js';

export const EMERGENCY_RECOVERY_ENV_FLAG = 'PUNTOVIVO_EMERGENCY_RECOVERY';
export type EmergencyRecoverySource = 'desktop_cli' | 'server_cli';

export interface IssueEmergencyRecoveryCodeArgs {
  email: string;
  source: EmergencyRecoverySource;
  ttlMinutes?: number;
  now?: Date;
}

export interface EmergencyRecoveryCodeResult {
  code: string;
  email: string;
  expiresAt: string;
  ttlMinutes: number;
}

export async function issueEmergencyRecoveryCode(
  db: DatabaseInstance,
  args: IssueEmergencyRecoveryCodeArgs
): Promise<EmergencyRecoveryCodeResult> {
  const email = args.email.trim().toLowerCase();
  if (!email || !email.includes('@')) {
    throw new Error('A valid administrator email address is required');
  }
  const ttlMinutes = args.ttlMinutes ?? EMERGENCY_RECOVERY_TTL_MINUTES;
  if (!Number.isFinite(ttlMinutes) || ttlMinutes <= 0 || ttlMinutes > 60) {
    throw new Error('Emergency recovery TTL must be between 1 and 60 minutes');
  }

  const target = db
    .select({
      id: users.id,
      tenantId: users.tenantId,
      email: users.email,
      role: users.role,
      isActive: users.isActive,
      tenantActive: tenants.isActive,
    })
    .from(users)
    .innerJoin(tenants, eq(tenants.id, users.tenantId))
    .where(eq(users.email, email))
    .get();

  if (!target || !target.isActive || !target.tenantActive || target.role !== 'admin') {
    throw new Error('No active administrator account matches that email address');
  }

  const code = generateRecoveryCode();
  const codeHash = await hashPasswordSecurely(normalizeRecoveryCode(code));
  const issuedAt = args.now ?? new Date();
  const nowIso = issuedAt.toISOString();
  const expiresAtIso = new Date(issuedAt.getTime() + ttlMinutes * 60_000).toISOString();

  db.transaction(
    tx => {
      // Replace only prior emergency codes so the owner's standard printed sheet stays intact.
      tx.delete(accountRecoveryCodes)
        .where(
          and(
            eq(accountRecoveryCodes.userId, target.id),
            eq(accountRecoveryCodes.tenantId, target.tenantId),
            eq(accountRecoveryCodes.kind, 'emergency')
          )
        )
        .run();

      tx.insert(accountRecoveryCodes)
        .values({
          id: nanoid(),
          userId: target.id,
          tenantId: target.tenantId,
          codeHash,
          kind: 'emergency',
          createdAt: nowIso,
          confirmedAt: nowIso,
          expiresAt: expiresAtIso,
        })
        .run();

      writeAuditLog({
        tx,
        tenantId: target.tenantId,
        actorId: target.id,
        action: 'auth.emergency_recovery_issued',
        resourceType: 'user',
        resourceId: target.id,
        metadata: {
          source: args.source,
          expiresAt: expiresAtIso,
          ttlMinutes,
        },
      });
    },
    { behavior: 'immediate' }
  );
  // A prior lockout can outlast the code's TTL, so a fresh code starts a clean window.
  clearLoginLockout(db, recoveryAttemptKey(email));

  return {
    code,
    email: target.email,
    expiresAt: expiresAtIso,
    ttlMinutes,
  };
}

/** Plain-text block shared by the desktop and standalone CLIs (the only place the code is shown). */
export function formatEmergencyRecoveryOutput(result: EmergencyRecoveryCodeResult): string {
  return [
    'Puntovivo — Emergency Administrator Recovery Code',
    `Account:    ${result.email}`,
    `Code:       ${result.code}`,
    `Expires at: ${result.expiresAt} (${result.ttlMinutes} minutes, single use)`,
    'Open Puntovivo -> Forgot password -> enter this code and set a new password.',
    '',
  ].join('\n');
}
