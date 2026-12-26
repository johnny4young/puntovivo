import type Database from 'better-sqlite3';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import {
  auditLogs,
  products,
  saleItems,
  salePayments,
  saleReturnItems,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
  sites,
  transferOrderItems,
  transferOrders,
  users,
} from '../db/schema.js';
import {
  computeProfitMarginReport,
  computeProfitMarginReportChunked,
  splitIntoMonthlySlices,
} from '../services/reports/profit-margin.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';
import { profitMarginInput } from '../trpc/schemas/reports.js';
import { seedCommittedSaleSession } from './utils/cashSessionFixture.js';

const nextTurn = () => new Promise<void>(resolve => setImmediate(resolve));

describe('profitMarginInput range bounds', () => {
  it.each([
    [{ fromDay: '2024-01-01', toDay: '2024-12-31' }, true],
    [{ fromDay: '2024-01-01', toDay: '2025-01-01' }, false],
    [{ fromDate: '2025-01-01T00:00:00.000Z', toDate: '2026-01-02T00:00:00.000Z' }, true],
    [{ fromDate: '2025-01-01T00:00:00.000Z', toDate: '2026-01-02T00:00:00.001Z' }, false],
  ])('validates %o as %s', (input, accepted) => {
    expect(profitMarginInput.safeParse(input).success).toBe(accepted);
  });
});

describe('splitIntoMonthlySlices', () => {
  it('covers the range with contiguous half-open months and keeps the final bound', () => {
    // 05:00Z is local midnight in Bogota, so slices do not start on a UTC month.
    expect(
      splitIntoMonthlySlices('2025-11-30T05:00:00.000Z', '2026-01-15T05:00:00.000Z', true)
    ).toEqual([
      { from: '2025-11-30T05:00:00.000Z', to: '2025-12-01T00:00:00.000Z', exclusive: true },
      { from: '2025-12-01T00:00:00.000Z', to: '2026-01-01T00:00:00.000Z', exclusive: true },
      { from: '2026-01-01T00:00:00.000Z', to: '2026-01-15T05:00:00.000Z', exclusive: true },
    ]);
  });

  it('keeps an inclusive upper bound that falls exactly on a month edge', () => {
    expect(splitIntoMonthlySlices('2025-01-01T00:00:00.000Z', '2025-02-01T00:00:00.000Z')).toEqual([
      { from: '2025-01-01T00:00:00.000Z', to: '2025-02-01T00:00:00.000Z', exclusive: false },
    ]);
  });

  // Past year 9999 ISO strings gain a '+' sign and stop sorting as text.
  it.each([
    ['year 10000', '9999-12-01T05:00:00.000Z', '+010000-01-01T05:00:00.000Z', 2],
    ['inverted', '9999-12-01T05:00:00.000Z', '2026-01-01T00:00:00.000Z', 1],
    ['empty', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 1],
  ])(
    'terminates on a range that is %s',
    (_name, from, to, count) => {
      const slices = splitIntoMonthlySlices(from, to, true);
      expect(slices).toHaveLength(count);
      expect(slices[0]!.from).toBe(from);
      expect(slices.at(-1)!.to).toBe(to);
    },
    5_000
  );
});

describe('computeProfitMarginReportChunked', () => {
  const range = {
    fromDate: '2025-02-01T00:00:00.000Z',
    toDate: '2025-05-01T00:00:00.000Z',
    limit: 50,
  };
  let server: PuntovivoServer;
  let db: DatabaseInstance;
  let admin: typeof users.$inferSelect;
  let cashSessionId: string;
  let productIds: string[];

  function seedSale(at: string, sequence = 0, returnedAt?: string) {
    const saleId = nanoid();
    const paymentId = nanoid();
    const method = sequence % 2 === 0 ? ('cash' as const) : ('card' as const);
    const discountAmount = sequence % 3;
    const total = 100.1 - discountAmount;
    const lines = [33.37, 66.73].map((lineTotal, index) => ({
      id: nanoid(),
      saleId,
      productId: productIds[(sequence + index) % productIds.length]!,
      quantity: 1,
      unitPrice: lineTotal,
      total: lineTotal,
      costAtSale: 11.11,
    }));
    const common = { tenantId: admin.tenantId, createdBy: admin.id };
    db.insert(sales)
      .values({
        ...common,
        id: saleId,
        saleNumber: saleId,
        cashSessionId,
        subtotal: 100.1,
        discountAmount,
        total,
        status: 'completed',
        paymentStatus: 'paid',
        paymentMethod: method,
        createdAt: at,
        checkoutCompletedAt: at,
      })
      .run();
    db.insert(saleItems).values(lines).run();
    db.insert(salePayments)
      .values({
        id: paymentId,
        tenantId: admin.tenantId,
        saleId,
        method,
        amount: total,
        feeAmount: method === 'card' ? 1.37 : 0,
        createdAt: at,
      })
      .run();
    const addReturn = (returnedAt: string) => {
      const saleReturnId = nanoid();
      const { id: saleItemId, productId } = lines[0]!;
      db.insert(saleReturns)
        .values({
          ...common,
          id: saleReturnId,
          saleId,
          reason: 'test',
          subtotal: 33.37,
          refundAmount: 33.37,
          createdAt: returnedAt,
        })
        .run();
      db.insert(saleReturnItems)
        .values({
          id: nanoid(),
          tenantId: admin.tenantId,
          saleReturnId,
          saleItemId,
          productId,
          productNameSnapshot: 'Returned',
          quantity: 1,
          unitEquivalence: 1,
          baseQuantity: 1,
          unitPrice: 33.37,
          total: 33.37,
          costAmount: 11.11,
        })
        .run();
      db.insert(saleReturnPaymentAllocations)
        .values({
          id: nanoid(),
          tenantId: admin.tenantId,
          saleReturnId,
          salePaymentId: paymentId,
          originalMethod: method,
          destination: method === 'cash' ? 'cash' : 'external',
          amount: 33.37,
          createdAt: returnedAt,
        })
        .run();
    };
    if (returnedAt) addReturn(returnedAt);
    return { saleId, addReturn };
  }

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    db = getDatabase();
    admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get()!;
    const { tenantId } = admin;
    const siteId = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!.id;
    cashSessionId = await seedCommittedSaleSession({ tenantId, cashierId: admin.id, siteId });
    productIds = [nanoid(), nanoid(), nanoid()];
    db.insert(products)
      .values(
        productIds.map((id, i) => ({
          id,
          tenantId,
          name: `P${i}`,
          sku: id,
          price: 50,
          cost: 11.11,
        }))
      )
      .run();

    const edges = [
      '2025-01-31T23:59:59.999Z', // Before the range.
      '2025-02-01T00:00:00.000Z',
      '2025-02-28T23:59:59.999Z',
      '2025-03-01T00:00:00.000Z',
      '2025-03-31T23:59:59.999Z',
      '2025-04-01T00:00:00.000Z',
      '2025-04-30T23:59:59.999Z',
      '2025-05-01T00:00:00.000Z', // Only inside when the upper bound is inclusive.
    ];
    db.transaction(() => {
      edges.forEach((at, index) => seedSale(at, index));
      // Returned in another month, on a month edge, and for a sale older than the range.
      seedSale('2025-02-10T12:00:00.000Z', 8, '2025-04-10T12:00:00.000Z');
      seedSale('2025-02-11T12:00:00.000Z', 9, '2025-03-01T00:00:00.000Z');
      seedSale('2024-06-01T12:00:00.000Z', 10, '2025-03-15T12:00:00.000Z');
      // More than one read batch within a single month.
      for (let i = 0; i < 501; i++) seedSale('2025-03-20T12:00:00.000Z', i);
    });
  });

  afterAll(() => server.close());

  it.each([
    ['inclusive', {}, 510],
    ['half-open', { toDateExclusive: true }, 509],
    ['filtered by payment method', { paymentMethod: 'card' as const }, 255],
  ])('matches the single-transaction report exactly: %s', async (_name, filter, salesCount) => {
    const input = { tenantId: admin.tenantId, ...range, ...filter };
    const chunked = await computeProfitMarginReportChunked(db, input);
    expect(chunked).toEqual(computeProfitMarginReport(db, input));
    expect(chunked.summary.salesCount).toBe(salesCount);
  });

  it('lets other work run between months and batches', async () => {
    let turns = 0;
    let done = false;
    const report = computeProfitMarginReportChunked(db, { tenantId: admin.tenantId, ...range });
    void report.finally(() => {
      done = true;
    });
    while (!done) {
      await nextTurn();
      turns += 1;
    }
    // Three month slices and four batches.
    expect(turns).toBeGreaterThanOrEqual(7);
  });

  it('reads each batch from its ids instead of the tenant history', async () => {
    const sqlite = (db as unknown as { $client: Database.Database }).$client;
    const prepare = sqlite.prepare.bind(sqlite);
    const statements = new Set<string>();
    sqlite.prepare = ((source: string) => {
      if (source.includes('json_each')) statements.add(source);
      return prepare(source);
    }) as typeof sqlite.prepare;
    try {
      await computeProfitMarginReportChunked(db, {
        tenantId: admin.tenantId,
        ...range,
        asOf: range.toDate,
      });
    } finally {
      sqlite.prepare = prepare;
    }

    expect(statements.size).toBe(5);
    for (const source of statements) {
      const parameters = Array.from(source.matchAll(/\?/g), () => '[]');
      const plan = prepare(`EXPLAIN QUERY PLAN ${source}`).all(...parameters) as Array<{
        detail: string;
      }>;
      expect(plan[0]!.detail).toContain('json_each');
      for (const { detail } of plan) {
        expect(detail).not.toMatch(
          /^SCAN (?:sale|sales)\b|\(tenant_id=\?(?: AND (?:status|created_at).*)?\)$/
        );
      }
    }
  });

  const adminCaller = () =>
    appRouter.createCaller({
      req: { server: {}, headers: {} },
      res: {},
      db,
      user: { userId: admin.id, email: admin.email, role: 'admin', tenantId: admin.tenantId },
      tenantId: admin.tenantId,
      siteId: null,
    } as unknown as Context);

  it.each([
    { fromDay: '9999-12-01', toDay: '9999-12-30' },
    { fromDate: '9999-12-31T23:00:00-05:00', toDate: '9999-12-31T23:30:00-05:00' },
  ])(
    'returns an empty report for the future range %o',
    async input => {
      const report = await adminCaller().reports.profit.margin(input);
      expect(report.summary).toMatchObject({ salesCount: 0, revenue: 0 });
    },
    5_000
  );

  /** Runs `write` inside the report, just before its first sale lookup. */
  async function reportWithWrite(input: { fromDate: string; toDate: string }, write: () => void) {
    const sqlite = (db as unknown as { $client: Database.Database }).$client;
    const prepare = sqlite.prepare.bind(sqlite);
    sqlite.prepare = ((source: string) => {
      if (source.includes('coalesce(')) {
        sqlite.prepare = prepare;
        write();
      }
      return prepare(source);
    }) as typeof sqlite.prepare;
    try {
      return await adminCaller().reports.profit.margin(input);
    } finally {
      sqlite.prepare = prepare;
      // Let the next report start after the write's timestamp.
      await new Promise(resolve => setTimeout(resolve, WRITE_LEAD_MS * 2));
    }
  }
  // Strictly after the instant the report fixed, which may share this millisecond.
  const WRITE_LEAD_MS = 5;
  const afterReportStart = () => new Date(Date.now() + WRITE_LEAD_MS).toISOString();

  it('keeps sales recorded while the report runs out of a range that ends later', async () => {
    const caller = adminCaller();
    const day = 86_400_000;
    const input = {
      fromDate: new Date(Date.now() - 300 * day).toISOString(),
      toDate: new Date(Date.now() + day).toISOString(),
    };
    const before = await caller.reports.profit.margin(input);

    const during = await reportWithWrite(input, () => seedSale(afterReportStart()));

    expect(during.summary).toEqual(before.summary);
    expect((await caller.reports.profit.margin(input)).summary.salesCount).toBe(
      before.summary.salesCount + 1
    );
  });

  it('coincide con el reporte en una transacción al incluir faltantes en traslados valorados y sin costo', async () => {
    const tenantId = admin.tenantId;
    const originSite = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!;
    const destSiteId = nanoid();
    db.insert(sites)
      .values({
        id: destSiteId,
        tenantId,
        companyId: originSite.companyId,
        name: 'Sede Destino Chunked',
        isActive: true,
        createdAt: '2025-01-01T00:00:00.000Z',
        updatedAt: '2025-01-01T00:00:00.000Z',
      })
      .run();

    const valuedTransferId = nanoid();
    const unvaluedTransferId = nanoid();
    db.insert(transferOrders)
      .values([
        {
          id: valuedTransferId,
          tenantId,
          fromSiteId: originSite.id,
          toSiteId: destSiteId,
          status: 'completed',
          createdBy: admin.id,
          receivedBy: admin.id,
          createdAt: '2025-02-15T10:00:00.000Z',
          receivedAt: '2025-02-16T10:00:00.000Z',
          updatedAt: '2025-02-16T10:00:00.000Z',
        },
        {
          id: unvaluedTransferId,
          tenantId,
          fromSiteId: originSite.id,
          toSiteId: destSiteId,
          status: 'completed',
          createdBy: admin.id,
          receivedBy: admin.id,
          createdAt: '2025-03-10T10:00:00.000Z',
          receivedAt: '2025-03-11T10:00:00.000Z',
          updatedAt: '2025-03-11T10:00:00.000Z',
        },
      ])
      .run();
    db.insert(transferOrderItems)
      .values([
        {
          id: nanoid(),
          transferOrderId: valuedTransferId,
          productId: productIds[0]!,
          quantity: 10,
          receivedQuantity: 7,
          shippedInventoryValueCents: 111_100,
          shippedCogsValueCents: 111_100,
          receivedInventoryValueCents: 77_770,
          receivedCogsValueCents: 77_770,
          createdAt: '2025-02-15T10:00:00.000Z',
        },
        {
          id: nanoid(),
          transferOrderId: unvaluedTransferId,
          productId: productIds[1]!,
          quantity: 4,
          receivedQuantity: 2,
          shippedInventoryValueCents: null,
          shippedCogsValueCents: null,
          receivedInventoryValueCents: null,
          receivedCogsValueCents: null,
          createdAt: '2025-03-10T10:00:00.000Z',
        },
      ])
      .run();

    const input = { tenantId, ...range };
    const syncReport = computeProfitMarginReport(db, input);
    const chunkedReport = await computeProfitMarginReportChunked(db, input);

    expect(chunkedReport.inventoryShrinkage.transferShortages.length).toBeGreaterThan(0);
    expect(chunkedReport.inventoryShrinkage.unvaluedMovementCount).toBeGreaterThan(0);
    expect(chunkedReport).toEqual(syncReport);
  });

  it('still counts a sale voided or returned while the report runs', async () => {
    const caller = adminCaller();
    const day = 86_400_000;
    const { saleId } = seedSale(new Date(Date.now() - 2 * day).toISOString());
    const { addReturn } = seedSale(new Date(Date.now() - 3 * day).toISOString(), 1);
    const input = {
      fromDate: new Date(Date.now() - 300 * day).toISOString(),
      toDate: new Date(Date.now() + day).toISOString(),
    };
    const before = await caller.reports.profit.margin(input);

    const during = await reportWithWrite(input, () => {
      const voidedAt = afterReportStart();
      db.update(sales).set({ status: 'voided' }).where(eq(sales.id, saleId)).run();
      db.insert(auditLogs)
        .values({
          id: nanoid(),
          tenantId: admin.tenantId,
          actorId: admin.id,
          action: 'sale.void',
          resourceType: 'sale',
          resourceId: saleId,
          createdAt: voidedAt,
        })
        .run();
      addReturn(voidedAt);
    });

    expect(during.summary).toEqual(before.summary);
    const after = await caller.reports.profit.margin(input);
    expect(after.summary.salesCount).toBe(before.summary.salesCount - 1);
    expect(after.summary.revenue).toBeLessThan(before.summary.revenue);
  });
});
