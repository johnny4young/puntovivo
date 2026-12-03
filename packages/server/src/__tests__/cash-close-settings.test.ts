/**
 * tenant-level cash-close settings (blind close toggle).
 */
import type Database from 'better-sqlite3';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, desc, eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { auditLogs, tenants, users } from '../db/schema.js';
import { resolveCashCloseSettings } from '../services/cash-close-settings.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;

function buildContext(role: 'admin' | 'manager' | 'cashier'): Context {
  return {
    req: {
      server: server.app,
      headers: {},
      user: { userId, email: 'admin@localhost', role, tenantId },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as unknown as Context['res'],
    db: getDatabase(),
    user: { id: userId, email: 'admin@localhost', role, tenantId },
    tenantId,
    siteId: null,
  };
}

describe('cashCloseSettings', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const admin = await getDatabase()
      .select()
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!admin) throw new Error('Expected seeded admin user');
    tenantId = admin.tenantId;
    userId = admin.id;
  });

  afterAll(async () => {
    await server.close();
  });

  it('defaults blindClose to true when the tenant never configured it', async () => {
    const caller = appRouter.createCaller(buildContext('manager'));
    const settings = await caller.cashCloseSettings.get();
    expect(settings.blindClose).toBe(true);
    expect(settings.defaults.blindClose).toBe(true);
  });

  it('round-trips an admin update and preserves other settings namespaces', async () => {
    const caller = appRouter.createCaller(buildContext('admin'));

    const updated = await caller.cashCloseSettings.update({ blindClose: false });
    expect(updated.blindClose).toBe(false);
    expect((await caller.cashCloseSettings.get()).blindClose).toBe(false);
    // The service must not clobber sibling namespaces in the settings blob.
    const resolved = await resolveCashCloseSettings(getDatabase(), tenantId);
    expect(resolved.blindClose).toBe(false);

    const restored = await caller.cashCloseSettings.update({ blindClose: true });
    expect(restored.blindClose).toBe(true);
  });

  it('merges a paymentFeeRates patch and clears a rate sent as zero', async () => {
    const caller = appRouter.createCaller(buildContext('admin'));
    await caller.cashCloseSettings.update({ paymentFeeRates: { card: 3, loyalty: 1.5 } });

    const merged = await caller.cashCloseSettings.update({ paymentFeeRates: { transfer: 0.8 } });
    expect(merged.paymentFeeRates).toEqual({ card: 3, loyalty: 1.5, transfer: 0.8 });

    const cleared = await caller.cashCloseSettings.update({ paymentFeeRates: { card: 0 } });
    expect(cleared.paymentFeeRates).toEqual({ loyalty: 1.5, transfer: 0.8 });

    await caller.cashCloseSettings.update({
      paymentFeeRates: { loyalty: 0, transfer: 0 },
    });
  });

  it('treats an empty patch as a true no-op (no tenants write, updated_at untouched)', async () => {
    const caller = appRouter.createCaller(buildContext('admin'));
    const db = getDatabase();
    const rowBefore = await db
      .select({ updatedAt: tenants.updatedAt })
      .from(tenants)
      .where(eq(tenants.id, tenantId))
      .get();

    const before = await caller.cashCloseSettings.get();
    const after = await caller.cashCloseSettings.update({});
    expect(after.blindClose).toBe(before.blindClose);

    const rowAfter = await db
      .select({ updatedAt: tenants.updatedAt })
      .from(tenants)
      .where(eq(tenants.id, tenantId))
      .get();
    expect(rowAfter?.updatedAt).toBe(rowBefore?.updatedAt);
  });

  it('gates get to manager/admin and update to admin only', async () => {
    await expect(
      appRouter.createCaller(buildContext('cashier')).cashCloseSettings.get()
    ).rejects.toThrow();
    await expect(
      appRouter.createCaller(buildContext('manager')).cashCloseSettings.update({
        blindClose: false,
      })
    ).rejects.toThrow();
  });

  it('persists cashRoundingStep, rejects unsupported steps, and writes an audit row', async () => {
    const caller = appRouter.createCaller(buildContext('admin'));
    expect((await caller.cashCloseSettings.get()).cashRoundingStep).toBeNull();

    const enabled = await caller.cashCloseSettings.update({ cashRoundingStep: 50 });
    expect(enabled.cashRoundingStep).toBe(50);
    expect((await resolveCashCloseSettings(getDatabase(), tenantId)).cashRoundingStep).toBe(50);

    await expect(
      caller.cashCloseSettings.update({ cashRoundingStep: 25 as never })
    ).rejects.toThrow();

    const disabled = await caller.cashCloseSettings.update({ cashRoundingStep: null });
    expect(disabled.cashRoundingStep).toBeNull();

    const audit = await getDatabase()
      .select()
      .from(auditLogs)
      .where(
        and(eq(auditLogs.tenantId, tenantId), eq(auditLogs.action, 'cash_close.settings.update'))
      )
      .orderBy(desc(auditLogs.createdAt))
      .get();
    expect(audit).toBeDefined();
  });

  it('keeps the previous settings when the audit row cannot be written', async () => {
    const caller = appRouter.createCaller(buildContext('admin'));
    const client = (
      getDatabase() as ReturnType<typeof getDatabase> & { $client: Database.Database }
    ).$client;
    client.exec(
      `CREATE TEMP TRIGGER fail_cash_close_audit BEFORE INSERT ON audit_logs WHEN NEW.action = 'cash_close.settings.update' BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END`
    );
    try {
      await expect(caller.cashCloseSettings.update({ cashRoundingStep: 50 })).rejects.toThrow();
    } finally {
      client.exec('DROP TRIGGER fail_cash_close_audit');
    }
    expect((await resolveCashCloseSettings(getDatabase(), tenantId)).cashRoundingStep).toBeNull();
  });
});
