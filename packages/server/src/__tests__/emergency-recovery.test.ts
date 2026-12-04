import {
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
import { __resetForTests as resetLoginRateLimit } from '../security/loginRateLimit.js';
import {
  EMERGENCY_RECOVERY_ENV_FLAG,
  issueEmergencyRecoveryCode,
} from '../services/installation/emergency-recovery.js';
import {
  parseServerEmergencyCliRequest,
  runServerEmergencyCli,
} from '../scripts/emergency-recovery.js';

const OLD_PASSWORD = 'OldAdminPassword42!';
const NEW_PASSWORD = 'NewAdminPassword42!';

let server: PuntovivoServer;
let tenantId: string;
let tempDir: string;

type TestUser = { id: string; email: string; role: NonNullable<Context['user']>['role'] };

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
    expect(status.emergencyRecoveryNoticeAt).toBeNull();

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
    expect(statusAfter.emergencyRecoveryNoticeAt).not.toBeNull();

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
    await adminCaller.auth.acknowledgeEmergencyRecovery();
    const statusCleared = await adminCaller.auth.recoveryCodeStatus();
    expect(statusCleared.emergencyRecoveryNoticeAt).toBeNull();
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

      // Encrypted standalone DB preserves audit chain head MAC and allows server restart + recoverWithCode.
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
  });
});
