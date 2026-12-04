import { randomUUID } from 'node:crypto';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import {
  DEFAULT_PASSWORD_POLICY,
  PASSWORD_POLICY_PRESETS,
} from '@puntovivo/shared/password-policy';
import { createServer, type PuntovivoServer } from '../index.js';
import {
  accountRecoveryCodes,
  auditLogs,
  authRefreshFamilies,
  devices,
  idempotencyKeys,
  operationEffects,
  operationErrors,
  operationEvents,
  syncOutbox,
  tenants,
  userPasswordMetadata,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { hashPasswordSecurely, verifyPasswordSecurely } from '../security/passwords.js';
import { __resetForTests as resetLoginRateLimit } from '../security/loginRateLimit.js';

let server: PuntovivoServer;
let tenantId: string;

type TestUser = { id: string; email: string; role: NonNullable<Context['user']>['role'] };

function context(user?: TestUser, headers: Record<string, string> = {}): Context {
  const sessionUser = user ? { ...user, tenantId } : null;
  return {
    req: {
      server: server.app,
      headers,
      ip: '127.0.0.1',
      cookies: {},
      user: sessionUser && { ...sessionUser, userId: sessionUser.id },
      jwtVerify: async () => {
        if (!sessionUser) throw new Error('No token');
      },
    } as unknown as Context['req'],
    res: {
      clearCookie: () => undefined,
      setCookie: () => undefined,
      header: () => undefined,
    } as unknown as Context['res'],
    db: server.db,
    user: sessionUser,
    tenantId: sessionUser?.tenantId ?? null,
    siteId: null,
  };
}

function criticalHeaders(deviceId: string): Record<string, string> {
  return {
    'x-device-id': deviceId,
    'x-puntovivo-envelope': JSON.stringify({
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    }),
  };
}

async function insertUser(
  overrides: {
    role?: TestUser['role'];
    password?: string;
    passwordChangedAt?: string | null;
    createdAt?: string;
  } = {}
): Promise<TestUser> {
  const id = nanoid();
  const now = new Date().toISOString();
  const row = {
    id,
    tenantId,
    email: `${id.toLowerCase()}@example.com`,
    name: 'Test Operator',
    passwordHash: await hashPasswordSecurely(overrides.password ?? '1990'),
    role: overrides.role ?? 'admin',
    isActive: true,
    createdAt: overrides.createdAt ?? now,
    updatedAt: now,
  };
  server.db.insert(users).values(row).run();
  if (overrides.passwordChangedAt !== null) {
    server.db
      .insert(userPasswordMetadata)
      .values({
        userId: id,
        tenantId,
        passwordChangedAt: overrides.passwordChangedAt ?? now,
      })
      .run();
  }
  return { id, email: row.email, role: row.role };
}

function registerActiveDevice(userId: string): string {
  const deviceId = `dev-${nanoid()}`;
  const now = new Date().toISOString();
  server.db
    .insert(devices)
    .values({
      id: deviceId,
      tenantId,
      name: 'Test Register',
      kind: 'desktop',
      registeredByUserId: userId,
      isActive: true,
      activeUserId: userId,
      identityVersion: 1,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  return deviceId;
}

async function expectErrorCode(promise: Promise<unknown>, errorCode: string) {
  await expect(promise).rejects.toMatchObject({ cause: { errorCode } });
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', seedData: false, verbose: false });
  tenantId = nanoid();
  server.db
    .insert(tenants)
    .values({ id: tenantId, name: 'Flexible Store', slug: `policy-${tenantId}`, settings: {} })
    .run();
});

afterAll(async () => {
  await server.close();
});

beforeEach(() => {
  resetLoginRateLimit(server.db);
  server.db.delete(accountRecoveryCodes).run();
  server.db.delete(userPasswordMetadata).run();
  server.db.delete(authRefreshFamilies).run();
  server.db.delete(operationEffects).run();
  server.db.delete(operationErrors).run();
  server.db.delete(operationEvents).run();
  server.db.delete(idempotencyKeys).run();
  server.db.delete(syncOutbox).run();
  server.db.delete(devices).run();
  server.db.delete(auditLogs).run();
  server.db.delete(users).run();
  server.db.update(tenants).set({ settings: {} }).where(eq(tenants.id, tenantId)).run();
});

describe('tenant password policy', () => {
  it('defaults to a flexible 4-character policy for low-friction offline onboarding', async () => {
    const admin = await insertUser({ role: 'admin', password: '1990' });
    const now = new Date().toISOString();
    server.db
      .insert(accountRecoveryCodes)
      .values({
        id: nanoid(),
        userId: admin.id,
        tenantId,
        codeHash: 'confirmed-placeholder',
        createdAt: now,
        confirmedAt: now,
      })
      .run();
    const deviceId = registerActiveDevice(admin.id);
    const caller = appRouter.createCaller(context(admin, criticalHeaders(deviceId)));

    const current = await caller.passwordPolicy.get();
    expect(current).toEqual({
      ...DEFAULT_PASSWORD_POLICY,
      defaults: DEFAULT_PASSWORD_POLICY,
    });

    const created = await caller.users.create({
      email: 'cashier@example.com',
      name: 'Cashier',
      password: '1995',
      role: 'cashier',
      isActive: true,
    });
    expect(created.email).toBe('cashier@example.com');

    await expect(
      caller.users.resetPassword({ id: created.id, newPassword: '2001' })
    ).resolves.toMatchObject({ success: true });
    const updatedRow = server.db.select().from(users).where(eq(users.id, created.id)).get()!;
    expect(await verifyPasswordSecurely(updatedRow.passwordHash, '2001')).toBe(true);
    const meta = server.db
      .select()
      .from(userPasswordMetadata)
      .where(eq(userPasswordMetadata.userId, created.id))
      .get();
    expect(meta?.passwordChangedAt).toBeTruthy();
  });

  it('allows admins to configure stricter rules, audits the change, and enforces it dynamically', async () => {
    const admin = await insertUser({ role: 'admin', password: '1990' });
    const cashier = await insertUser({ role: 'cashier', password: '1991' });
    const deviceId = registerActiveDevice(admin.id);

    const cashierCaller = appRouter.createCaller(context(cashier));
    await expect(cashierCaller.passwordPolicy.update({ minLength: 10 })).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });

    const adminCaller = appRouter.createCaller(context(admin, criticalHeaders(deviceId)));
    const saved = await adminCaller.passwordPolicy.update({
      minLength: 10,
      requireUppercase: true,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: true,
      expirationDays: 90,
    });
    expect(saved).toEqual({
      minLength: 10,
      requireUppercase: true,
      requireLowercase: true,
      requireNumber: true,
      requireSpecialChar: true,
      expirationDays: 90,
      requireChangeAfterAdminSet: false,
    });

    const audit = server.db
      .select({ action: auditLogs.action })
      .from(auditLogs)
      .where(eq(auditLogs.tenantId, tenantId))
      .all();
    expect(audit.map(row => row.action)).toContain('password_policy.update');

    const me = await adminCaller.auth.me();
    expect(me.tenant?.settings?.passwordPolicy).toEqual(saved);

    await expectErrorCode(
      adminCaller.users.create({
        email: 'weak@example.com',
        name: 'Weak User',
        password: '1990',
        role: 'cashier',
        isActive: true,
      }),
      'AUTH_PASSWORD_POLICY'
    );

    const strongCaller = appRouter.createCaller(context(admin, criticalHeaders(deviceId)));
    const created = await strongCaller.users.create({
      email: 'strong@example.com',
      name: 'Strong User',
      password: 'Strong123!',
      role: 'cashier',
      isActive: true,
    });
    expect(created.email).toBe('strong@example.com');
  });

  it('rejects reusing the same password in auth.changePassword', async () => {
    const admin = await insertUser({ role: 'admin', password: '1990' });
    const deviceId = registerActiveDevice(admin.id);
    const caller = appRouter.createCaller(context(admin, criticalHeaders(deviceId)));

    await expectErrorCode(
      caller.auth.changePassword({ currentPassword: '1990', newPassword: '1990' }),
      'AUTH_PASSWORD_REUSE'
    );

    await expect(
      appRouter
        .createCaller(context(admin, criticalHeaders(deviceId)))
        .auth.changePassword({ currentPassword: '1990', newPassword: '1994' })
    ).resolves.toMatchObject({ success: true });
  });

  it('exposes the active tenant policy in localOwnerRecovery.getStatus() and enforces it on recover', async () => {
    const owner = await insertUser({ role: 'admin', password: '1990' });
    expect(server.localOwnerRecovery.getStatus()).toEqual({
      available: true,
      passwordPolicy: DEFAULT_PASSWORD_POLICY,
    });

    await appRouter
      .createCaller(context(owner))
      .passwordPolicy.update(PASSWORD_POLICY_PRESETS.strict);

    expect(server.localOwnerRecovery.getStatus()).toEqual({
      available: true,
      passwordPolicy: PASSWORD_POLICY_PRESETS.strict,
    });

    await expectErrorCode(
      server.localOwnerRecovery.recover({ email: owner.email, newPassword: '1995' }),
      'AUTH_PASSWORD_POLICY'
    );
    await expect(
      server.localOwnerRecovery.recover({ email: owner.email, newPassword: 'StrictPass99!' })
    ).resolves.toEqual({ recovered: true });
  });

  it('enforces tenant policy on recoverWithCode only after validating the recovery code', async () => {
    const owner = await insertUser({ role: 'admin', password: '1990' });
    const adminCaller = appRouter.createCaller(context(owner));
    await adminCaller.passwordPolicy.update({
      minLength: 10,
      requireUppercase: true,
      requireNumber: true,
    });
    const { code } = await adminCaller.auth.generateRecoveryCode({ currentPassword: '1990' });
    await adminCaller.auth.confirmRecoveryCodes();

    const anonCaller = appRouter.createCaller(context());
    // Wrong code must fail with AUTH_RECOVERY_INVALID rather than leaking password policy.
    await expectErrorCode(
      anonCaller.auth.recoverWithCode({
        email: owner.email,
        recoveryCode: 'WRONG-WRONG-WRONG-WRONG',
        newPassword: '1995',
      }),
      'AUTH_RECOVERY_INVALID'
    );

    // Valid code + non-compliant password reveals AUTH_PASSWORD_POLICY.
    await expectErrorCode(
      anonCaller.auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: '1995',
      }),
      'AUTH_PASSWORD_POLICY'
    );

    await expect(
      anonCaller.auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: 'ValidPass99',
      })
    ).resolves.toEqual({ success: true, remainingCount: 4 });
  });

  it('blocks protected business endpoints when password is expired while allowing password change', async () => {
    const oldDate = new Date(Date.now() - 45 * 86_400_000).toISOString();
    const admin = await insertUser({
      role: 'admin',
      password: '1990',
      passwordChangedAt: oldDate,
      createdAt: oldDate,
    });
    const deviceId = registerActiveDevice(admin.id);

    // Enable 30-day expiration directly in settings to simulate an expired operator.
    server.db
      .update(tenants)
      .set({
        settings: {
          passwordPolicy: {
            ...DEFAULT_PASSWORD_POLICY,
            expirationDays: 30,
          },
        },
      })
      .where(eq(tenants.id, tenantId))
      .run();

    const expiredCaller = appRouter.createCaller(context(admin, criticalHeaders(deviceId)));
    const me = await expiredCaller.auth.me();
    expect(me.user.passwordExpired).toBe(true);
    expect(me.user.passwordExpiresAt).toBeTruthy();

    // Non-exempt procedures are blocked with AUTH_PASSWORD_EXPIRED.
    await expectErrorCode(
      expiredCaller.users.list({ page: 1, perPage: 10 }),
      'AUTH_PASSWORD_EXPIRED'
    );

    // Exempt auth.changePassword succeeds and refreshes passwordChangedAt.
    await expect(
      expiredCaller.auth.changePassword({ currentPassword: '1990', newPassword: '2026' })
    ).resolves.toMatchObject({ success: true });

    const refreshedMe = await appRouter.createCaller(context(admin)).auth.me();
    expect(refreshedMe.user.passwordExpired).toBe(false);
    await expect(
      appRouter.createCaller(context(admin)).users.list({ page: 1, perPage: 10 })
    ).resolves.toMatchObject({ totalItems: 1 });
  });

  it('starts every account window when expiration is turned on instead of expiring old passwords', async () => {
    const longAgo = new Date(Date.now() - 120 * 86_400_000).toISOString();
    const admin = await insertUser({ passwordChangedAt: null, createdAt: longAgo });
    const caller = appRouter.createCaller(context(admin));

    await caller.passwordPolicy.update({ expirationDays: 90 });
    expect((await caller.auth.me()).user.passwordExpired).toBe(false);
    await expect(caller.users.list({ page: 1, perPage: 10 })).resolves.toMatchObject({
      totalItems: 1,
    });

    const settings = server.db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantId))
      .get()!.settings as Record<string, unknown>;
    expect(typeof settings.passwordExpirationStartedAt).toBe('string');
    server.db
      .update(tenants)
      .set({ settings: { ...settings, passwordExpirationStartedAt: longAgo } })
      .where(eq(tenants.id, tenantId))
      .run();
    await expectErrorCode(caller.users.list({ page: 1, perPage: 10 }), 'AUTH_PASSWORD_EXPIRED');

    const freshAdmin = await insertUser();
    await appRouter
      .createCaller(context(freshAdmin))
      .passwordPolicy.update({ expirationDays: null });
    const cleared = server.db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantId))
      .get()!.settings as Record<string, unknown>;
    expect(cleared.passwordExpirationStartedAt).toBeUndefined();
  });

  it('does not block staff who switched in by PIN when their account password expired', async () => {
    const oldDate = new Date(Date.now() - 45 * 86_400_000).toISOString();
    const cashier = await insertUser({
      role: 'cashier',
      passwordChangedAt: oldDate,
      createdAt: oldDate,
    });
    server.db
      .update(tenants)
      .set({ settings: { passwordPolicy: { ...DEFAULT_PASSWORD_POLICY, expirationDays: 30 } } })
      .where(eq(tenants.id, tenantId))
      .run();

    const pinContext = context(cashier);
    pinContext.user = { ...pinContext.user!, authMethod: 'staff_pin' };
    const pinCaller = appRouter.createCaller(pinContext);
    expect((await pinCaller.auth.me()).user.passwordExpired).toBe(false);
    await expect(pinCaller.auth.switchableCashiers()).resolves.toBeDefined();

    await expectErrorCode(
      appRouter.createCaller(context(cashier)).auth.switchableCashiers(),
      'AUTH_PASSWORD_EXPIRED'
    );
  });

  it('makes users replace an administrator-assigned password only when the policy asks for it', async () => {
    const admin = await insertUser({ role: 'admin', password: '1990' });
    const now = new Date().toISOString();
    server.db
      .insert(accountRecoveryCodes)
      .values({
        id: nanoid(),
        userId: admin.id,
        tenantId,
        codeHash: 'confirmed-placeholder',
        createdAt: now,
        confirmedAt: now,
      })
      .run();
    const deviceId = registerActiveDevice(admin.id);
    // Critical commands need a fresh idempotency envelope per call.
    const adminCaller = () => appRouter.createCaller(context(admin, criticalHeaders(deviceId)));

    // Policy off: an admin-assigned password is not flagged.
    const relaxed = await adminCaller().users.create({
      email: 'relaxed@example.com',
      name: 'Relaxed',
      password: '2024',
      role: 'cashier',
      isActive: true,
    });
    const relaxedUser: TestUser = { id: relaxed.id, email: relaxed.email, role: 'cashier' };
    expect((await appRouter.createCaller(context(relaxedUser)).auth.me()).user).toMatchObject({
      passwordChangeRequired: false,
    });

    await adminCaller().passwordPolicy.update({ requireChangeAfterAdminSet: true });
    const created = await adminCaller().users.create({
      email: 'assigned@example.com',
      name: 'Assigned',
      password: '2025',
      role: 'cashier',
      isActive: true,
    });
    const assigned: TestUser = { id: created.id, email: created.email, role: 'cashier' };
    const assignedCaller = appRouter.createCaller(context(assigned));
    expect((await assignedCaller.auth.me()).user.passwordChangeRequired).toBe(true);
    await expectErrorCode(
      assignedCaller.auth.switchableCashiers(),
      'AUTH_PASSWORD_CHANGE_REQUIRED'
    );

    // PIN sessions stay usable at the till.
    const pinContext = context(assigned);
    pinContext.user = { ...pinContext.user!, authMethod: 'staff_pin' };
    await expect(
      appRouter.createCaller(pinContext).auth.switchableCashiers()
    ).resolves.toBeDefined();

    // Choosing their own password clears the requirement.
    const assignedDevice = registerActiveDevice(assigned.id);
    await appRouter
      .createCaller(context(assigned, criticalHeaders(assignedDevice)))
      .auth.changePassword({ currentPassword: '2025', newPassword: '2026' });
    expect((await assignedCaller.auth.me()).user.passwordChangeRequired).toBe(false);

    // An admin reset flags the target, never the admin resetting their own password.
    await adminCaller().users.resetPassword({ id: assigned.id, newPassword: '3030' });
    expect((await assignedCaller.auth.me()).user.passwordChangeRequired).toBe(true);
    await adminCaller().users.resetPassword({ id: admin.id, newPassword: '4040' });
    expect((await adminCaller().auth.me()).user.passwordChangeRequired).toBe(false);

    // Turning the policy off releases anyone still flagged.
    await appRouter
      .createCaller(context(admin, criticalHeaders(deviceId)))
      .passwordPolicy.update({ requireChangeAfterAdminSet: false });
    await expect(assignedCaller.auth.switchableCashiers()).resolves.toBeDefined();
  });
});
