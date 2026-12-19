/**
 * Unit & integration tests for customer receivables FIFO aging, credit terms,
 * and the operations.today overdue summary.
 */

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { customerLedgerEntries, customers, tenants, users } from '../db/schema.js';
import {
  calendarDaysBetween,
  computeCustomerFifoAging,
} from '../services/customers/receivables-aging.js';
import { recordCreditSaleLedger } from '../application/sales/recordCreditSaleLedger.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';

describe('computeCustomerFifoAging (pure FIFO)', () => {
  it('applies payments to oldest charges first and respects businessDate boundary', () => {
    const result = computeCustomerFifoAging(
      [
        { amount: 500_000, dueDate: '2026-11-20' }, // 28 days overdue as of 2026-12-18
        { amount: 400_000, dueDate: '2026-12-10' }, // 8 days overdue
        { amount: 300_000, dueDate: '2026-12-18' }, // due today -> NOT overdue yet
        { amount: 200_000, dueDate: '2026-12-25' }, // future -> NOT overdue
        { amount: -600_000, dueDate: null }, // clears 500k + 100k of second charge
      ],
      '2026-12-18'
    );

    expect(result.totalBalance).toBe(800_000);
    expect(result.overdueAmount).toBe(300_000);
    expect(result.oldestOverdueDays).toBe(8);
  });

  it('keeps historical charges with null dueDate in totalBalance without marking them overdue', () => {
    const result = computeCustomerFifoAging(
      [
        { amount: 750_000, dueDate: null },
        { amount: -250_000, dueDate: null },
      ],
      '2026-12-18'
    );

    expect(result.totalBalance).toBe(500_000);
    expect(result.overdueAmount).toBe(0);
    expect(result.oldestOverdueDays).toBe(0);
  });

  it('settles a return against its own sale before the oldest overdue charge', () => {
    const result = computeCustomerFifoAging(
      [
        { amount: 100_000, dueDate: '2026-12-01', referenceSaleId: 'sale-a' },
        { amount: 100_000, dueDate: '2027-01-30', referenceSaleId: 'sale-b' },
        { amount: -60_000, dueDate: null, referenceSaleId: 'sale-b' },
        { amount: -50_000, dueDate: null },
      ],
      '2026-12-18'
    );

    // The return clears 60k of sale B; the payment then settles the oldest charge, A.
    expect(result.totalBalance).toBe(90_000);
    expect(result.overdueAmount).toBe(50_000);
  });

  it('returns zeroes once charges are fully settled', () => {
    const result = computeCustomerFifoAging(
      [
        { amount: 320_000, dueDate: '2026-11-01' },
        { amount: -320_000, dueDate: null },
      ],
      '2026-12-18'
    );

    expect(result).toEqual({
      totalBalance: 0,
      overdueAmount: 0,
      oldestOverdueDays: 0,
    });
    expect(calendarDaysBetween('2026-12-01', '2026-12-18')).toBe(17);
  });
});

describe('receivablesSummary in operations.today', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let adminId: string;
  const custTop = nanoid();
  const custSecond = nanoid();
  const custLegacy = nanoid();
  const custAnon = nanoid();

  function buildContext(role: 'admin' | 'manager' | 'viewer' = 'admin', tid = tenantId): Context {
    return {
      req: {
        server: server.app,
        headers: {},
        user: { userId: adminId, email: 'admin@localhost', role, tenantId: tid },
        jwtVerify: async () => {},
      } as unknown as Context['req'],
      res: {} as unknown as Context['res'],
      db: getDatabase(),
      user: { id: adminId, email: 'admin@localhost', role, tenantId: tid },
      tenantId: tid,
      siteId: null,
    };
  }

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!admin) throw new Error('Expected seeded admin');
    tenantId = admin.tenantId;
    adminId = admin.id;

    const nowIso = '2026-01-01T12:00:00.000Z';
    db.insert(customers)
      .values([
        {
          id: custTop,
          tenantId,
          name: 'Ferretería El Prado',
          phone: '3105551001',
          creditLimit: 2_000_000,
          defaultCreditTermDays: 15,
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: custSecond,
          tenantId,
          name: 'Taller San José',
          phone: '3105552002',
          creditLimit: 1_500_000,
          defaultCreditTermDays: 30,
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: custLegacy,
          tenantId,
          name: 'Cliente Histórico',
          phone: '3105553003',
          creditLimit: 500_000,
          defaultCreditTermDays: null,
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: custAnon,
          tenantId,
          name: 'Cliente anonimizado',
          phone: null,
          creditLimit: 0,
          defaultCreditTermDays: null,
          privacyStatus: 'anonymized',
          isActive: false,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
      ])
      .run();

    // Seed ledger entries (past dates guaranteed overdue relative to any 2026+ date)
    db.insert(customerLedgerEntries)
      .values([
        // Ferretería El Prado: 1,000,000 overdue - 100,000 paid = 900,000 overdue
        {
          id: nanoid(),
          tenantId,
          customerId: custTop,
          occurredAt: '2026-01-02T10:00:00.000Z',
          kind: 'sale',
          amount: 1_000_000,
          dueDate: '2026-01-17',
          createdBy: adminId,
        },
        {
          id: nanoid(),
          tenantId,
          customerId: custTop,
          occurredAt: '2026-01-10T10:00:00.000Z',
          kind: 'payment',
          amount: -100_000,
          dueDate: null,
          createdBy: adminId,
        },
        // Taller San José: 500,000 overdue
        {
          id: nanoid(),
          tenantId,
          customerId: custSecond,
          occurredAt: '2026-01-05T10:00:00.000Z',
          kind: 'sale',
          amount: 500_000,
          dueDate: '2026-02-04',
          createdBy: adminId,
        },
        // Cliente Histórico: 300,000 with null dueDate -> receivable, NOT overdue
        {
          id: nanoid(),
          tenantId,
          customerId: custLegacy,
          occurredAt: '2026-01-03T10:00:00.000Z',
          kind: 'sale',
          amount: 300_000,
          dueDate: null,
          createdBy: adminId,
        },
        // Anonymized customer: 200,000 overdue -> counted in totals, excluded from topOverdueCustomers
        {
          id: nanoid(),
          tenantId,
          customerId: custAnon,
          occurredAt: '2026-01-04T10:00:00.000Z',
          kind: 'sale',
          amount: 200_000,
          dueDate: '2026-01-20',
          createdBy: adminId,
        },
      ])
      .run();

    // Seed another tenant's overdue debt to prove strict tenant isolation
    const otherTenantId = nanoid();
    const otherCustId = nanoid();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Other Tenant',
        slug: `other-${otherTenantId}`,
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(customers)
      .values({
        id: otherCustId,
        tenantId: otherTenantId,
        name: 'Deudor Ajeno',
        phone: '3999999999',
        creditLimit: 5_000_000,
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(customerLedgerEntries)
      .values({
        id: nanoid(),
        tenantId: otherTenantId,
        customerId: otherCustId,
        occurredAt: '2026-01-01T10:00:00.000Z',
        kind: 'sale',
        amount: 4_000_000,
        dueDate: '2026-01-15',
        createdBy: null,
      })
      .run();
  });

  afterAll(async () => {
    await server.close();
  });

  it('stamps dueDate automatically from customer defaultCreditTermDays on new credit sales', () => {
    const db = getDatabase();
    const created = recordCreditSaleLedger({
      db,
      tenantId,
      customerId: custTop, // defaultCreditTermDays = 15
      creditAmount: 50_000,
      createdBy: adminId,
      note: 'VTA-TERM-1',
      businessDate: '2026-12-20',
    });
    expect(created.dueDate).toBe('2027-01-04');

    // Roll back our extra test charge so aggregate assertions stay exact
    db.delete(customerLedgerEntries).where(eq(customerLedgerEntries.id, created.id)).run();

    // Customer without defaultCreditTermDays keeps dueDate = null
    const legacyCreated = recordCreditSaleLedger({
      db,
      tenantId,
      customerId: custLegacy,
      creditAmount: 25_000,
      createdBy: adminId,
      businessDate: '2026-12-20',
    });
    expect(legacyCreated.dueDate).toBeNull();
    db.delete(customerLedgerEntries).where(eq(customerLedgerEntries.id, legacyCreated.id)).run();
  });

  it('returns overdue receivables in operations.today, excludes anonymized contacts, and hides from viewers', async () => {
    const adminCaller = appRouter.createCaller(buildContext('admin'));
    const viewerCaller = appRouter.createCaller(buildContext('viewer'));

    const summary = (await adminCaller.operations.today()).receivablesSummary;

    // Totals: 900k + 500k + 300k + 200k = 1,900,000 total; 900k + 500k + 200k = 1,600,000 overdue
    expect(summary.totalReceivable).toBe(1_900_000);
    expect(summary.activeCustomerCount).toBe(4);
    expect(summary.overdueAmount).toBe(1_600_000);
    expect(summary.overdueCustomerCount).toBe(3);
    // Only non-anonymized overdue customers surface in topOverdueCustomers
    expect(summary.topOverdueCustomers.map(c => c.customerId)).toEqual([custTop, custSecond]);
    expect(summary.topOverdueCustomers[0]).toMatchObject({
      customerName: 'Ferretería El Prado',
      overdueAmount: 900_000,
      phone: '3105551001',
    });
    expect(summary.topOverdueCustomers[0]!.oldestOverdueDays).toBeGreaterThan(0);

    // The Hoy and Companion cards read operations.today; the dashboard summary carries no debtor data.
    expect(await adminCaller.dashboard.summary()).not.toHaveProperty('receivablesSummary');
    // Viewers do not receive customer receivable names/phones/balances
    await expect(viewerCaller.operations.today()).rejects.toMatchObject({ code: 'FORBIDDEN' });
  });
});
