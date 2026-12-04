import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { accountRecoveryCodes, auditLogs, tenants, users } from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { hashPasswordSecurely, verifyPasswordSecurely } from '../security/passwords.js';
import { __resetForTests as resetLoginRateLimit } from '../security/loginRateLimit.js';

const OLD_PASSWORD = 'OldOwnerPassword42!';
const NEW_PASSWORD = 'FreshOwnerPassword42!';

let server: PuntovivoServer;
let tenantId: string;

type TestUser = { id: string; email: string; role: NonNullable<Context['user']>['role'] };

type RecoveryCaller = ReturnType<typeof appRouter.createCaller>;

async function acknowledgeShownNotices(caller: RecoveryCaller) {
  const { emergencyRecoveryNotices } = await caller.auth.recoveryCodeStatus();
  if (emergencyRecoveryNotices.length === 0) return;
  await caller.auth.acknowledgeEmergencyRecovery({
    notices: emergencyRecoveryNotices.map(({ recoveredUserId, at }) => ({ recoveredUserId, at })),
  });
}

function context(user?: TestUser): Context {
  const sessionUser = user ? { ...user, tenantId } : null;
  return {
    req: {
      server: server.app,
      headers: {},
      ip: '127.0.0.1',
      user: sessionUser && { ...sessionUser, userId: sessionUser.id },
      jwtVerify: async () => {
        if (!sessionUser) throw new Error('No token');
      },
    } as unknown as Context['req'],
    res: {} as unknown as Context['res'],
    db: server.db,
    user: sessionUser,
    tenantId: sessionUser?.tenantId ?? null,
    siteId: null,
  };
}

async function insertUser(overrides: { role?: TestUser['role']; isActive?: boolean } = {}) {
  const id = nanoid();
  const email = `${id.toLowerCase()}@example.com`;
  server.db
    .insert(users)
    .values({
      id,
      tenantId,
      email,
      name: 'Store Admin',
      passwordHash: await hashPasswordSecurely(OLD_PASSWORD),
      role: overrides.role ?? 'admin',
      isActive: overrides.isActive ?? true,
    })
    .run();
  return { id, email, role: overrides.role ?? 'admin' };
}

beforeAll(async () => {
  server = await createServer({
    dbPath: ':memory:',
    port: 0,
    seedData: false,
  });
  tenantId = nanoid();
  server.db
    .insert(tenants)
    .values({
      id: tenantId,
      name: 'Biometric Store',
      slug: `bio-${tenantId}`,
      isActive: true,
      settings: { taxRate: 19 },
    })
    .run();
});

afterAll(async () => {
  await server.close();
});

beforeEach(() => {
  resetLoginRateLimit();
  server.db.delete(accountRecoveryCodes).run();
  server.db.delete(auditLogs).run();
  server.db.delete(users).run();
  server.db
    .update(tenants)
    .set({ settings: { taxRate: 19 }, isActive: true })
    .where(eq(tenants.id, tenantId))
    .run();
});

describe('opt-in OS authentication recovery policy and execution', () => {
  it('defaults to disabled and requires current password to enable while preserving existing tenant settings', async () => {
    const admin = await insertUser();
    const cashier = await insertUser({ role: 'cashier' });
    const adminCaller = appRouter.createCaller(context(admin));
    const cashierCaller = appRouter.createCaller(context(cashier));

    expect((await adminCaller.auth.recoveryCodeStatus()).allowOsAuth).toBe(false);
    expect(server.localOwnerRecovery.getOsAuthStatus()).toEqual({ enabled: false });

    // Non-admins cannot toggle recovery policy.
    await expect(
      cashierCaller.auth.updateAccountRecoveryPolicy({
        allowOsAuth: true,
        currentPassword: OLD_PASSWORD,
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    // Enabling requires a valid current password.
    await expect(
      adminCaller.auth.updateAccountRecoveryPolicy({ allowOsAuth: true })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_CURRENT_PASSWORD_INCORRECT' } });

    await expect(
      adminCaller.auth.updateAccountRecoveryPolicy({
        allowOsAuth: true,
        currentPassword: 'WrongPassword!',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_CURRENT_PASSWORD_INCORRECT' } });

    // Valid password enables opt-in policy without clobbering sibling settings.
    const enabled = await adminCaller.auth.updateAccountRecoveryPolicy({
      allowOsAuth: true,
      currentPassword: OLD_PASSWORD,
    });
    expect(enabled).toEqual({ allowOsAuth: true });
    expect((await adminCaller.auth.recoveryCodeStatus()).allowOsAuth).toBe(true);

    const tenantRow = server.db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!;
    expect(tenantRow.settings).toMatchObject({
      taxRate: 19,
      accountRecovery: { allowOsAuth: true },
    });

    // Disabling works without password confirmation.
    const disabled = await adminCaller.auth.updateAccountRecoveryPolicy({ allowOsAuth: false });
    expect(disabled).toEqual({ allowOsAuth: false });
    expect((await adminCaller.auth.recoveryCodeStatus()).allowOsAuth).toBe(false);

    const policyAudits = server.db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'account_recovery.policy_update'))
      .all();
    expect(policyAudits).toHaveLength(2);
    expect(policyAudits.map(row => [row.before, row.after])).toEqual([
      [{ allowOsAuth: false }, { allowOsAuth: true }],
      [{ allowOsAuth: true }, { allowOsAuth: false }],
    ]);
  });

  it('recovers an admin via OS auth in multi-user mode, preserves recovery codes, and audits the reset', async () => {
    const admin = await insertUser();
    const cashier = await insertUser({ role: 'cashier' });
    const adminCaller = appRouter.createCaller(context(admin));
    await adminCaller.auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });

    // Single-owner recovery is closed (multi-user + confirmed codes), OS auth disabled.
    expect(server.localOwnerRecovery.getStatus()).toEqual({ available: false });
    await expect(
      server.localOwnerRecovery.recoverWithOsAuth({
        email: admin.email,
        newPassword: NEW_PASSWORD,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_OS_AUTH_DISABLED' } });

    // Opt in to OS auth recovery.
    await adminCaller.auth.updateAccountRecoveryPolicy({
      allowOsAuth: true,
      currentPassword: OLD_PASSWORD,
    });
    expect(server.localOwnerRecovery.getOsAuthStatus()).toMatchObject({ enabled: true });

    // Rejects cashier accounts even when OS auth is enabled.
    await expect(
      server.localOwnerRecovery.recoverWithOsAuth({
        email: cashier.email,
        newPassword: NEW_PASSWORD,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_OS_AUTH_EMAIL_MISMATCH' } });

    // Succeeds for active admin, preserves all 5 confirmed standard codes, and writes audit log.
    const result = await server.localOwnerRecovery.recoverWithOsAuth({
      email: admin.email,
      newPassword: NEW_PASSWORD,
    });
    expect(result).toEqual({ recovered: true });

    const updated = server.db.select().from(users).where(eq(users.id, admin.id)).get()!;
    expect(await verifyPasswordSecurely(updated.passwordHash, NEW_PASSWORD)).toBe(true);
    expect((await adminCaller.auth.recoveryCodeStatus()).remainingCount).toBe(5);

    const osAuthAudit = server.db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'auth.owner_recovered_via_os_auth'))
      .all();
    expect(osAuthAudit).toHaveLength(1);
    expect(osAuthAudit[0]?.actorId).toBe(admin.id);
  });

  it('alerts every other admin when an admin password is reset via OS auth', async () => {
    const admin = await insertUser();
    const otherAdmin = await insertUser();
    const adminCaller = appRouter.createCaller(context(admin));
    const otherCaller = appRouter.createCaller(context(otherAdmin));
    await adminCaller.auth.updateAccountRecoveryPolicy({
      allowOsAuth: true,
      currentPassword: OLD_PASSWORD,
    });

    await server.localOwnerRecovery.recoverWithOsAuth({
      email: otherAdmin.email,
      newPassword: NEW_PASSWORD,
    });

    expect((await adminCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toMatchObject([
      {
        email: otherAdmin.email,
        self: false,
        method: 'os_auth',
      },
    ]);
    expect((await otherCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toMatchObject([
      {
        self: true,
        method: 'os_auth',
      },
    ]);

    await acknowledgeShownNotices(adminCaller);
    expect((await adminCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toEqual([]);
    expect((await otherCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toHaveLength(1);
  });
});
