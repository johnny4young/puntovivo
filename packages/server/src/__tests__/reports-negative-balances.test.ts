/** `reports.receivables.negativeBalances`: read-only listing of customers below zero. */

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, count, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { customerLedgerEntries, customers, sales, tenants, users } from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { readCustomerBalance } from '../services/credit-limit.js';
import type { Context } from '../trpc/context.js';

let server: PuntovivoServer;
let tenantId: string;
let foreignTenantId: string;
let adminId: string;
let managerId: string;
let cashierId: string;
const ids: Record<string, string> = {};

type Role = 'admin' | 'manager' | 'cashier';

function caller(role: Role, tenant = tenantId) {
  const userId = role === 'admin' ? adminId : role === 'manager' ? managerId : cashierId;
  const user = { id: userId, email: `${userId}@example.com`, role, tenantId: tenant };
  const ctx: Context = {
    req: {
      server: server.app,
      headers: {},
      user: { userId, email: user.email, role, tenantId: tenant },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db: getDatabase(),
    user,
    tenantId: tenant,
    siteId: null,
  };
  return appRouter.createCaller(ctx);
}

async function seedCustomer(key: string, name: string, tenant = tenantId, taxId?: string) {
  const id = nanoid();
  await getDatabase()
    .insert(customers)
    .values({ id, tenantId: tenant, name, ...(taxId !== undefined ? { taxId } : {}) });
  ids[key] = id;
  return id;
}

async function seedSale(tenant = tenantId): Promise<string> {
  const id = nanoid();
  await getDatabase()
    .insert(sales)
    .values({ id, tenantId: tenant, saleNumber: `NB-${id}`, createdBy: adminId });
  return id;
}

type Entry = {
  kind: 'sale' | 'payment' | 'adjustment';
  amount: number;
  occurredAt: string;
  referenceSaleId?: string;
};

async function seedEntries(customerId: string, entries: Entry[], tenant = tenantId) {
  for (const entry of entries) {
    await getDatabase()
      .insert(customerLedgerEntries)
      .values({ id: nanoid(), tenantId: tenant, customerId, ...entry });
  }
}

describe('reports.receivables.negativeBalances', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const admin = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!admin) throw new Error('Expected seeded admin user');
    tenantId = admin.tenantId;
    adminId = admin.id;
    managerId = nanoid();
    cashierId = nanoid();
    await db.insert(users).values([
      {
        id: managerId,
        tenantId,
        email: `nb-manager-${managerId.slice(0, 6)}@localhost`,
        passwordHash: 'x',
        name: 'Manager',
        role: 'manager',
        isActive: true,
      },
      {
        id: cashierId,
        tenantId,
        email: `nb-cashier-${cashierId.slice(0, 6)}@localhost`,
        passwordHash: 'x',
        name: 'Cashier',
        role: 'cashier',
        isActive: true,
      },
    ]);
    foreignTenantId = nanoid();
    await db.insert(tenants).values({
      id: foreignTenantId,
      slug: `nb-foreign-${foreignTenantId.slice(0, 6)}`,
      name: 'Foreign Tenant',
    });

    const [saleA, saleB, saleC] = [await seedSale(), await seedSale(), await seedSale()];

    // Owes money and settled to zero: never listed.
    await seedEntries(await seedCustomer('owes', 'Debe'), [
      { kind: 'sale', amount: 100, occurredAt: '2026-01-01 10:00:00' },
    ]);
    await seedEntries(await seedCustomer('settled', 'Saldado'), [
      { kind: 'sale', amount: 50.1, occurredAt: '2026-01-01 10:00:00' },
      { kind: 'payment', amount: -50.1, occurredAt: '2026-01-02 10:00:00' },
    ]);
    // Plain overpayment.
    await seedEntries(await seedCustomer('advance', 'Anticipo', tenantId, '900123'), [
      { kind: 'payment', amount: -30, occurredAt: '2026-01-03 10:00:00' },
    ]);
    // A return reversed more than the customer still owed.
    await seedEntries(await seedCustomer('overReturn', 'Devolución'), [
      { kind: 'sale', amount: 100, occurredAt: '2026-01-01 10:00:00', referenceSaleId: saleA },
      { kind: 'payment', amount: -100, occurredAt: '2026-01-02 10:00:00' },
      {
        kind: 'adjustment',
        amount: -40,
        occurredAt: '2026-01-03 10:00:00',
        referenceSaleId: saleA,
      },
    ]);
    // A reversal drove it negative once, but the balance recovered and the
    // current negative stretch began with a payment. Inserted out of order
    // and with both timestamp shapes, so ordering must follow occurred_at.
    await seedEntries(await seedCustomer('oldReversal', 'Reversión antigua'), [
      { kind: 'payment', amount: -60, occurredAt: '2026-02-04T09:00:00.000Z' },
      { kind: 'sale', amount: 100, occurredAt: '2026-02-01 09:00:00', referenceSaleId: saleB },
      { kind: 'sale', amount: 80, occurredAt: '2026-02-03T09:00:00.000Z' },
      {
        kind: 'adjustment',
        amount: -150,
        occurredAt: '2026-02-02 09:00:00',
        referenceSaleId: saleB,
      },
    ]);
    // A payment crossed zero, then a reversal deepened the same stretch.
    await seedEntries(await seedCustomer('deepened', 'Profundo'), [
      { kind: 'payment', amount: -10, occurredAt: '2026-03-01 09:00:00' },
      {
        kind: 'adjustment',
        amount: -50,
        occurredAt: '2026-03-02 09:00:00',
        referenceSaleId: saleC,
      },
      { kind: 'sale', amount: 0.01, occurredAt: '2026-03-03 09:00:00' },
    ]);
    // A manual adjustment is not a sale reversal.
    await seedEntries(await seedCustomer('manual', 'Ajuste manual'), [
      { kind: 'adjustment', amount: -15, occurredAt: '2026-03-05 09:00:00' },
    ]);
    // Ties on balance sort by name with accents folded, not ASCII order; an
    // empty document reads as no document.
    await seedEntries(await seedCustomer('zapata', 'Zapata', tenantId, ''), [
      { kind: 'payment', amount: -15, occurredAt: '2026-03-06 09:00:00' },
    ]);
    await seedEntries(await seedCustomer('angela', 'Ángela'), [
      { kind: 'payment', amount: -15, occurredAt: '2026-03-06 09:00:00' },
    ]);
    // Sub-cent legacy rows: the ledger balance rounds to zero, so not listed.
    await seedEntries(await seedCustomer('subCent', 'Subcentavo'), [
      { kind: 'sale', amount: 33.333, occurredAt: '2026-03-07 09:00:00' },
      { kind: 'sale', amount: 33.333, occurredAt: '2026-03-07 09:01:00' },
      { kind: 'sale', amount: 33.333, occurredAt: '2026-03-07 09:02:00' },
      { kind: 'payment', amount: -100, occurredAt: '2026-03-07 09:03:00' },
    ]);
    // Same balance in another tenant: never visible here.
    await seedEntries(
      await seedCustomer('foreign', 'Ajeno', foreignTenantId),
      [{ kind: 'payment', amount: -999, occurredAt: '2026-01-01 10:00:00' }],
      foreignTenantId
    );
  });

  afterAll(async () => {
    await server?.close();
  });

  it('lists only negative balances, most negative first, then by name', async () => {
    const report = await caller('admin').reports.receivables.negativeBalances();

    expect(report.rows.map(row => [row.customerName, row.balance])).toEqual([
      ['Profundo', -59.99],
      ['Devolución', -40],
      ['Anticipo', -30],
      ['Reversión antigua', -30],
      ['Ajuste manual', -15],
      ['Ángela', -15],
      ['Zapata', -15],
    ]);
    expect(report.summary).toEqual({ customerCount: 7, totalBalance: -204.99 });
    for (const row of report.rows) {
      expect(row.balance).toBe(readCustomerBalance(getDatabase(), tenantId, row.customerId));
    }
  });

  it('reports the last entry and whether a sale reversal drove the current negative stretch', async () => {
    const report = await caller('manager').reports.receivables.negativeBalances();
    const byId = new Map(report.rows.map(row => [row.customerId, row]));

    expect(byId.get(ids.advance!)).toMatchObject({
      customerTaxId: '900123',
      lastEntryKind: 'payment',
      lastEntryAt: '2026-01-03T10:00:00Z',
      includesSaleReversal: false,
    });
    expect(byId.get(ids.overReturn!)).toMatchObject({
      lastEntryKind: 'sale_reversal',
      includesSaleReversal: true,
    });
    expect(byId.get(ids.oldReversal!)).toMatchObject({
      lastEntryKind: 'payment',
      lastEntryAt: '2026-02-04T09:00:00Z',
      includesSaleReversal: false,
    });
    expect(byId.get(ids.deepened!)).toMatchObject({
      lastEntryKind: 'sale',
      includesSaleReversal: true,
    });
    expect(byId.get(ids.manual!)).toMatchObject({
      lastEntryKind: 'adjustment',
      includesSaleReversal: false,
    });
    expect(byId.get(ids.zapata!)?.customerTaxId).toBeNull();
  });

  it('keeps tenants isolated', async () => {
    const own = await caller('admin').reports.receivables.negativeBalances();
    expect(own.rows.some(row => row.customerId === ids.foreign)).toBe(false);

    const foreign = await caller('admin', foreignTenantId).reports.receivables.negativeBalances();
    expect(foreign.rows.map(row => row.customerId)).toEqual([ids.foreign]);
    expect(foreign.summary).toEqual({ customerCount: 1, totalBalance: -999 });
  });

  it('caps rows by limit while the summary still covers every negative balance', async () => {
    const report = await caller('admin').reports.receivables.negativeBalances({ limit: 2 });
    expect(report.rows.map(row => row.customerName)).toEqual(['Profundo', 'Devolución']);
    expect(report.summary.customerCount).toBe(7);
  });

  it('returns every row past the 500 page cap when the export asks for all', async () => {
    const bulkTenantId = nanoid();
    const db = getDatabase();
    await db.insert(tenants).values({
      id: bulkTenantId,
      slug: `nb-bulk-${bulkTenantId.slice(0, 6)}`,
      name: 'Bulk Tenant',
    });
    const bulk = Array.from({ length: 505 }, (_, index) => ({
      id: nanoid(),
      tenantId: bulkTenantId,
      name: `Bulk ${String(index).padStart(3, '0')}`,
    }));
    await db.insert(customers).values(bulk);
    await db.insert(customerLedgerEntries).values(
      bulk.map(customer => ({
        id: nanoid(),
        tenantId: bulkTenantId,
        customerId: customer.id,
        kind: 'payment' as const,
        amount: -1,
        occurredAt: '2026-04-01 09:00:00',
      }))
    );
    const bulkCaller = caller('admin', bulkTenantId).reports.receivables;

    const page = await bulkCaller.negativeBalances({ limit: 500 });
    expect(page.rows).toHaveLength(500);
    const full = await bulkCaller.negativeBalances({ limit: 'all' });
    expect(full.rows).toHaveLength(505);
    expect(full.summary).toEqual({ customerCount: 505, totalBalance: -505 });
    await expect(bulkCaller.negativeBalances({ limit: 501 })).rejects.toMatchObject({
      code: 'BAD_REQUEST',
    });
  });

  it('rejects cashiers and never writes to the ledger', async () => {
    const db = getDatabase();
    const ledgerCount = () =>
      db
        .select({ value: count() })
        .from(customerLedgerEntries)
        .where(and(eq(customerLedgerEntries.tenantId, tenantId)))
        .get()?.value;
    const before = ledgerCount();

    await expect(caller('cashier').reports.receivables.negativeBalances()).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
    await caller('admin').reports.receivables.negativeBalances();
    expect(ledgerCount()).toBe(before);
  });
});
