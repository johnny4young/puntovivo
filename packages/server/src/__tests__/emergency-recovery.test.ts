import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import Database from 'better-sqlite3';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { closeDatabase } from '../db/index.js';
import {
  accountRecoveryCodes,
  auditLogs,
  tenants,
  userPasswordMetadata,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { hashPasswordSecurely, verifyPasswordSecurely } from '../security/passwords.js';
import {
  __resetForTests as resetLoginRateLimit,
  registerFailure as registerLoginFailure,
} from '../security/loginRateLimit.js';
import { recoveryAttemptKey } from '../security/accountRecovery.js';
import {
  EMERGENCY_RECOVERY_ENV_FLAG,
  issueEmergencyRecoveryCode,
} from '../services/installation/emergency-recovery.js';
import {
  parseServerEmergencyCliRequest,
  runServerEmergencyCli,
  withShellAuthorization,
} from '../scripts/emergency-recovery.js';

const OLD_PASSWORD = 'OldAdminPassword42!';
const NEW_PASSWORD = 'NewAdminPassword42!';

let server: PuntovivoServer;
let tenantId: string;
let tempDir: string;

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
      name: 'Admin User',
      passwordHash: await hashPasswordSecurely(OLD_PASSWORD),
      role: overrides.role ?? 'admin',
      isActive: overrides.isActive ?? true,
    })
    .run();
  return { id, email, role: overrides.role ?? 'admin' };
}

beforeAll(async () => {
  tempDir = mkdtempSync(join(tmpdir(), 'puntovivo-emerg-'));
  server = await createServer({
    dbPath: ':memory:',
    port: 0,
    seedData: false,
  });
  tenantId = nanoid();
  server.db
    .insert(tenants)
    .values({ id: tenantId, name: 'Test Store', slug: `store-${tenantId}`, isActive: true })
    .run();
});

afterAll(async () => {
  await server.close();
  rmSync(tempDir, { recursive: true, force: true });
});

beforeEach(() => {
  resetLoginRateLimit();
  server.db.delete(accountRecoveryCodes).run();
  server.db.delete(userPasswordMetadata).run();
  server.db.delete(auditLogs).run();
  server.db.delete(users).run();
});

describe('server emergency CLI parser', () => {
  it('fails closed when authorization env flag, valid email, or absolute --output is missing', () => {
    expect(() =>
      parseServerEmergencyCliRequest({ argv: ['--email=admin@store.com'], env: {} })
    ).toThrow(/PUNTOVIVO_EMERGENCY_RECOVERY=1/);

    expect(() =>
      parseServerEmergencyCliRequest({
        argv: ['--email=not-an-email'],
        env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
      })
    ).toThrow(/valid administrator email/);

    expect(() =>
      parseServerEmergencyCliRequest({
        argv: ['--email=admin@store.com', '--output=relative.txt'],
        env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
      })
    ).toThrow(/absolute file path/);

    expect(() =>
      parseServerEmergencyCliRequest({
        argv: ['--email=admin@store.com', '--output'],
        env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
      })
    ).toThrow(/absolute file path/);

    expect(() =>
      parseServerEmergencyCliRequest({
        argv: ['--email=admin@store.com', '--db'],
        env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
      })
    ).toThrow(/non-empty database file path/);
  });

  it('ignores an authorization flag that only a .env file supplied', () => {
    const afterDotenv = { [EMERGENCY_RECOVERY_ENV_FLAG]: '1', DATABASE_URL: '/tmp/x.db' };
    expect(() =>
      parseServerEmergencyCliRequest({
        argv: ['--email=admin@store.com'],
        env: withShellAuthorization(afterDotenv, undefined),
      })
    ).toThrow(/PUNTOVIVO_EMERGENCY_RECOVERY=1/);
    expect(
      parseServerEmergencyCliRequest({
        argv: ['--email=admin@store.com'],
        env: withShellAuthorization(afterDotenv, '1'),
      }).dbPath
    ).toBe('/tmp/x.db');
  });

  it('parses both inline and space-separated arguments', () => {
    const outFile = join(tempDir, 'code.txt');
    const parsed = parseServerEmergencyCliRequest({
      argv: ['--email', 'Admin@Store.com', '--output', outFile, '--db', './my.db'],
      env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1', PUNTOVIVO_DB_KEY: 'secret-key' },
      cwd: tempDir,
    });
    expect(parsed).toEqual({
      email: 'admin@store.com',
      dbPath: join(tempDir, 'my.db'),
      encryptionKey: 'secret-key',
      outputPath: outFile,
    });
  });
});

describe('emergency recovery code lifecycle', () => {
  it('issues a 15-min emergency code without disturbing standard codes and writes audit evidence', async () => {
    const admin = await insertUser();
    const adminCaller = appRouter.createCaller(context(admin));
    const batch = await adminCaller.auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });
    expect(batch.codes).toHaveLength(5);

    const now = new Date('2026-12-03T12:00:00.000Z');
    const issued = await issueEmergencyRecoveryCode(server.db, {
      email: admin.email,
      source: 'server_cli',
      now,
    });
    expect(issued.email).toBe(admin.email);
    expect(issued.ttlMinutes).toBe(15);
    expect(issued.expiresAt).toBe('2026-12-03T12:15:00.000Z');

    // Standard batch remains 5 codes; status excludes emergency rows.
    const status = await adminCaller.auth.recoveryCodeStatus();
    expect(status.remainingCount).toBe(5);
    expect(status.emergencyRecoveryNotices).toEqual([]);

    const issuedAudit = server.db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'auth.emergency_recovery_issued'))
      .all();
    expect(issuedAudit).toHaveLength(1);
    expect(issuedAudit[0]?.metadata).toMatchObject({ source: 'server_cli', ttlMinutes: 15 });

    // Re-issuing replaces only the prior emergency row.
    const second = await issueEmergencyRecoveryCode(server.db, {
      email: admin.email,
      source: 'desktop_cli',
      now: new Date('2026-12-03T12:01:00.000Z'),
    });
    const emergencyRows = server.db
      .select()
      .from(accountRecoveryCodes)
      .where(
        and(eq(accountRecoveryCodes.userId, admin.id), eq(accountRecoveryCodes.kind, 'emergency'))
      )
      .all();
    expect(emergencyRows).toHaveLength(1);
    expect(second.code).not.toBe(issued.code);
  });

  it('rejects non-admin or inactive accounts', async () => {
    const cashier = await insertUser({ role: 'cashier' });
    const inactiveAdmin = await insertUser({ role: 'admin', isActive: false });

    await expect(
      issueEmergencyRecoveryCode(server.db, { email: cashier.email, source: 'server_cli' })
    ).rejects.toThrow(/No active administrator/);
    await expect(
      issueEmergencyRecoveryCode(server.db, { email: inactiveAdmin.email, source: 'server_cli' })
    ).rejects.toThrow(/No active administrator/);
    await expect(
      issueEmergencyRecoveryCode(server.db, { email: 'missing@example.com', source: 'server_cli' })
    ).rejects.toThrow(/No active administrator/);
  });

  it('recovers password with an emergency code, preserves standard batch, sets notice, and clears it on acknowledge', async () => {
    const admin = await insertUser();
    const adminCaller = appRouter.createCaller(context(admin));
    await adminCaller.auth.generateRecoveryCode({ currentPassword: OLD_PASSWORD });

    const issued = await issueEmergencyRecoveryCode(server.db, {
      email: admin.email,
      source: 'desktop_cli',
    });

    const publicCaller = appRouter.createCaller(context());
    const recovered = await publicCaller.auth.recoverWithCode({
      email: admin.email,
      recoveryCode: issued.code,
      newPassword: NEW_PASSWORD,
    });
    expect(recovered).toEqual({ success: true, remainingCount: 5 });

    const userRow = server.db.select().from(users).where(eq(users.id, admin.id)).get()!;
    expect(await verifyPasswordSecurely(userRow.passwordHash, NEW_PASSWORD)).toBe(true);

    // Emergency code is single-use and consumed; standard codes remain intact.
    const statusAfter = await adminCaller.auth.recoveryCodeStatus();
    expect(statusAfter.remainingCount).toBe(5);
    expect(statusAfter.emergencyRecoveryNotices).toMatchObject([
      {
        email: admin.email,
        self: true,
        method: 'emergency_code',
      },
    ]);

    const recoveredAudit = server.db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'auth.recovered_with_code'))
      .get();
    expect(recoveredAudit?.metadata).toMatchObject({ remainingCount: 5, codeKind: 'emergency' });

    // Reusing the same emergency code fails with generic AUTH_RECOVERY_INVALID.
    await expect(
      publicCaller.auth.recoverWithCode({
        email: admin.email,
        recoveryCode: issued.code,
        newPassword: 'AnotherPassword42!',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_RECOVERY_INVALID' } });

    // Acknowledging clears the security notice banner flag.
    await acknowledgeShownNotices(adminCaller);
    const statusCleared = await adminCaller.auth.recoveryCodeStatus();
    expect(statusCleared.emergencyRecoveryNotices).toEqual([]);
  });

  it('clears a prior recovery lockout so a freshly issued code works within its TTL', async () => {
    const admin = await insertUser();
    for (let attempt = 0; attempt < 5; attempt += 1) {
      registerLoginFailure(server.db, '10.0.0.9', recoveryAttemptKey(admin.email));
    }
    const issued = await issueEmergencyRecoveryCode(server.db, {
      email: admin.email,
      source: 'server_cli',
    });

    await expect(
      appRouter.createCaller(context()).auth.recoverWithCode({
        email: admin.email,
        recoveryCode: issued.code,
        newPassword: NEW_PASSWORD,
      })
    ).resolves.toMatchObject({ success: true });
  });

  it('never stores an emergency code without an expiry or an unknown kind', async () => {
    const admin = await insertUser();
    const row = { userId: admin.id, tenantId, codeHash: 'h' };
    expect(() =>
      server.db
        .insert(accountRecoveryCodes)
        .values({ ...row, id: nanoid(), kind: 'emergency', expiresAt: null })
        .run()
    ).toThrow(/chk_account_recovery_codes_emergency_expiry/);
    expect(() =>
      server.db
        .insert(accountRecoveryCodes)
        .values({ ...row, id: nanoid(), kind: 'master' as 'standard' })
        .run()
    ).toThrow(/chk_account_recovery_codes_kind/);
  });

  it('shows the notice to every admin until each one dismisses their own view', async () => {
    const admin = await insertUser();
    const otherAdmin = await insertUser();
    const recoverAdmin = async () => {
      const issued = await issueEmergencyRecoveryCode(server.db, {
        email: admin.email,
        source: 'desktop_cli',
      });
      await appRouter.createCaller(context()).auth.recoverWithCode({
        email: admin.email,
        recoveryCode: issued.code,
        newPassword: NEW_PASSWORD,
      });
    };
    const acknowledgements = () =>
      server.db
        .select()
        .from(auditLogs)
        .where(eq(auditLogs.action, 'auth.emergency_recovery_acknowledged'))
        .all();
    const adminCaller = appRouter.createCaller(context(admin));
    const otherCaller = appRouter.createCaller(context(otherAdmin));

    await recoverAdmin();
    expect((await otherCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toMatchObject([
      {
        email: admin.email,
        self: false,
      },
    ]);

    // The recovered session dismisses only its own view; replaying the same ack is a no-op.
    const shown = (await adminCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices.map(
      ({ recoveredUserId, at }) => ({ recoveredUserId, at })
    );
    await adminCaller.auth.acknowledgeEmergencyRecovery({ notices: shown });
    await adminCaller.auth.acknowledgeEmergencyRecovery({ notices: shown });
    expect((await adminCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toEqual([]);
    expect((await otherCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toHaveLength(1);
    expect(acknowledgements()).toHaveLength(1);
    expect(acknowledgements()[0]).toMatchObject({
      actorId: admin.id,
      resourceId: admin.id,
      tenantId,
    });

    await acknowledgeShownNotices(otherCaller);
    expect((await otherCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toEqual([]);
    expect(acknowledgements()).toHaveLength(2);

    // A later emergency recovery brings the notice back for everyone.
    await recoverAdmin();
    expect((await adminCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toHaveLength(1);
    expect((await otherCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toHaveLength(1);
  });

  it('keeps an earlier recovery visible when the actor then recovers their own account', async () => {
    const actor = await insertUser();
    const victim = await insertUser();
    const observer = await insertUser();
    const recover = async (email: string) => {
      const issued = await issueEmergencyRecoveryCode(server.db, { email, source: 'desktop_cli' });
      await appRouter.createCaller(context()).auth.recoverWithCode({
        email,
        recoveryCode: issued.code,
        newPassword: NEW_PASSWORD,
      });
    };
    const observerCaller = appRouter.createCaller(context(observer));

    await recover(victim.email);
    await new Promise(resolve => setTimeout(resolve, 5));
    await recover(actor.email);

    const notices = (await observerCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices;
    expect(notices.map(notice => notice.email)).toEqual([actor.email, victim.email]);

    // Acking only the newest one leaves the earlier recovery pending.
    await observerCaller.auth.acknowledgeEmergencyRecovery({
      notices: [{ recoveredUserId: notices[0]!.recoveredUserId, at: notices[0]!.at }],
    });
    expect((await observerCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toMatchObject(
      [{ email: victim.email }]
    );

    // A notice the admin was never shown (stale timestamp) is not acknowledged.
    await observerCaller.auth.acknowledgeEmergencyRecovery({
      notices: [{ recoveredUserId: victim.id, at: '2000-01-01T00:00:00.000Z' }],
    });
    expect((await observerCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toHaveLength(
      1
    );

    await acknowledgeShownNotices(observerCaller);
    expect((await observerCaller.auth.recoveryCodeStatus()).emergencyRecoveryNotices).toEqual([]);
  });

  it('never shows another tenant emergency recovery', async () => {
    const admin = await insertUser();
    const otherTenantId = nanoid();
    const otherUserId = nanoid();
    server.db
      .insert(tenants)
      .values({ id: otherTenantId, name: 'Other', slug: `other-${otherTenantId}`, isActive: true })
      .run();
    server.db
      .insert(users)
      .values({
        id: otherUserId,
        tenantId: otherTenantId,
        email: `${otherUserId.toLowerCase()}@other.example.com`,
        name: 'Other Admin',
        passwordHash: await hashPasswordSecurely(OLD_PASSWORD),
        role: 'admin',
        isActive: true,
      })
      .run();
    server.db
      .insert(userPasswordMetadata)
      .values({
        userId: otherUserId,
        tenantId: otherTenantId,
        emergencyRecoveryNoticeAt: new Date().toISOString(),
      })
      .run();

    const status = await appRouter.createCaller(context(admin)).auth.recoveryCodeStatus();
    expect(status.emergencyRecoveryNotices).toEqual([]);
  });

  it('lets exactly one of two racing redemptions of an emergency code succeed', async () => {
    const admin = await insertUser();
    const issued = await issueEmergencyRecoveryCode(server.db, {
      email: admin.email,
      source: 'server_cli',
    });
    const publicCaller = appRouter.createCaller(context());
    const outcomes = await Promise.allSettled(
      ['RaceWinnerPassword42!', 'RaceLoserPassword42!'].map(newPassword =>
        publicCaller.auth.recoverWithCode({
          email: admin.email,
          recoveryCode: issued.code,
          newPassword,
        })
      )
    );
    const fulfilled = outcomes.filter(outcome => outcome.status === 'fulfilled');
    const rejected = outcomes.filter(
      (outcome): outcome is PromiseRejectedResult => outcome.status === 'rejected'
    );
    expect(fulfilled).toHaveLength(1);
    expect(rejected).toHaveLength(1);
    expect(rejected[0]?.reason).toMatchObject({ cause: { errorCode: 'AUTH_RECOVERY_INVALID' } });
    const recoveries = server.db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.action, 'auth.recovered_with_code'))
      .all();
    expect(recoveries).toHaveLength(1);
  });

  it('rejects expired emergency codes with identical AUTH_RECOVERY_INVALID', async () => {
    const admin = await insertUser();
    const expiredAt = new Date(Date.now() - 20 * 60_000);
    const issued = await issueEmergencyRecoveryCode(server.db, {
      email: admin.email,
      source: 'server_cli',
      ttlMinutes: 15,
      now: expiredAt,
    });

    const publicCaller = appRouter.createCaller(context());
    await expect(
      publicCaller.auth.recoverWithCode({
        email: admin.email,
        recoveryCode: issued.code,
        newPassword: NEW_PASSWORD,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_RECOVERY_INVALID' } });
  });

  async function reopenMemoryServer() {
    server = await createServer({
      dbPath: ':memory:',
      port: 0,
      seedData: false,
    });
    server.db
      .insert(tenants)
      .values({ id: tenantId, name: 'Test Store', slug: `store-${tenantId}`, isActive: true })
      .run();
  }

  it('runs standalone CLI end-to-end with 0600 output file and never writes an empty file on failure', async () => {
    await server.close();
    closeDatabase();
    try {
      const fileDbPath = join(tempDir, 'cli-test.db');
      const fileServer = await createServer({
        dbPath: fileDbPath,
        port: 0,
        seedData: false,
      });
      const tId = nanoid();
      const adminEmail = 'cli-owner@example.com';
      fileServer.db
        .insert(tenants)
        .values({ id: tId, name: 'CLI Store', slug: 'cli-store', isActive: true })
        .run();
      fileServer.db
        .insert(users)
        .values({
          id: nanoid(),
          tenantId: tId,
          email: adminEmail,
          name: 'CLI Owner',
          passwordHash: await hashPasswordSecurely(OLD_PASSWORD),
          role: 'admin',
          isActive: true,
        })
        .run();
      await fileServer.close();
      closeDatabase();

      // A DB with pending migrations is refused instead of being upgraded by the CLI.
      const behindDb = join(tempDir, 'cli-behind.db');
      copyFileSync(fileDbPath, behindDb);
      const raw = new Database(behindDb);
      raw
        .prepare(
          'DELETE FROM __drizzle_migrations WHERE created_at = (SELECT MAX(created_at) FROM __drizzle_migrations)'
        )
        .run();
      const appliedBefore = raw.prepare('SELECT COUNT(*) AS n FROM __drizzle_migrations').get();
      raw.close();
      await expect(
        runServerEmergencyCli({
          argv: ['--db', behindDb, '--email', adminEmail],
          env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
        })
      ).rejects.toThrow(/OLDER than this build/);
      const rawAfter = new Database(behindDb);
      expect(rawAfter.prepare('SELECT COUNT(*) AS n FROM __drizzle_migrations').get()).toEqual(
        appliedBefore
      );
      rawAfter.close();

      if (process.platform !== 'win32') {
        const readOnlyDir = mkdtempSync(join(tmpdir(), 'puntovivo-emerg-ro-'));
        chmodSync(readOnlyDir, 0o500);
        try {
          await expect(
            runServerEmergencyCli({
              argv: [
                '--db',
                fileDbPath,
                '--email',
                adminEmail,
                '--output',
                join(readOnlyDir, 'c.txt'),
              ],
              env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
            })
          ).rejects.toThrow(/not writable/);
        } finally {
          chmodSync(readOnlyDir, 0o700);
          rmSync(readOnlyDir, { recursive: true, force: true });
        }
      }

      // A database held open by a live server is refused before anything is written.
      const liveServer = new Database(fileDbPath);
      liveServer.pragma('journal_mode = WAL');
      liveServer.prepare('SELECT COUNT(*) FROM users').get();
      try {
        await expect(
          runServerEmergencyCli({
            argv: ['--db', fileDbPath, '--email', adminEmail],
            env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
          })
        ).rejects.toThrow(/open in another process\. Stop the Puntovivo server/);
      } finally {
        liveServer.close();
      }
      const emergencyRowsWhileLive = new Database(fileDbPath);
      expect(
        emergencyRowsWhileLive
          .prepare("SELECT COUNT(*) AS n FROM account_recovery_codes WHERE kind = 'emergency'")
          .get()
      ).toEqual({ n: 0 });
      emergencyRowsWhileLive.close();

      const missingDb = join(tempDir, 'does-not-exist.db');
      await expect(
        runServerEmergencyCli({
          argv: ['--db', missingDb, '--email', adminEmail],
          env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
        })
      ).rejects.toThrow(/Database file not found/);
      expect(existsSync(missingDb)).toBe(false);

      const failedOut = join(tempDir, 'should-not-exist.txt');
      await expect(
        runServerEmergencyCli({
          argv: ['--db', fileDbPath, '--email', 'unknown@example.com', '--output', failedOut],
          env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
        })
      ).rejects.toThrow(/No active administrator/);
      expect(existsSync(failedOut)).toBe(false);

      const okOut = join(tempDir, 'emergency-code.txt');
      const chunks: string[] = [];
      const result = await runServerEmergencyCli({
        argv: ['--db', fileDbPath, '--email', adminEmail, '--output', okOut],
        env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
        writeStdout: chunk => chunks.push(chunk),
      });

      expect(existsSync(okOut)).toBe(true);
      const content = readFileSync(okOut, 'utf8');
      expect(content).toContain(result.code);
      expect(content).toContain(adminEmail);
      expect(chunks.join('')).toContain(okOut);
      expect(chunks.join('')).toContain(`Database: ${fileDbPath}`);
      if (process.platform !== 'win32') {
        expect(statSync(okOut).mode & 0o777).toBe(0o600);
      }

      // Refuses to overwrite an existing output file or symlink without touching DB.
      await expect(
        runServerEmergencyCli({
          argv: ['--db', fileDbPath, '--email', adminEmail, '--output', okOut],
          env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
        })
      ).rejects.toThrow(/Refusing to overwrite existing output path/);

      if (process.platform !== 'win32') {
        const linkPath = join(tempDir, 'symlink-out.txt');
        symlinkSync(okOut, linkPath);
        await expect(
          runServerEmergencyCli({
            argv: ['--db', fileDbPath, '--email', adminEmail, '--output', linkPath],
            env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
          })
        ).rejects.toThrow(/Refusing to overwrite existing output path/);
      }

      // Verify CLI never seeded a rogue default tenant or admin@localhost account.
      const reopened = await createServer({
        dbPath: fileDbPath,
        port: 0,
        seedData: false,
      });
      expect(reopened.db.select().from(tenants).all()).toHaveLength(1);
      expect(reopened.db.select().from(users).all()).toHaveLength(1);
      await reopened.close();
      closeDatabase();

      // Refuses Desktop-managed databases that carry a sealed audit-anchor state file.
      const desktopDir = mkdtempSync(join(tmpdir(), 'puntovivo-desktop-guard-'));
      try {
        const desktopDb = join(desktopDir, 'local.db');
        writeFileSync(desktopDb, 'placeholder', 'utf8');
        writeFileSync(join(desktopDir, '.audit-anchor-state.enc'), 'sealed', 'utf8');
        await expect(
          runServerEmergencyCli({
            argv: ['--db', desktopDb, '--email', adminEmail],
            env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1' },
          })
        ).rejects.toThrow(/managed by Puntovivo Desktop/);
      } finally {
        rmSync(desktopDir, { recursive: true, force: true });
      }
    } finally {
      await reopenMemoryServer();
    }
  });

  it('recovers with a code the CLI issued on an encrypted database', async () => {
    await server.close();
    closeDatabase();
    try {
      // The CLI keeps the audit chain head, so the server still starts.
      const encKey = 'a'.repeat(64);
      const encDbPath = join(tempDir, 'cli-encrypted.db');
      const encServer = await createServer({
        dbPath: encDbPath,
        encryptionKey: encKey,
        port: 0,
        seedData: false,
      });
      const encTenantId = nanoid();
      const encEmail = 'enc-owner@example.com';
      encServer.db
        .insert(tenants)
        .values({ id: encTenantId, name: 'Encrypted Store', slug: 'enc-store', isActive: true })
        .run();
      encServer.db
        .insert(users)
        .values({
          id: nanoid(),
          tenantId: encTenantId,
          email: encEmail,
          name: 'Enc Owner',
          passwordHash: await hashPasswordSecurely(OLD_PASSWORD),
          role: 'admin',
          isActive: true,
        })
        .run();
      await encServer.close();
      closeDatabase();

      const encOut = join(tempDir, 'enc-emergency-code.txt');
      const encIssued = await runServerEmergencyCli({
        argv: ['--db', encDbPath, '--email', encEmail, '--output', encOut],
        env: { [EMERGENCY_RECOVERY_ENV_FLAG]: '1', PUNTOVIVO_DB_KEY: encKey },
        writeStdout: () => undefined,
      });

      const booted = await createServer({
        dbPath: encDbPath,
        encryptionKey: encKey,
        port: 0,
        seedData: false,
      });
      const publicCaller = appRouter.createCaller({
        req: {
          server: booted.app,
          headers: {},
          ip: '127.0.0.1',
          user: null,
          jwtVerify: async () => {
            throw new Error('No token');
          },
        } as unknown as Context['req'],
        res: {} as unknown as Context['res'],
        db: booted.db,
        user: null,
        tenantId: null,
        siteId: null,
      });
      const recovered = await publicCaller.auth.recoverWithCode({
        email: encEmail,
        recoveryCode: encIssued.code,
        newPassword: NEW_PASSWORD,
      });
      expect(recovered).toEqual({ success: true, remainingCount: 0 });
      await booted.close();
      closeDatabase();
    } finally {
      await reopenMemoryServer();
    }
  });
});

for (const encrypted of [false, true]) {
  describe(`0122_emergency_recovery_codes migration (encrypted=${encrypted})`, () => {
    function migratedPostBatchDatabase() {
      const directory = mkdtempSync(join(tmpdir(), 'puntovivo-recovery-0122-'));
      const db = new Database(join(directory, 'n-1.db'));
      if (encrypted) {
        db.pragma("cipher = 'sqlcipher'");
        db.pragma('legacy = 4');
        db.pragma(`key = "x'${'cd'.repeat(32)}'"`);
      }
      db.pragma('foreign_keys = ON');
      // The 0121 shape of both tables 0122 touches.
      db.exec(`
        CREATE TABLE tenants (id TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE users (id TEXT PRIMARY KEY NOT NULL, tenant_id TEXT NOT NULL REFERENCES tenants(id));
        CREATE TABLE account_recovery_codes (
          id TEXT PRIMARY KEY NOT NULL,
          user_id TEXT NOT NULL REFERENCES users(id) ON DELETE cascade,
          tenant_id TEXT NOT NULL REFERENCES tenants(id),
          code_hash TEXT NOT NULL,
          created_at TEXT DEFAULT (datetime('now')) NOT NULL,
          confirmed_at TEXT
        );
        CREATE INDEX idx_account_recovery_codes_user ON account_recovery_codes (user_id);
        CREATE INDEX idx_account_recovery_codes_tenant ON account_recovery_codes (tenant_id);
        CREATE TABLE user_password_metadata (
          user_id TEXT PRIMARY KEY NOT NULL REFERENCES users(id),
          tenant_id TEXT NOT NULL REFERENCES tenants(id)
        );
      `);
      db.prepare('INSERT INTO tenants (id) VALUES (?)').run('t1');
      db.prepare('INSERT INTO users (id, tenant_id) VALUES (?, ?)').run('u1', 't1');
      db.prepare('INSERT INTO user_password_metadata (user_id, tenant_id) VALUES (?, ?)').run(
        'u1',
        't1'
      );
      db.prepare(
        'INSERT INTO account_recovery_codes (id, user_id, tenant_id, code_hash, created_at, confirmed_at) VALUES (?, ?, ?, ?, ?, ?)'
      ).run('c1', 'u1', 't1', '$argon2id$batch-hash', '2026-11-01T12:00:00.000Z', null);

      const migrationSql = readFileSync(
        join(import.meta.dirname, '../db/migrations/0122_emergency_recovery_codes.sql'),
        'utf8'
      );
      for (const statement of migrationSql.split('--> statement-breakpoint')) {
        const trimmed = statement.trim();
        if (trimmed) db.exec(trimmed);
      }
      return {
        db,
        cleanup: () => {
          db.close();
          rmSync(directory, { recursive: true, force: true });
        },
      };
    }

    it('rebuilds a populated 0121 table keeping every column, row and FK', () => {
      const { db, cleanup } = migratedPostBatchDatabase();
      try {
        expect(db.pragma('foreign_key_check')).toEqual([]);
        const columns = (db.pragma('table_info(account_recovery_codes)') as { name: string }[])
          .map(column => column.name)
          .sort();
        expect(columns).toEqual([
          'code_hash',
          'confirmed_at',
          'created_at',
          'expires_at',
          'id',
          'kind',
          'tenant_id',
          'user_id',
        ]);
        expect(db.prepare('SELECT * FROM account_recovery_codes').all()).toEqual([
          {
            id: 'c1',
            user_id: 'u1',
            tenant_id: 't1',
            code_hash: '$argon2id$batch-hash',
            kind: 'standard',
            created_at: '2026-11-01T12:00:00.000Z',
            confirmed_at: null,
            expires_at: null,
          },
        ]);
        const indexes = (db.pragma('index_list(account_recovery_codes)') as { name: string }[])
          .map(index => index.name)
          .filter(name => !name.startsWith('sqlite_autoindex'))
          .sort();
        expect(indexes).toEqual([
          'idx_account_recovery_codes_tenant',
          'idx_account_recovery_codes_user',
        ]);
        expect(
          (db.pragma('table_info(user_password_metadata)') as { name: string }[]).map(c => c.name)
        ).toContain('emergency_recovery_notice_at');
      } finally {
        cleanup();
      }
    });

    it('rejects an emergency row without expires_at and an unknown kind', () => {
      const { db, cleanup } = migratedPostBatchDatabase();
      try {
        const insert = db.prepare(
          'INSERT INTO account_recovery_codes (id, user_id, tenant_id, code_hash, kind, expires_at) VALUES (?, ?, ?, ?, ?, ?)'
        );
        expect(() => insert.run('e-no-expiry', 'u1', 't1', 'h', 'emergency', null)).toThrow(
          /CHECK constraint failed: chk_account_recovery_codes_emergency_expiry/
        );
        expect(() => insert.run('bad-kind', 'u1', 't1', 'h', 'master', null)).toThrow(
          /CHECK constraint failed: chk_account_recovery_codes_kind/
        );
        insert.run('e-ok', 'u1', 't1', 'h', 'emergency', '2026-12-04T12:15:00.000Z');
        insert.run('s-ok', 'u1', 't1', 'h', 'standard', null);
        expect(
          db.prepare('SELECT COUNT(*) AS n FROM account_recovery_codes').get() as { n: number }
        ).toEqual({ n: 3 });
      } finally {
        cleanup();
      }
    });
  });
}
