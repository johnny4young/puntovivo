/**
 * Lot consumption on the sale path + restoration on reversal
 * (Auditoría 2026-07 — lots & costing, Tier C.2).
 *
 * Drives the real use-cases (completeSale / returnSale / voidSale) so the
 * FEFO consumption, sale_item_lots provenance, and reversal-restore all run
 * inside the actual sale transactions.
 */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import {
  inventoryBalances,
  inventoryLots,
  inventoryMovements,
  products,
  saleReturnItemLots,
  saleItemLots,
  saleItems,
  sites,
  syncOutbox,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { completeSale } from '../application/sales/completeSale.js';
import { returnSale } from '../application/sales/returnSale.js';
import { voidSale } from '../application/sales/voidSale.js';
import { computeProfitMarginReportChunked } from '../services/reports/profit-margin.js';
import { receiveInventoryLot } from '../services/inventory-lots/index.js';
import {
  applyInventoryBalanceDelta,
  getProductStockTotal,
} from '../services/inventory-balances.js';
import { isLotExpiredAt } from '../services/inventory-lots/consume-for-sale.js';
import type { CompleteSaleContext } from '../application/sales/types.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { ServerErrorWithCode } from '../lib/errorCodes.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteId: string;
let baseUnitId: string;

function buildContext(overrides: Partial<CompleteSaleContext> = {}): CompleteSaleContext {
  return {
    db: getDatabase(),
    tenantId,
    siteId,
    user: { id: userId, role: 'admin' },
    envelope: null,
    deviceId: null,
    log: undefined,
    ...overrides,
  };
}

async function seedLotProduct(args: {
  name: string;
  sku: string;
  stock: number;
  fractionStep?: number;
  fractionMinimum?: number;
}) {
  const db = getDatabase();
  const productId = nanoid();
  const now = new Date().toISOString();
  await db.insert(products).values({
    id: productId,
    tenantId,
    name: args.name,
    sku: args.sku,
    price: 100,
    price2: 100,
    price3: 100,
    cost: 40,
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate: 0,
    initialCost: 40,
    minStock: 0,
    sellByFraction: args.fractionStep !== undefined,
    fractionStep: args.fractionStep ?? null,
    fractionMinimum: args.fractionMinimum ?? null,
    tracksLots: true,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(unitXProduct).values({
    id: nanoid(),
    productId,
    unitId: baseUnitId,
    equivalence: 1,
    price: 100,
    isBase: true,
    createdAt: now,
    updatedAt: now,
  });
  // Stock lives in inventory_balances now (products.stock removed). Seed the
  // opening on_hand at the active site so the sale's stock check passes.
  await db.insert(inventoryBalances).values({
    id: nanoid(),
    tenantId,
    siteId,
    productId,
    onHand: args.stock,
    reserved: 0,
    createdAt: now,
    updatedAt: now,
  });
  return productId;
}

const isoInDays = (days: number) =>
  new Date(Date.now() + days * 24 * 60 * 60 * 1000).toISOString().slice(0, 10);

it('treats impossible calendar dates and invalid clocks as non-sellable', () => {
  const now = '2026-02-15T12:00:00.000Z';
  // Date.parse rolls these forward instead of rejecting them, so without the
  // strict parser each one would read as a valid future expiry.
  expect(isLotExpiredAt('2026-02-30', now)).toBe(true);
  expect(isLotExpiredAt('2026-02-30T00:00:00.000Z', now)).toBe(true);
  expect(isLotExpiredAt('2026-06-31T23:59:59.000Z', now)).toBe(true);
  expect(isLotExpiredAt('2026-02-29T00:00:00.000Z', now)).toBe(true);
  expect(isLotExpiredAt('garbage-timestamp', now)).toBe(true);
  expect(isLotExpiredAt('2026-02-28', 'invalid-reference-clock')).toBe(true);
  expect(isLotExpiredAt('2026-02-28T00:00:00.000Z', 'invalid-reference-clock')).toBe(true);
});

it('keeps real future expiries sellable in both date and timestamp form', () => {
  const now = '2026-02-15T12:00:00.000Z';
  expect(isLotExpiredAt(null, now)).toBe(false);
  expect(isLotExpiredAt('2026-02-15', now)).toBe(false);
  expect(isLotExpiredAt('2026-02-15T12:00:00.001Z', now)).toBe(false);
  expect(isLotExpiredAt('2026-02-15T12:00:00.000Z', now)).toBe(true);
  expect(isLotExpiredAt('2026-02-14', now)).toBe(true);
  // A real leap day, and an offset timestamp, must both survive the parser.
  expect(isLotExpiredAt('2028-02-29T00:00:00.000Z', now)).toBe(false);
  expect(isLotExpiredAt('2026-02-15T06:00:00-05:00', now)).toBe(true);
  expect(isLotExpiredAt('2026-02-15T08:00:00-05:00', now)).toBe(false);
});

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const seededUser = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
  if (!seededUser) throw new Error('Expected seeded admin user');
  tenantId = seededUser.tenantId;
  userId = seededUser.id;
  const seededSite = await db
    .select()
    .from(sites)
    .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
    .get();
  if (!seededSite) throw new Error('Expected seeded site');
  siteId = seededSite.id;
  const seededUnits = await db.select().from(units).where(eq(units.tenantId, tenantId)).all();
  baseUnitId = seededUnits.find(u => u.abbreviation === 'UND')!.id;

  const reg = await registerDeviceService(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'inventory-lots-sale-consumption.test',
  });
  const fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId,
    email: 'admin@localhost',
    siteId,
    deviceId: reg.deviceId,
    defaultRole: 'admin',
  });
  const caller = appRouter.createCaller(fresh());
  await caller.cashSessions.open({
    registerName: 'lots-consumption register',
    openingFloat: 500,
    denominations: [{ value: 100, count: 5 }],
  });
});

afterAll(async () => {
  await server.close();
});

async function lotOnHand(lotId: string): Promise<number> {
  const row = await getDatabase()
    .select({ onHand: inventoryLots.onHand })
    .from(inventoryLots)
    .where(eq(inventoryLots.id, lotId))
    .get();
  return row?.onHand ?? -1;
}

describe('lot consumption on the sale path', () => {
  it('rejects an unsafe legacy lot cost without debiting sale stock', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Unsafe legacy COGS',
      sku: `LOT-UNSAFE-${nanoid(5)}`,
      stock: 1,
    });
    const lotId = nanoid();
    const now = new Date().toISOString();
    await db.insert(inventoryLots).values({
      id: lotId,
      tenantId,
      siteId,
      productId,
      lotNumber: `UNSAFE-${nanoid(5)}`,
      expiresAt: isoInDays(7),
      onHand: 1,
      unitCost: 100_000_000_000_000,
      status: 'active',
      receivedAt: now,
      createdAt: now,
      updatedAt: now,
    });

    try {
      await completeSale(buildContext(), {
        mode: 'fresh',
        customerId: null,
        items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 100, discount: 0 }],
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        status: 'completed',
        amountReceived: 100,
        discountAmount: 0,
      });
      throw new Error('Expected unsafe legacy lot cost rejection');
    } catch (error) {
      expect(error).toBeInstanceOf(TRPCError);
      expect((error as TRPCError).cause).toBeInstanceOf(ServerErrorWithCode);
      expect(((error as TRPCError).cause as ServerErrorWithCode).errorCode).toBe(
        'LOT_COST_INVALID'
      );
    }

    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, productId)
          )
        )
        .get()
    ).toEqual({ onHand: 1 });
    expect(
      await db
        .select({ onHand: inventoryLots.onHand, unitCost: inventoryLots.unitCost })
        .from(inventoryLots)
        .where(eq(inventoryLots.id, lotId))
        .get()
    ).toEqual({ onHand: 1, unitCost: 100_000_000_000_000 });
  });

  it('draws FEFO across lots, records sale_item_lots provenance, and depletes the drained lot', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({ name: 'Leche FEFO', sku: 'LOT-FEFO', stock: 10 });

    // Two lots: soonest expiry cheaper, later expiry pricier.
    const soon = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-SOON',
      expiresAt: isoInDays(5),
      quantity: 6,
      unitCost: 40,
      now: new Date().toISOString(),
    });
    const later = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-LATER',
      expiresAt: isoInDays(60),
      quantity: 4,
      unitCost: 45,
      now: new Date().toISOString(),
    });

    // Sell 8 units → 6 from L-SOON (depletes it), 2 from L-LATER.
    const result = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 8, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 800,
      discountAmount: 0,
    });
    const saleId = (result.sale as { id: string }).id;

    expect(await lotOnHand(soon.lotId)).toBe(0);
    expect(await lotOnHand(later.lotId)).toBe(2);

    // Soonest lot is now depleted.
    const soonRow = await db
      .select({ status: inventoryLots.status })
      .from(inventoryLots)
      .where(eq(inventoryLots.id, soon.lotId))
      .get();
    expect(soonRow!.status).toBe('depleted');

    // Provenance: two rows, base-unit quantities and per-lot COGS.
    const saleLine = await db
      .select({ id: saleItems.id })
      .from(saleItems)
      .where(eq(saleItems.saleId, saleId))
      .get();
    const provenance = await db
      .select()
      .from(saleItemLots)
      .where(eq(saleItemLots.saleItemId, saleLine!.id))
      .all();
    expect(provenance).toHaveLength(2);
    const byLot = Object.fromEntries(provenance.map(p => [p.lotId, p]));
    expect(byLot[soon.lotId]!.quantity).toBe(6);
    expect(byLot[soon.lotId]!.unitCost).toBe(40);
    expect(byLot[later.lotId]!.quantity).toBe(2);
    expect(byLot[later.lotId]!.unitCost).toBe(45);
  });

  it('keeps fractional lot stock exactly aligned with the balance rollup after a sale', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Fractional lot parity',
      sku: `LOT-FRACTION-${nanoid(5)}`,
      stock: 0.3,
      fractionStep: 0.1,
      fractionMinimum: 0.1,
    });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: `L-FRACTION-${nanoid(5)}`,
      expiresAt: isoInDays(30),
      quantity: 0.3,
      unitCost: 40,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [
        { productId, unitId: baseUnitId, quantity: 0.1, unitPrice: 100, discount: 0 },
        { productId, unitId: baseUnitId, quantity: 0.1, unitPrice: 100, discount: 0 },
        { productId, unitId: baseUnitId, quantity: 0.1, unitPrice: 100, discount: 0 },
      ],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 30,
      discountAmount: 0,
    });

    const balance = await db
      .select({ onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, productId)
        )
      )
      .get();

    expect(balance?.onHand).toBe(0);
    expect(await lotOnHand(lot.lotId)).toBe(balance?.onHand);
    expect(getProductStockTotal(db, tenantId, productId)).toBe(balance?.onHand);

    const movements = await db
      .select({
        previousStock: inventoryMovements.previousStock,
        newStock: inventoryMovements.newStock,
      })
      .from(inventoryMovements)
      .where(eq(inventoryMovements.reference, sale.sale.id))
      .all();
    expect(movements).toHaveLength(3);
    expect(movements).toEqual(
      expect.arrayContaining([
        { previousStock: 0.3, newStock: 0.2 },
        { previousStock: 0.2, newStock: 0.1 },
        { previousStock: 0.1, newStock: 0 },
      ])
    );
  });

  it('skips expired lots and rolls the sale back when valid lots cannot cover it', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Medicine expiry guard',
      sku: 'LOT-EXPIRED-GUARD',
      stock: 5,
    });
    const expired = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-EXPIRED',
      expiresAt: isoInDays(-1),
      quantity: 3,
      unitCost: 30,
      now: new Date().toISOString(),
    });
    const valid = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-VALID',
      expiresAt: isoInDays(30),
      quantity: 2,
      unitCost: 40,
      now: new Date().toISOString(),
    });

    await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 2, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 200,
      discountAmount: 0,
    });

    expect(await lotOnHand(expired.lotId)).toBe(3);
    expect(await lotOnHand(valid.lotId)).toBe(0);

    await expect(
      completeSale(buildContext(), {
        mode: 'fresh',
        customerId: null,
        items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 100, discount: 0 }],
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        status: 'completed',
        amountReceived: 100,
        discountAmount: 0,
      })
    ).rejects.toMatchObject({
      cause: {
        errorCode: 'LOT_STOCK_INCONSISTENT',
        details: { productId, requested: 1, available: 0, shortfall: 1 },
      },
    });

    const balance = await db
      .select({ onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, productId)
        )
      )
      .get();
    expect(balance?.onHand).toBe(3);
    expect(await lotOnHand(expired.lotId)).toBe(3);
  });

  it('fails closed when a persisted lot has a malformed expiry', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Medicine malformed expiry',
      sku: 'LOT-MALFORMED-EXPIRY',
      stock: 1,
    });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-MALFORMED-EXPIRY',
      expiresAt: isoInDays(30),
      quantity: 1,
      unitCost: 30,
      now: new Date().toISOString(),
    });
    await db
      .update(inventoryLots)
      .set({ expiresAt: 'invalid-historical-value' })
      .where(and(eq(inventoryLots.id, lot.lotId), eq(inventoryLots.tenantId, tenantId)));

    await expect(
      completeSale(buildContext(), {
        mode: 'fresh',
        customerId: null,
        items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 100, discount: 0 }],
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        status: 'completed',
        amountReceived: 100,
        discountAmount: 0,
      })
    ).rejects.toMatchObject({
      cause: {
        errorCode: 'LOT_STOCK_INCONSISTENT',
        details: { productId, requested: 1, available: 0, shortfall: 1 },
      },
    });

    expect(await lotOnHand(lot.lotId)).toBe(1);
  });

  it('restores the exact lots on refund and preserves sale provenance', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({ name: 'Yogurt refund', sku: 'LOT-REF', stock: 5 });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-REF',
      expiresAt: isoInDays(10),
      quantity: 5,
      unitCost: 30,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 3, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 300,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;
    expect(await lotOnHand(lot.lotId)).toBe(2);

    await returnSale(buildContext(), { id: saleId, reason: 'customer changed mind' });

    // Lot fully restored; original consumption provenance stays immutable.
    expect(await lotOnHand(lot.lotId)).toBe(5);
    const restoredStatus = await db
      .select({ status: inventoryLots.status })
      .from(inventoryLots)
      .where(eq(inventoryLots.id, lot.lotId))
      .get();
    expect(restoredStatus!.status).toBe('active');
    const preservedProvenance = await db
      .select()
      .from(saleItemLots)
      .where(eq(saleItemLots.lotId, lot.lotId))
      .all();
    // A return restores the physical lot but never erases what the original
    // sale consumed. The normalized return bridge records the reversal while
    // this immutable row remains the warranty/COGS provenance.
    expect(preservedProvenance).toHaveLength(1);
    expect(preservedProvenance[0]).toMatchObject({ lotId: lot.lotId, quantity: 3 });
  });

  it('restores a partial return at its frozen sale cost after a later blended receipt', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Frozen partial return cost',
      sku: `LOT-PARTIAL-COST-${nanoid(5)}`,
      stock: 5,
    });
    const lotNumber = `L-PARTIAL-COST-${nanoid(5)}`;
    const expiresAt = isoInDays(30);
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber,
      expiresAt,
      quantity: 5,
      unitCost: 10,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 3, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 300,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;
    const saleLine = await db
      .select({ id: saleItems.id })
      .from(saleItems)
      .where(eq(saleItems.saleId, saleId))
      .get();
    if (!saleLine) throw new Error('Expected lot-tracked sale line');
    const consumedLot = await db
      .select()
      .from(saleItemLots)
      .where(eq(saleItemLots.saleItemId, saleLine.id))
      .get();
    if (!consumedLot) throw new Error('Expected frozen lot consumption');
    expect(consumedLot.unitCost).toBe(10);

    const receiptNow = new Date().toISOString();
    receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber,
      expiresAt,
      quantity: 2,
      unitCost: 30,
      now: receiptNow,
    });
    applyInventoryBalanceDelta(db, {
      tenantId,
      siteId,
      productId,
      delta: 2,
      now: receiptNow,
    });
    expect(
      await db
        .select({ onHand: inventoryLots.onHand, unitCost: inventoryLots.unitCost })
        .from(inventoryLots)
        .where(eq(inventoryLots.id, lot.lotId))
        .get()
    ).toEqual({ onHand: 4, unitCost: 20 });

    await returnSale(buildContext(), {
      id: saleId,
      reason: 'one unit returned',
      items: [
        {
          saleItemId: saleLine.id,
          quantity: 1,
          lotAllocations: [{ saleItemLotId: consumedLot.id, quantity: 1 }],
        },
      ],
    });

    expect(
      await db
        .select({ onHand: inventoryLots.onHand, unitCost: inventoryLots.unitCost })
        .from(inventoryLots)
        .where(eq(inventoryLots.id, lot.lotId))
        .get()
    ).toEqual({ onHand: 5, unitCost: 18 });
    expect(
      await db
        .select({ quantity: saleReturnItemLots.quantity, unitCost: saleReturnItemLots.unitCost })
        .from(saleReturnItemLots)
        .where(eq(saleReturnItemLots.saleItemLotId, consumedLot.id))
        .get()
    ).toEqual({ quantity: 1, unitCost: 10 });
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, productId)
          )
        )
        .get()
    ).toEqual({ onHand: 5 });
  });

  it('restores a full void at its frozen sale cost after a later blended receipt', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Frozen void cost',
      sku: `LOT-VOID-COST-${nanoid(5)}`,
      stock: 4,
    });
    const lotNumber = `L-VOID-COST-${nanoid(5)}`;
    const expiresAt = isoInDays(30);
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber,
      expiresAt,
      quantity: 4,
      unitCost: 10,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 2, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 200,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;

    const receiptNow = new Date().toISOString();
    receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber,
      expiresAt,
      quantity: 2,
      unitCost: 30,
      now: receiptNow,
    });
    applyInventoryBalanceDelta(db, {
      tenantId,
      siteId,
      productId,
      delta: 2,
      now: receiptNow,
    });
    expect(
      await db
        .select({ onHand: inventoryLots.onHand, unitCost: inventoryLots.unitCost })
        .from(inventoryLots)
        .where(eq(inventoryLots.id, lot.lotId))
        .get()
    ).toEqual({ onHand: 4, unitCost: 20 });

    await voidSale(buildContext(), { id: saleId, reason: 'full ticket correction' });

    expect(
      await db
        .select({ onHand: inventoryLots.onHand, unitCost: inventoryLots.unitCost })
        .from(inventoryLots)
        .where(eq(inventoryLots.id, lot.lotId))
        .get()
    ).toEqual({ onHand: 6, unitCost: 16.67 });
    expect(
      await db
        .select({ onHand: inventoryBalances.onHand })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, tenantId),
            eq(inventoryBalances.siteId, siteId),
            eq(inventoryBalances.productId, productId)
          )
        )
        .get()
    ).toEqual({ onHand: 6 });
  });

  it('keeps lot cost for a sale voided while a chunked profit report runs', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Void during report',
      sku: `LOT-VOID-REPORT-${nanoid(5)}`,
      stock: 4,
    });
    receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: `L-VOID-REPORT-${nanoid(5)}`,
      expiresAt: isoInDays(30),
      quantity: 4,
      unitCost: 10,
      now: new Date().toISOString(),
    });
    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 2, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 200,
      discountAmount: 0,
    });
    const asOf = new Date().toISOString();
    const report = () =>
      computeProfitMarginReportChunked(db, {
        tenantId,
        fromDate: isoInDays(-1),
        toDate: asOf,
        asOf,
        limit: 500,
      });
    const before = await report();
    expect(before.products.find(row => row.productId === productId)).toMatchObject({
      revenue: 200,
      cogs: 20,
    });
    expect(before.summary.cogsFromLots).toBeGreaterThanOrEqual(20);

    // A void logged after the report's instant, read before that sale's batch,
    // must not move its cost from the consumed lots to the catalog cost of 40.
    await new Promise(resolve => setTimeout(resolve, 2));
    await voidSale(buildContext(), { id: (sale.sale as { id: string }).id, reason: 'mid-report' });

    expect(await report()).toEqual(before);
  });

  it('restores a depleted lot back to active on void', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({ name: 'Queso void', sku: 'LOT-VOID', stock: 4 });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-VOID',
      expiresAt: isoInDays(15),
      quantity: 4,
      unitCost: 50,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 4, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 400,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;
    expect(await lotOnHand(lot.lotId)).toBe(0);

    await voidSale(buildContext(), { id: saleId, reason: 'register error' });
    expect(await lotOnHand(lot.lotId)).toBe(4);
    const status = await db
      .select({ status: inventoryLots.status })
      .from(inventoryLots)
      .where(eq(inventoryLots.id, lot.lotId))
      .get();
    expect(status!.status).toBe('active');
    expect(
      await db
        .select({ lotId: saleItemLots.lotId, quantity: saleItemLots.quantity })
        .from(saleItemLots)
        .innerJoin(saleItems, eq(saleItems.id, saleItemLots.saleItemId))
        .where(and(eq(saleItemLots.tenantId, tenantId), eq(saleItems.saleId, saleId)))
        .all()
    ).toEqual([{ lotId: lot.lotId, quantity: 4 }]);
  });

  it('restores quantity without releasing a quarantined lot', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Medicine quarantine return',
      sku: 'LOT-QUARANTINE-RETURN',
      stock: 3,
    });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-QUARANTINED',
      expiresAt: isoInDays(30),
      quantity: 3,
      unitCost: 50,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 100,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;
    await db
      .update(inventoryLots)
      .set({ status: 'quarantined' })
      .where(and(eq(inventoryLots.id, lot.lotId), eq(inventoryLots.tenantId, tenantId)));

    await returnSale(buildContext(), { id: saleId, reason: 'supplier quarantine' });

    const restored = await db
      .select({ onHand: inventoryLots.onHand, status: inventoryLots.status })
      .from(inventoryLots)
      .where(eq(inventoryLots.id, lot.lotId))
      .get();
    expect(restored).toMatchObject({ onHand: 3, status: 'quarantined' });
  });

  it('marks a depleted lot expired when it expires before the reversal', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({
      name: 'Medicine expired return',
      sku: 'LOT-EXPIRED-RETURN',
      stock: 1,
    });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-EXPIRED-RETURN',
      expiresAt: isoInDays(30),
      quantity: 1,
      unitCost: 50,
      now: new Date().toISOString(),
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 100,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;
    await db
      .update(inventoryLots)
      .set({ expiresAt: isoInDays(-1) })
      .where(and(eq(inventoryLots.id, lot.lotId), eq(inventoryLots.tenantId, tenantId)));

    await returnSale(buildContext(), { id: saleId, reason: 'expired after sale' });

    const restored = await db
      .select({ onHand: inventoryLots.onHand, status: inventoryLots.status })
      .from(inventoryLots)
      .where(eq(inventoryLots.id, lot.lotId))
      .get();
    expect(restored).toMatchObject({ onHand: 1, status: 'expired' });
  });

  it('leaves non-lot products completely untouched (no provenance rows)', async () => {
    const db = getDatabase();
    const productId = nanoid();
    const now = new Date().toISOString();
    await db.insert(products).values({
      id: productId,
      tenantId,
      name: 'Non-lot product',
      sku: 'NO-LOT',
      price: 100,
      price2: 100,
      price3: 100,
      cost: 40,
      marginPercent1: 0,
      marginPercent2: 0,
      marginPercent3: 0,
      marginAmount1: 0,
      marginAmount2: 0,
      marginAmount3: 0,
      taxRate: 0,
      initialCost: 40,
      minStock: 0,
      tracksLots: false,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(unitXProduct).values({
      id: nanoid(),
      productId,
      unitId: baseUnitId,
      equivalence: 1,
      price: 100,
      isBase: true,
      createdAt: now,
      updatedAt: now,
    });
    // Non-lot product: seed the opening on_hand at the active site so the
    // sale's stock check passes (products.stock removed).
    await db.insert(inventoryBalances).values({
      id: nanoid(),
      tenantId,
      siteId,
      productId,
      onHand: 10,
      reserved: 0,
      createdAt: now,
      updatedAt: now,
    });

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 2, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 200,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;
    const line = await db
      .select({ id: saleItems.id })
      .from(saleItems)
      .where(eq(saleItems.saleId, saleId))
      .get();
    const provenance = await db
      .select()
      .from(saleItemLots)
      .where(eq(saleItemLots.saleItemId, line!.id))
      .all();
    expect(provenance).toHaveLength(0);
  });

  // the consumed/restored lots must reach sync_outbox, not just be
  // marked sync-pending on the row (they used to wait for the next receive).
  it('enqueues the mutated lots to sync_outbox on sale and on reversal', async () => {
    const db = getDatabase();
    const productId = await seedLotProduct({ name: 'Pan sync', sku: 'LOT-SYNC', stock: 6 });
    const lot = receiveInventoryLot(db, {
      tenantId,
      siteId,
      productId,
      lotNumber: 'L-SYNC',
      expiresAt: isoInDays(7),
      quantity: 6,
      unitCost: 20,
      now: new Date().toISOString(),
    });

    const lotOutboxRows = async () =>
      db
        .select({
          id: syncOutbox.id,
          operation: syncOutbox.operation,
          payload: syncOutbox.payload,
        })
        .from(syncOutbox)
        .where(
          and(
            eq(syncOutbox.tenantId, tenantId),
            eq(syncOutbox.entityType, 'inventory_lots'),
            eq(syncOutbox.entityId, lot.lotId)
          )
        )
        .all();

    const beforeSale = await lotOutboxRows();
    const beforeSaleIds = new Set(beforeSale.map(row => row.id));

    const sale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 4, unitPrice: 100, discount: 0 }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      amountReceived: 400,
      discountAmount: 0,
    });
    const saleId = (sale.sale as { id: string }).id;

    const afterSale = await lotOutboxRows();
    const saleLotRows = afterSale.filter(row => !beforeSaleIds.has(row.id));
    expect(saleLotRows).toHaveLength(1);
    expect(saleLotRows[0]?.operation).toBe('update');
    expect(saleLotRows[0]?.payload).toMatchObject({
      id: lot.lotId,
      saleId,
      onHand: 2,
      unitCost: 20,
      status: 'active',
    });

    await returnSale(buildContext(), { id: saleId, reason: 'sync test' });

    const afterReturn = await lotOutboxRows();
    const afterSaleIds = new Set(afterSale.map(row => row.id));
    const returnLotRows = afterReturn.filter(row => !afterSaleIds.has(row.id));
    expect(returnLotRows).toHaveLength(1);
    expect(returnLotRows[0]?.payload).toMatchObject({
      id: lot.lotId,
      saleId,
      onHand: 6,
      unitCost: 20,
      status: 'active',
    });
  });
});
