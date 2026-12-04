import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import NativeDatabase from 'better-sqlite3';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import {
  accountRecoveryCodes,
  auditLogs,
  loginAttempts,
  authRefreshFamilies,
  devices,
  idempotencyKeys,
  operationEffects,
  operationErrors,
  operationEvents,
  syncOutbox,
  tenants,
  users,
} from '../db/schema.js';
import { PASSWORD_POLICY_PRESETS } from '@puntovivo/shared/password-policy';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { hashPasswordSecurely, verifyPasswordSecurely } from '../security/passwords.js';
import {
  generateRecoveryCode,
  generateRecoveryCodeBatch,
  hashRecoveryCodeBatch,
  limitRecoveryVerification,
  normalizeRecoveryCode,
  RECOVERY_VERIFICATION_QUEUE,
  RECOVERY_VERIFICATION_SLOTS,
  replaceRecoveryCodeBatch,
} from '../security/accountRecovery.js';
import { __resetForTests as resetLoginRateLimit } from '../security/loginRateLimit.js';
import { makeEnvelopeHeadersProxy } from './utils/criticalCommandFixture.js';

const OLD_PASSWORD = 'OldOwnerPassword42!';
const NEW_PASSWORD = 'FreshOwnerPassword42!';

let server: PuntovivoServer;
let tenantId: string;

type TestUser = { id: string; email: string; role: NonNullable<Context['user']>['role'] };

function context(user?: TestUser, headers: Record<string, unknown> = {}): Context {
  const sessionUser = user ? { ...user, tenantId } : null;
  return {
    req: {
      server: server.app,
      headers,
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

async function insertUser(overrides: { role?: TestUser['role'] } = {}): Promise<TestUser> {
  const id = nanoid();
  const row = {
    id,
    tenantId,
    email: `${id.toLowerCase()}@example.com`,
    name: 'Store Owner',
    passwordHash: await hashPasswordSecurely(OLD_PASSWORD),
    role: overrides.role ?? 'admin',
    isActive: true,
  };
  server.db.insert(users).values(row).run();
  return { id, email: row.email, role: row.role };
}

function clearIdentities() {
  server.db.delete(accountRecoveryCodes).run();
  server.db.delete(authRefreshFamilies).run();
  server.db.delete(operationEffects).run();
  server.db.delete(operationErrors).run();
  server.db.delete(operationEvents).run();
  server.db.delete(idempotencyKeys).run();
  server.db.delete(syncOutbox).run();
  server.db.delete(devices).run();
  server.db.delete(auditLogs).run();
  server.db.delete(users).run();
}

async function passwordIs(userId: string, password: string): Promise<boolean> {
  const row = server.db.select().from(users).where(eq(users.id, userId)).get()!;
  return verifyPasswordSecurely(row.passwordHash, password);
}

function auditActions(): string[] {
  return server.db
    .select({ action: auditLogs.action })
    .from(auditLogs)
    .all()
    .map(row => row.action);
}

async function expectErrorCode(promise: Promise<unknown>, errorCode: string) {
  await expect(promise).rejects.toMatchObject({ cause: { errorCode } });
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', seedData: false, verbose: false });
  tenantId = nanoid();
  server.db
    .insert(tenants)
    .values({ id: tenantId, name: 'Recovery Store', slug: `recovery-${tenantId}`, settings: {} })
    .run();
});

afterAll(async () => {
  await server.close();
});

beforeEach(() => {
  resetLoginRateLimit(server.db);
  clearIdentities();
});

describe('recovery code format', () => {
  it('prints four groups of five unambiguous characters', () => {
    const code = generateRecoveryCode();
    expect(code).toMatch(/^[0-9A-HJKMNP-TV-Z]{5}(-[0-9A-HJKMNP-TV-Z]{5}){3}$/);
    expect(generateRecoveryCode()).not.toBe(code);
  });

  it('folds separators, case and look-alike letters into one canonical form', () => {
    expect(normalizeRecoveryCode(' ab0o1-il2c3 ')).toBe('AB001112C3');
  });
});

describe('auth.generateRecoveryCode', () => {
  it('stores only hashes and reports the 5-code batch as configured until the owner confirms it', async () => {
    const owner = await insertUser();
    const caller = appRouter.createCaller(context(owner));

    expect(await caller.auth.recoveryCodeStatus()).toEqual({
      configured: false,
      confirmed: false,
      remainingCount: 0,
      batchSize: 5,
      createdAt: null,
      confirmedAt: null,
      activeAdminCount: 1,
      activeUserCount: 1,
      emergencyRecoveryNotice: null,
      allowOsAuth: false,
    });
    const { code, codes } = await caller.auth.generateRecoveryCode({
      currentPassword: OLD_PASSWORD,
    });

    expect(codes).toHaveLength(5);
    expect(new Set(codes).size).toBe(5);
    expect(code).toBe(codes[0]);
    const stored = server.db.select().from(accountRecoveryCodes).all();
    expect(stored).toHaveLength(5);
    expect(stored.every(row => row.confirmedAt === null)).toBe(true);
    expect(stored.some(row => row.codeHash.includes(normalizeRecoveryCode(code)))).toBe(false);
    const verified = await Promise.all(
      stored.map(row => verifyPasswordSecurely(row.codeHash, normalizeRecoveryCode(code)))
    );
    expect(verified.filter(Boolean)).toHaveLength(1);
    expect(await caller.auth.recoveryCodeStatus()).toMatchObject({
      configured: true,
      confirmed: false,
      remainingCount: 5,
      batchSize: 5,
    });
    await caller.auth.confirmRecoveryCodes();
    expect(await caller.auth.recoveryCodeStatus()).toMatchObject({
      configured: true,
      confirmed: true,
      remainingCount: 5,
    });
    expect([...auditActions()].sort()).toEqual([
      'auth.recovery_code.confirmed',
      'auth.recovery_code.generated',
    ]);
  });

  it('replaces the previous batch when regenerated', async () => {
    const owner = await insertUser();
    const caller = appRouter.createCaller(context(owner));
    const first = await caller.auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });
    await caller.auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });

    expect(server.db.select().from(accountRecoveryCodes).all()).toHaveLength(5);
    await expectErrorCode(
      appRouter.createCaller(context()).auth.recoverWithCode({
        email: owner.email,
        recoveryCode: first.code,
        newPassword: NEW_PASSWORD,
      }),
      'AUTH_RECOVERY_INVALID'
    );
  });

  it('requires the current password', async () => {
    const owner = await insertUser();
    await expectErrorCode(
      appRouter
        .createCaller(context(owner))
        .auth.generateRecoveryCode({ currentPassword: 'WrongPassword42!' }),
      'AUTH_CURRENT_PASSWORD_INCORRECT'
    );
    expect(server.db.select().from(accountRecoveryCodes).all()).toHaveLength(0);
  });

  it('is limited to admins', async () => {
    const cashier = await insertUser({ role: 'cashier' });
    await expect(
      appRouter
        .createCaller(context(cashier))
        .auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
  });
});

describe('auth.recoverWithCode', () => {
  async function ownerWithCode() {
    const owner = await insertUser();
    const { code, codes } = await appRouter
      .createCaller(context(owner))
      .auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });
    server.db
      .insert(authRefreshFamilies)
      .values({
        id: nanoid(),
        tenantId,
        userId: owner.id,
        currentJti: nanoid(),
        expiresAt: new Date(Date.now() + 60_000).toISOString(),
      })
      .run();
    return { owner, code, codes };
  }

  it('sets the new password, consumes only the used code, keeps sibling codes and ends old sessions', async () => {
    const { owner, code, codes } = await ownerWithCode();
    const before = server.db.select().from(users).where(eq(users.id, owner.id)).get()!;

    const result = await appRouter.createCaller(context()).auth.recoverWithCode({
      email: owner.email.toUpperCase(),
      recoveryCode: code.toLowerCase().replaceAll('-', ' '),
      newPassword: NEW_PASSWORD,
    });
    expect(result).toEqual({ success: true, remainingCount: 4 });

    expect(await passwordIs(owner.id, NEW_PASSWORD)).toBe(true);
    expect(await passwordIs(owner.id, OLD_PASSWORD)).toBe(false);
    const after = server.db.select().from(users).where(eq(users.id, owner.id)).get()!;
    expect(after.sessionVersion).toBe(before.sessionVersion + 1);
    expect(server.db.select().from(accountRecoveryCodes).all()).toHaveLength(4);
    expect(server.db.select().from(authRefreshFamilies).all()).toHaveLength(0);
    expect(auditActions()).toContain('auth.recovered_with_code');

    // Consumed code cannot be reused, while the second code in the batch still works.
    await expectErrorCode(
      appRouter.createCaller(context()).auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: 'AnotherFreshPassword42!',
      }),
      'AUTH_RECOVERY_INVALID'
    );
    const secondResult = await appRouter.createCaller(context()).auth.recoverWithCode({
      email: owner.email,
      recoveryCode: codes[1]!,
      newPassword: 'AnotherFreshPassword42!',
    });
    expect(secondResult).toEqual({ success: true, remainingCount: 3 });

    const login = await appRouter
      .createCaller(context())
      .auth.login({ email: owner.email, password: 'AnotherFreshPassword42!' });
    expect(login.user.id).toBe(owner.id);
  });

  it('answers wrong codes, unknown emails and codeless accounts identically', async () => {
    const { owner } = await ownerWithCode();
    const codeless = await insertUser();
    const caller = appRouter.createCaller(context());
    for (const attempt of [
      { email: owner.email, recoveryCode: generateRecoveryCode() },
      { email: 'nobody@example.com', recoveryCode: generateRecoveryCode() },
      { email: codeless.email, recoveryCode: generateRecoveryCode() },
    ]) {
      await expectErrorCode(
        caller.auth.recoverWithCode({ ...attempt, newPassword: NEW_PASSWORD }),
        'AUTH_RECOVERY_INVALID'
      );
    }
    expect(await passwordIs(owner.id, OLD_PASSWORD)).toBe(true);
  });

  it('refuses a deactivated or demoted account even with the right code', async () => {
    const { owner, code } = await ownerWithCode();
    server.db.update(users).set({ role: 'cashier' }).where(eq(users.id, owner.id)).run();
    await expectErrorCode(
      appRouter.createCaller(context()).auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: NEW_PASSWORD,
      }),
      'AUTH_RECOVERY_INVALID'
    );
    server.db
      .update(users)
      .set({ role: 'admin', isActive: false })
      .where(eq(users.id, owner.id))
      .run();
    await expectErrorCode(
      appRouter.createCaller(context()).auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: NEW_PASSWORD,
      }),
      'AUTH_RECOVERY_INVALID'
    );
  });

  it('enforces the password policy before spending an attempt', async () => {
    const { owner, code } = await ownerWithCode();
    await expect(
      appRouter.createCaller(context()).auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: '123',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
    expect(server.db.select().from(accountRecoveryCodes).all()).toHaveLength(5);
  });

  it('locks the email after repeated wrong codes without touching login attempts', async () => {
    const { owner, code } = await ownerWithCode();
    const caller = appRouter.createCaller(context());
    for (let attempt = 0; attempt < 5; attempt += 1) {
      await expectErrorCode(
        caller.auth.recoverWithCode({
          email: owner.email,
          recoveryCode: generateRecoveryCode(),
          newPassword: NEW_PASSWORD,
        }),
        'AUTH_RECOVERY_INVALID'
      );
    }
    await expect(
      caller.auth.recoverWithCode({
        email: owner.email,
        recoveryCode: code,
        newPassword: NEW_PASSWORD,
      })
    ).rejects.toMatchObject({ code: 'TOO_MANY_REQUESTS' });
    const login = await caller.auth.login({ email: owner.email, password: OLD_PASSWORD });
    expect(login.user.id).toBe(owner.id);
  });

  it('stops a concurrent burst at the email lock instead of verifying every queued attempt', async () => {
    const { owner } = await ownerWithCode();
    const caller = appRouter.createCaller(context());
    const results = await Promise.allSettled(
      Array.from({ length: 6 }, () =>
        caller.auth.recoverWithCode({
          email: owner.email,
          recoveryCode: generateRecoveryCode(),
          newPassword: NEW_PASSWORD,
        })
      )
    );
    const codes = results.map(result =>
      result.status === 'rejected' ? (result.reason as { code: string }).code : 'OK'
    );
    expect(codes.filter(code => code === 'UNAUTHORIZED')).toHaveLength(5);
    expect(codes.filter(code => code === 'TOO_MANY_REQUESTS')).toHaveLength(1);
  });

  it('counts queued attempts against the throttle and refuses attempts once the queue is full', async () => {
    const releases: Array<() => void> = [];
    const blockers = Array.from({ length: RECOVERY_VERIFICATION_SLOTS }, () =>
      limitRecoveryVerification.run(() => new Promise<void>(resolve => releases.push(resolve)))
    );
    const caller = appRouter.createCaller(context());
    const attempt = (index: number) =>
      caller.auth.recoverWithCode({
        email: `burst-${index}@example.com`,
        recoveryCode: generateRecoveryCode(),
        newPassword: NEW_PASSWORD,
      });
    const ipCount = () =>
      server.db
        .select({ count: loginAttempts.count })
        .from(loginAttempts)
        .where(and(eq(loginAttempts.kind, 'ip'), eq(loginAttempts.key, '127.0.0.1')))
        .get()?.count ?? 0;

    const queued = Array.from({ length: RECOVERY_VERIFICATION_QUEUE }, (_, index) =>
      attempt(index)
    );
    await new Promise(resolve => setImmediate(resolve));
    // Every slot is held, so nothing has verified yet: the count is the reservation.
    expect(ipCount()).toBe(RECOVERY_VERIFICATION_QUEUE);

    await expect(attempt(RECOVERY_VERIFICATION_QUEUE)).rejects.toMatchObject({
      code: 'TOO_MANY_REQUESTS',
      cause: { errorCode: 'AUTH_RATE_LIMIT_EXCEEDED' },
    });
    expect(ipCount()).toBe(RECOVERY_VERIFICATION_QUEUE);

    releases.forEach(release => release());
    await Promise.all(blockers);
    const results = await Promise.allSettled(queued);
    expect(results.map(result => result.status)).toEqual(
      Array(RECOVERY_VERIFICATION_QUEUE).fill('rejected')
    );
    expect(ipCount()).toBe(RECOVERY_VERIFICATION_QUEUE);
  });

  it('is reachable over HTTP before any session exists', async () => {
    const { owner, code } = await ownerWithCode();
    const response = await server.app.inject({
      method: 'POST',
      url: '/api/trpc/auth.recoverWithCode?batch=1',
      headers: { 'content-type': 'application/json' },
      payload: JSON.stringify({
        '0': { email: owner.email, recoveryCode: code, newPassword: NEW_PASSWORD },
      }),
    });
    expect(response.statusCode).toBe(200);
    expect(await passwordIs(owner.id, NEW_PASSWORD)).toBe(true);
  });
});

describe('local owner recovery', () => {
  it('is available only to a sole active admin without a recovery code', async () => {
    expect(server.localOwnerRecovery.isAvailable()).toBe(false);
    const owner = await insertUser();
    expect(server.localOwnerRecovery.isAvailable()).toBe(true);

    const cashier = await insertUser({ role: 'cashier' });
    expect(server.localOwnerRecovery.isAvailable()).toBe(false);
    server.db.update(users).set({ isActive: false }).where(eq(users.id, cashier.id)).run();
    expect(server.localOwnerRecovery.isAvailable()).toBe(true);

    const ownerCaller = appRouter.createCaller(context(owner));
    await ownerCaller.auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });
    // Generated but not yet saved: the local path stays open until the owner confirms.
    expect(server.localOwnerRecovery.isAvailable()).toBe(true);
    await ownerCaller.auth.confirmRecoveryCodes();
    expect(server.localOwnerRecovery.isAvailable()).toBe(false);
  });

  it('is unavailable when the only active user is not an admin', async () => {
    await insertUser({ role: 'manager' });
    expect(server.localOwnerRecovery.isAvailable()).toBe(false);
  });

  it('resets the owner password and records the audit row', async () => {
    const owner = await insertUser();
    await expect(
      server.localOwnerRecovery.recover({ email: owner.email, newPassword: NEW_PASSWORD })
    ).resolves.toEqual({ recovered: true });

    expect(await passwordIs(owner.id, NEW_PASSWORD)).toBe(true);
    const audit = server.db
      .select()
      .from(auditLogs)
      .where(and(eq(auditLogs.action, 'auth.owner_recovered_locally')))
      .get();
    expect(audit).toMatchObject({ actorId: owner.id, resourceId: owner.id, tenantId });
  });

  it('rejects another email, a weak password and ineligible installations', async () => {
    const owner = await insertUser();
    await expectErrorCode(
      server.localOwnerRecovery.recover({
        email: 'someone@example.com',
        newPassword: NEW_PASSWORD,
      }),
      'AUTH_LOCAL_RECOVERY_EMAIL_MISMATCH'
    );
    await expectErrorCode(
      server.localOwnerRecovery.recover({ email: owner.email, newPassword: '123' }),
      'AUTH_PASSWORD_POLICY'
    );
    await insertUser({ role: 'cashier' });
    await expectErrorCode(
      server.localOwnerRecovery.recover({ email: owner.email, newPassword: NEW_PASSWORD }),
      'AUTH_LOCAL_RECOVERY_UNAVAILABLE'
    );
    expect(await passwordIs(owner.id, OLD_PASSWORD)).toBe(true);
  });

  it('does not spend the attempt budget on passwords the policy rejects', async () => {
    const owner = await insertUser();
    await appRouter
      .createCaller(context(owner))
      .passwordPolicy.update(PASSWORD_POLICY_PRESETS.strict);
    for (let i = 0; i < 6; i += 1) {
      await expectErrorCode(
        server.localOwnerRecovery.recover({ email: owner.email, newPassword: '1995' }),
        'AUTH_PASSWORD_POLICY'
      );
    }
    await expect(
      server.localOwnerRecovery.recover({ email: owner.email, newPassword: NEW_PASSWORD })
    ).resolves.toEqual({ recovered: true });
  });

  it('stays available while initial codes remain unconfirmed and closes once confirmed', async () => {
    const owner = await insertUser();
    const codes = generateRecoveryCodeBatch(5);
    const entries = await hashRecoveryCodeBatch(codes);
    replaceRecoveryCodeBatch(server.db, {
      userId: owner.id,
      tenantId,
      entries,
      now: new Date().toISOString(),
      confirmedAt: null,
    });

    const caller = appRouter.createCaller(context(owner));
    expect(await caller.auth.recoveryCodeStatus()).toMatchObject({
      configured: true,
      confirmed: false,
      remainingCount: 5,
    });
    expect(server.localOwnerRecovery.isAvailable()).toBe(true);

    const confirmed = await caller.auth.confirmRecoveryCodes();
    expect(confirmed).toEqual({ confirmed: true, remainingCount: 5 });
    expect(auditActions()).toContain('auth.recovery_code.confirmed');
    expect(server.localOwnerRecovery.isAvailable()).toBe(false);

    // Idempotent second call does not emit duplicate audit rows.
    const auditCountBefore = auditActions().length;
    await caller.auth.confirmRecoveryCodes();
    expect(auditActions()).toHaveLength(auditCountBefore);
  });

  it('accepts an unconfirmed code via recoverWithCode and confirms remaining sibling codes', async () => {
    const owner = await insertUser();
    const codes = generateRecoveryCodeBatch(5);
    const entries = await hashRecoveryCodeBatch(codes);
    replaceRecoveryCodeBatch(server.db, {
      userId: owner.id,
      tenantId,
      entries,
      now: new Date().toISOString(),
      confirmedAt: null,
    });

    const res = await appRouter.createCaller(context()).auth.recoverWithCode({
      email: owner.email,
      recoveryCode: codes[0]!,
      newPassword: NEW_PASSWORD,
    });
    expect(res).toEqual({ success: true, remainingCount: 4 });
    expect(server.localOwnerRecovery.isAvailable()).toBe(false);
  });
});

describe('multi-user recovery codes guardrail', () => {
  it('blocks adding or reactivating the first non-admin staff until recovery codes are confirmed, while allowing a backup admin', async () => {
    const owner = await insertUser({ role: 'admin' });
    const device = await registerDeviceService(server.db, {
      tenantId,
      userId: owner.id,
      kind: 'web',
      name: 'guardrail-test',
    });
    const adminCaller = () =>
      appRouter.createCaller(
        context(owner, makeEnvelopeHeadersProxy({ getDeviceId: () => device.deviceId }))
      );

    // Active cashier is rejected while the sole admin has no confirmed recovery codes.
    await expectErrorCode(
      adminCaller().users.create({
        email: 'cashier-blocked@example.com',
        name: 'Cashier',
        password: NEW_PASSWORD,
        role: 'cashier',
        isActive: true,
      }),
      'AUTH_RECOVERY_CODES_REQUIRED'
    );

    // Inactive cashier is allowed, but activating them while still unconfirmed is blocked.
    const inactiveCashier = await adminCaller().users.create({
      email: 'cashier-inactive@example.com',
      name: 'Inactive Cashier',
      password: NEW_PASSWORD,
      role: 'cashier',
      isActive: false,
    });
    await expectErrorCode(
      adminCaller().users.update({ id: inactiveCashier.id, isActive: true }),
      'AUTH_RECOVERY_CODES_REQUIRED'
    );

    // Adding a backup admin is always allowed.
    const backupAdmin = await adminCaller().users.create({
      email: 'backup-admin@example.com',
      name: 'Backup Admin',
      password: NEW_PASSWORD,
      role: 'admin',
      isActive: true,
    });
    expect(backupAdmin.role).toBe('admin');

    // Demoting that backup admin to cashier while the remaining admin still lacks
    // confirmed recovery codes must be rejected so the tenant cannot lose recovery.
    await expectErrorCode(
      adminCaller().users.update({ id: backupAdmin.id, role: 'cashier' }),
      'AUTH_RECOVERY_CODES_REQUIRED'
    );

    // Two active admins let staff in; deactivating the backup admin afterwards must still be
    // rejected because it would leave a sole admin without confirmed codes next to active staff.
    await adminCaller().users.create({
      email: 'cashier-with-backup@example.com',
      name: 'Cashier With Backup',
      password: NEW_PASSWORD,
      role: 'cashier',
      isActive: true,
    });
    await expectErrorCode(
      adminCaller().users.update({ id: backupAdmin.id, isActive: false }),
      'AUTH_RECOVERY_CODES_REQUIRED'
    );

    // Removing the backup admin restores single-admin state; generating codes unlocks staff creation.
    server.db.update(users).set({ isActive: false }).where(eq(users.id, backupAdmin.id)).run();
    await adminCaller().auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });
    // Generated but not yet saved still counts as unconfirmed for the guardrail.
    await expectErrorCode(
      adminCaller().users.update({ id: inactiveCashier.id, isActive: true }),
      'AUTH_RECOVERY_CODES_REQUIRED'
    );
    await adminCaller().auth.confirmRecoveryCodes();

    const createdCashier = await adminCaller().users.create({
      email: 'cashier-allowed@example.com',
      name: 'Allowed Cashier',
      password: NEW_PASSWORD,
      role: 'cashier',
      isActive: true,
    });
    expect(createdCashier.email).toBe('cashier-allowed@example.com');
  });
});

for (const encrypted of [false, true]) {
  describe(`0121_recovery_codes_batch migration (encrypted=${encrypted})`, () => {
    it('rebuilds a populated N-1 account_recovery_codes table preserving legacy confirmed codes and FK integrity', () => {
      const directory = mkdtempSync(join(tmpdir(), 'puntovivo-recovery-0121-'));
      const db = new NativeDatabase(join(directory, 'n-1.db'));
      try {
        if (encrypted) {
          db.pragma("cipher = 'sqlcipher'");
          db.pragma('legacy = 4');
          db.pragma(`key = "x'${'ab'.repeat(32)}'"`);
        }
        db.pragma('foreign_keys = ON');
        db.exec(`
        CREATE TABLE tenants (id TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE users (id TEXT PRIMARY KEY NOT NULL, tenant_id TEXT NOT NULL REFERENCES tenants(id));
        CREATE TABLE account_recovery_codes (
          user_id TEXT PRIMARY KEY NOT NULL REFERENCES users(id),
          tenant_id TEXT NOT NULL REFERENCES tenants(id),
          code_hash TEXT NOT NULL,
          created_at TEXT DEFAULT (datetime('now')) NOT NULL
        );
        CREATE INDEX idx_account_recovery_codes_tenant ON account_recovery_codes (tenant_id);
      `);
        db.prepare('INSERT INTO tenants (id) VALUES (?)').run('t1');
        db.prepare('INSERT INTO users (id, tenant_id) VALUES (?, ?)').run('u1', 't1');
        db.prepare(
          'INSERT INTO account_recovery_codes (user_id, tenant_id, code_hash, created_at) VALUES (?, ?, ?, ?)'
        ).run('u1', 't1', '$argon2id$legacy-hash', '2026-10-01T12:00:00.000Z');

        const migrationSql = readFileSync(
          join(import.meta.dirname, '../db/migrations/0121_recovery_codes_batch.sql'),
          'utf8'
        );
        for (const statement of migrationSql.split('--> statement-breakpoint')) {
          const trimmed = statement.trim();
          if (trimmed) db.exec(trimmed);
        }

        expect(db.pragma('foreign_key_check')).toEqual([]);
        const rows = db.prepare('SELECT * FROM account_recovery_codes').all();
        expect(rows).toEqual([
          {
            id: 'legacy-u1',
            user_id: 'u1',
            tenant_id: 't1',
            code_hash: '$argon2id$legacy-hash',
            created_at: '2026-10-01T12:00:00.000Z',
            confirmed_at: '2026-10-01T12:00:00.000Z',
          },
        ]);
      } finally {
        db.close();
        rmSync(directory, { recursive: true, force: true });
      }
    });
  });
}
