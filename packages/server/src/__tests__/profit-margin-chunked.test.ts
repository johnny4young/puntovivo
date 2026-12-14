import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  products,
  saleItems,
  salePayments,
  saleReturnItems,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
  sites,
  users,
} from '../db/schema.js';
import {
  computeProfitMarginReport,
  computeProfitMarginReportChunked,
  splitIntoMonthlySlices,
} from '../services/reports/profit-margin.js';
import {
  PROFIT_MARGIN_MAX_RANGE_DAYS,
  profitMarginInput,
} from '../trpc/schemas/reports.js';
import { seedCommittedSaleSession } from './utils/cashSessionFixture.js';

describe('profitMarginInput range bounds', () => {
  it('accepts ranges up to 366 calendar days and rejects 367+ days', () => {
    // 2024 is a leap year (366 days inclusive).
    expect(
      profitMarginInput.safeParse({ fromDay: '2024-01-01', toDay: '2024-12-31' }).success
    ).toBe(true);

    const tooWideDays = profitMarginInput.safeParse({
      fromDay: '2024-01-01',
      toDay: '2025-01-01',
    });
    expect(tooWideDays.success).toBe(false);
    if (!tooWideDays.success) {
      expect(tooWideDays.error.issues[0]?.message).toContain(String(PROFIT_MARGIN_MAX_RANGE_DAYS));
    }

    expect(
      profitMarginInput.safeParse({
        fromDate: '2025-01-01T00:00:00.000Z',
        toDate: '2026-01-02T00:00:00.000Z',
      }).success
    ).toBe(true);

    const tooWideIso = profitMarginInput.safeParse({
      fromDate: '2025-01-01T00:00:00.000Z',
      toDate: '2026-01-03T00:00:00.000Z',
    });
    expect(tooWideIso.success).toBe(false);
  });

  it('splits a full-year range into 12 contiguous monthly slices', () => {
    const slices = splitIntoMonthlySlices(
      '2025-01-01T00:00:00.000Z',
      '2025-12-31T23:59:59.999Z',
      false
    );
    expect(slices).toHaveLength(12);
    expect(slices[0]).toEqual({
      from: '2025-01-01T00:00:00.000Z',
      to: '2025-02-01T00:00:00.000Z',
      exclusive: true,
    });
    expect(slices[11]).toEqual({
      from: '2025-12-01T00:00:00.000Z',
      to: '2025-12-31T23:59:59.999Z',
      exclusive: false,
    });
  });
});

describe('computeProfitMarginReportChunked equivalence & yielding', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let userId: string;
  let siteId: string;
  let cashSessionId: string;
  let productIds: string[] = [];

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get()!;
    tenantId = admin.tenantId;
    userId = admin.id;
    siteId = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!.id;
    cashSessionId = await seedCommittedSaleSession({ tenantId, cashierId: userId, siteId });

    productIds = [nanoid(), nanoid(), nanoid()];
    for (let i = 0; i < productIds.length; i++) {
      db.insert(products)
        .values({
          id: productIds[i]!,
          tenantId,
          name: `Chunk Product ${i}`,
          sku: `CHUNK-${i}`,
          price: 100 + i * 25,
          cost: 55 + i * 10,
        })
        .run();
    }

    // Seed 12 months of sales (360 sales / 720 lines) plus cross-month partial and full returns.
    db.transaction(tx => {
      for (let month = 0; month < 12; month++) {
        for (let idx = 0; idx < 30; idx++) {
          const saleId = nanoid();
          const day = String((idx % 28) + 1).padStart(2, '0');
          const monthStr = String(month + 1).padStart(2, '0');
          const at = `2025-${monthStr}-${day}T14:00:00.000Z`;
          const p0 = productIds[idx % productIds.length]!;
          const p1 = productIds[(idx + 1) % productIds.length]!;
          const discount = idx % 5 === 0 ? 10 : 0;
          const line0Total = 200;
          const line1Total = 150;
          const saleTotal = line0Total + line1Total - discount;
          const method = idx % 2 === 0 ? 'cash' : 'card';
          const fee = method === 'card' ? 7 : 0;

          tx.insert(sales)
            .values({
              id: saleId,
              tenantId,
              saleNumber: `CH-${monthStr}-${idx}`,
              cashSessionId,
              subtotal: line0Total + line1Total,
              discountAmount: discount,
              total: saleTotal,
              status: 'completed',
              paymentStatus: 'paid',
              paymentMethod: method,
              createdBy: userId,
              createdAt: at,
              checkoutCompletedAt: at,
            })
            .run();

          const item0Id = nanoid();
          const item1Id = nanoid();
          tx.insert(saleItems)
            .values([
              {
                id: item0Id,
                saleId,
                productId: p0,
                quantity: 2,
                unitPrice: 100,
                total: line0Total,
                costAtSale: 55,
                inventoryCostCents: 11000,
                cogsCostCents: 11000,
              },
              {
                id: item1Id,
                saleId,
                productId: p1,
                quantity: 1,
                unitPrice: 150,
                total: line1Total,
                costAtSale: 65,
                inventoryCostCents: 6500,
                cogsCostCents: 6500,
              },
            ])
            .run();

          const paymentId = nanoid();
          tx.insert(salePayments)
            .values({
              id: paymentId,
              tenantId,
              saleId,
              method,
              amount: saleTotal,
              feeAmount: fee,
              createdAt: at,
            })
            .run();

          // Cross-month return on the first sale of each month (returned in the following month).
          if (idx === 0 && month < 11) {
            const retMonthStr = String(month + 2).padStart(2, '0');
            const returnAt = `2025-${retMonthStr}-05T10:00:00.000Z`;
            const returnId = nanoid();
            const isFullReturn = month % 2 === 0;
            const refund = isFullReturn ? saleTotal : 100;
            tx.insert(saleReturns)
              .values({
                id: returnId,
                tenantId,
                saleId,
                reason: 'test',
                subtotal: isFullReturn ? line0Total + line1Total : 100,
                discountAmount: isFullReturn ? discount : 0,
                refundAmount: refund,
                createdBy: userId,
                createdAt: returnAt,
              })
              .run();
            tx.insert(saleReturnItems)
              .values(
                isFullReturn
                  ? [
                      {
                        id: nanoid(),
                        tenantId,
                        saleReturnId: returnId,
                        saleItemId: item0Id,
                        productId: p0,
                        productNameSnapshot: 'Chunk Product',
                        quantity: 2,
                        unitEquivalence: 1,
                        baseQuantity: 2,
                        unitPrice: 100,
                        total: line0Total,
                        costAmount: 110,
                      },
                      {
                        id: nanoid(),
                        tenantId,
                        saleReturnId: returnId,
                        saleItemId: item1Id,
                        productId: p1,
                        productNameSnapshot: 'Chunk Product',
                        quantity: 1,
                        unitEquivalence: 1,
                        baseQuantity: 1,
                        unitPrice: 150,
                        total: line1Total,
                        costAmount: 65,
                      },
                    ]
                  : [
                      {
                        id: nanoid(),
                        tenantId,
                        saleReturnId: returnId,
                        saleItemId: item0Id,
                        productId: p0,
                        productNameSnapshot: 'Chunk Product',
                        quantity: 1,
                        unitEquivalence: 1,
                        baseQuantity: 1,
                        unitPrice: 100,
                        total: 100,
                        costAmount: 55,
                      },
                    ]
              )
              .run();
            tx.insert(saleReturnPaymentAllocations)
              .values({
                id: nanoid(),
                tenantId,
                saleReturnId: returnId,
                salePaymentId: paymentId,
                originalMethod: method,
                destination: method === 'cash' ? 'cash' : 'external',
                amount: refund,
                createdAt: returnAt,
              })
              .run();
          }
        }
      }
    });
  });

  afterAll(async () => {
    await server.close();
  });

  it('matches single-pass computeProfitMarginReport exactly across a 12-month range and yields between chunks', async () => {
    const db = getDatabase();
    const baseInput = {
      tenantId,
      fromDate: '2025-01-01T00:00:00.000Z',
      toDate: '2025-12-31T23:59:59.999Z',
      limit: 50,
    };

    const singlePass = computeProfitMarginReport(db, baseInput);

    let chunkCount = 0;
    let interleavedTimerRan = false;
    const timer = setTimeout(() => {
      interleavedTimerRan = true;
    }, 0);

    const heapBefore = process.memoryUsage().heapUsed;
    const chunked = await computeProfitMarginReportChunked(db, baseInput, {
      batchSize: 15,
      onChunk: () => {
        chunkCount += 1;
      },
    });
    const heapDeltaMb = (process.memoryUsage().heapUsed - heapBefore) / (1024 * 1024);
    clearTimeout(timer);

    expect(chunked).toEqual(singlePass);
    expect(chunkCount).toBeGreaterThanOrEqual(12);
    expect(interleavedTimerRan).toBe(true);
    expect(heapDeltaMb).toBeLessThan(64);

    // Verify exact parity with paymentMethod cross-filter as well.
    const singleCard = computeProfitMarginReport(db, { ...baseInput, paymentMethod: 'card' });
    const chunkedCard = await computeProfitMarginReportChunked(
      db,
      { ...baseInput, paymentMethod: 'card' },
      { batchSize: 15 }
    );
    expect(chunkedCard).toEqual(singleCard);
  });
});
