import { randomUUID } from 'node:crypto';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  inventoryCountIdentities,
  inventoryCountLines,
  inventoryCountSessions,
  inventoryLots,
  inventoryMovements,
  inventoryTransformationInputs,
  inventoryTransformationOutputs,
  inventoryTransformations,
  pharmacyLotFractionations,
  pharmacyRecallLots,
  pharmacyRecalls,
  products,
  providerPayableInvoicePurchases,
  providerPayableInvoices,
  providers,
  purchaseItemLots,
  purchaseItems,
  purchaseReturns,
  sites,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { registerDevice } from '../services/devices/devicesService.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { assertTenantDbConsistency } from './utils/tenantDbConsistency.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteA: string;
let siteB: string;
let unitId: string;
let providerId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;

const now = new Date().toISOString();
const today = now.slice(0, 10);

const as = (ctx: Context = fresh()) => appRouter.createCaller(ctx);
const pairedTo = (siteId: string): Context => ({ ...fresh({ siteId }), pairedSiteId: siteId });
const resolve = (movementId: string, ctx?: Context) =>
  as(ctx).inventory.resolveMovementSource({ movementId });
const adjust = (
  lotId: string,
  newUnitCost: number,
  ctx?: Context,
  expectedVersion = readLot(lotId).valuationVersion
) =>
  as(ctx).inventoryLots.adjustUntouchedUnitCost({
    lotId,
    newUnitCost,
    expectedVersion,
    reason: 'Error de digitación al recibir',
  });
const adjustTotal = (lotId: string, newTotalValue: number) =>
  as().inventoryLots.adjustUntouchedUnitCost({
    lotId,
    newTotalValue,
    expectedVersion: readLot(lotId).valuationVersion,
    reason: 'Error de digitación al recibir',
  });
const failsWith = (errorCode: string) => ({ cause: expect.objectContaining({ errorCode }) });

function createProduct(owner = tenantId) {
  const db = getDatabase();
  const id = nanoid();
  db.insert(products)
    .values({
      id,
      tenantId: owner,
      name: `Producto ${id}`,
      sku: id,
      price: 50,
      price2: 50,
      price3: 50,
      cost: 10,
      initialCost: 10,
      tracksStock: true,
      tracksLots: true,
    })
    .run();
  if (owner === tenantId) {
    db.insert(unitXProduct)
      .values({ id: nanoid(), productId: id, unitId, equivalence: 1, price: 50, isBase: true })
      .run();
  }
  return id;
}

function findMovement(
  productId: string,
  type: typeof inventoryMovements.$inferSelect.type,
  siteId = siteA
) {
  return getDatabase()
    .select()
    .from(inventoryMovements)
    .where(
      and(
        eq(inventoryMovements.productId, productId),
        eq(inventoryMovements.type, type),
        eq(inventoryMovements.siteId, siteId)
      )
    )
    .all()
    .at(-1)!;
}

const readLot = (id: string) =>
  getDatabase().select().from(inventoryLots).where(eq(inventoryLots.id, id)).get()!;

/** Buys one line per entry; each line lists the quantity received into every lot. */
async function buy(productId: string, lines: Array<Record<string, number>>) {
  const purchase = await as().purchases.create({
    providerId,
    items: lines.map(lots => ({
      productId,
      unitId,
      quantity: Object.values(lots).reduce((sum, quantity) => sum + quantity, 0),
      costPerUnit: 10,
      lotReceipts: Object.entries(lots).map(([lotNumber, baseQuantity]) => ({
        lotNumber,
        baseQuantity,
        expiresAt: null,
      })),
    })),
  });
  return { purchase, movement: findMovement(productId, 'purchase') };
}

/** One purchase of 5 units at 10 into a single lot. */
async function buyLot() {
  const productId = createProduct();
  const { purchase, movement } = await buy(productId, [{ 'L-1': 5 }]);
  const lot = getDatabase()
    .select()
    .from(inventoryLots)
    .where(eq(inventoryLots.productId, productId))
    .get()!;
  return { productId, purchase, movement, lot };
}
type BoughtLot = Awaited<ReturnType<typeof buyLot>>;

/** 1,000 units for 35.50: no 2-decimal unit cost multiplies back to that total. */
async function buyUnevenLot() {
  const productId = createProduct();
  const db = getDatabase();
  const boxId = nanoid();
  db.insert(units).values({ id: boxId, tenantId, name: boxId, abbreviation: boxId }).run();
  db.insert(unitXProduct)
    .values({ id: nanoid(), productId, unitId: boxId, equivalence: 1000, price: 50 })
    .run();
  const purchase = await as().purchases.create({
    providerId,
    items: [
      {
        productId,
        unitId: boxId,
        quantity: 1,
        costPerUnit: 35.5,
        lotReceipts: [{ lotNumber: 'L-1', baseQuantity: 1000, expiresAt: null }],
      },
    ],
  });
  const lot = db.select().from(inventoryLots).where(eq(inventoryLots.productId, productId)).get()!;
  return { productId, purchase, lot };
}

const sell = (productId: string, quantity = 1) =>
  as().sales.create({
    items: [{ productId, unitId, quantity, unitPrice: 30 }],
    paymentMethod: 'cash',
    amountReceived: 30 * quantity,
  });

async function returnSale(saleId: string) {
  const { items } = await as().sales.getById({ id: saleId });
  await as().sales.returnSale({
    id: saleId,
    reason: 'defective',
    items: [{ saleItemId: items[0]!.id, quantity: 1 }],
  });
}

const transfer = (productId: string, lotId: string, fromSiteId: string, toSiteId: string) =>
  as(fresh({ siteId: fromSiteId })).transfers.create({
    fromSiteId,
    toSiteId,
    items: [{ productId, quantity: 1, lotAllocations: [{ lotId, quantity: 1 }] }],
  });

async function returnToSupplier(purchaseId: string, baseQuantity = 1) {
  const { items } = await as().purchases.getById({ id: purchaseId });
  const itemLot = getDatabase()
    .select()
    .from(purchaseItemLots)
    .where(eq(purchaseItemLots.purchaseItemId, items[0]!.id))
    .get()!;
  await as().purchases.returnPurchase({
    id: purchaseId,
    reason: 'Unidad averiada',
    items: [
      {
        purchaseItemId: items[0]!.id,
        quantity: 1,
        lotAllocations: [{ purchaseItemLotId: itemLot.id, baseQuantity }],
      },
    ],
  });
}

function insertCount(
  { productId, lot }: BoughtLot,
  status: 'counting' | 'approved' | 'cancelled',
  countedQuantity: number | null,
  lineStatus: 'pending' | 'approved' | 'recount_required' | 'cancelled' = status === 'approved'
    ? 'approved'
    : status === 'cancelled'
      ? 'cancelled'
      : 'pending'
) {
  const db = getDatabase();
  const sessionId = nanoid();
  const lineId = nanoid();
  db.insert(inventoryCountSessions)
    .values({
      id: sessionId,
      tenantId,
      siteId: siteA,
      status,
      createdBy: userId,
      ...(status === 'approved' ? { approvedBy: userId, approvedAt: now } : {}),
      ...(status === 'cancelled'
        ? { cancelledBy: userId, cancelledAt: now, cancellationReason: 'Cancelado en prueba' }
        : {}),
    })
    .run();
  db.insert(inventoryCountLines)
    .values({
      id: lineId,
      tenantId,
      sessionId,
      productId,
      unitId,
      trackingMode: 'lots',
      status: lineStatus,
      expectedQuantity: 5,
      unitCostSnapshot: 10,
      ...(lineStatus === 'approved' ? { approvedBy: userId, approvedAt: now } : {}),
    })
    .run();
  db.insert(inventoryCountIdentities)
    .values({
      id: nanoid(),
      tenantId,
      lineId,
      kind: 'lots',
      sourceId: lot.id,
      code: lot.lotNumber,
      expectedQuantity: 5,
      countedQuantity,
      expectedStatus: 'active',
      expectedCustodyVersion: 0,
      unitCost: 10,
    })
    .run();
}

function insertTransformation() {
  const id = nanoid();
  getDatabase()
    .insert(inventoryTransformations)
    .values({
      id,
      tenantId,
      siteId: siteA,
      recipeNameSnapshot: 'Corte',
      kindSnapshot: 'cut',
      status: 'completed',
      totalInputCost: 10,
      totalOutputCost: 10,
      executedBy: userId,
    })
    .run();
  return id;
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get()!;
  tenantId = admin.tenantId;
  userId = admin.id;
  const site = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!;
  siteA = site.id;
  siteB = nanoid();
  db.insert(sites)
    .values({ id: siteB, tenantId, companyId: site.companyId, name: 'Sucursal Norte' })
    .run();
  unitId = db.select().from(units).where(eq(units.tenantId, tenantId)).get()!.id;
  providerId = nanoid();
  db.insert(providers).values({ id: providerId, tenantId, name: 'Proveedor Lotes' }).run();

  const { deviceId } = await registerDevice(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'lot-cost-test-device',
  });
  fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId,
    email: admin.email,
    siteId: siteA,
    deviceId,
  });
  await as().cashSessions.open({ registerName: 'Caja 1', openingFloat: 0 });
});

afterAll(async () => {
  await server.close();
});

describe('inventory.resolveMovementSource', () => {
  it('opens the purchase and lists every lot the product received in it', async () => {
    const { purchase, movement } = await buyLot();
    await expect(resolve(movement.id)).resolves.toMatchObject({
      source: { kind: 'purchase', id: purchase.id, label: purchase.purchaseNumber },
      lots: [
        {
          lotNumber: 'L-1',
          onHand: 5,
          unitCost: 10,
          carryingValueCents: 5000,
          blockedReason: null,
        },
      ],
    });

    const split = await buy(createProduct(), [{ 'L-A': 4, 'L-B': 6 }, { 'L-C': 3 }]);
    const { lots } = await resolve(split.movement.id);
    expect(lots.map(lot => lot.lotNumber)).toEqual(['L-A', 'L-B', 'L-C']);
  });

  it('opens the document a sale, return or transfer movement belongs to', async () => {
    const { productId, purchase, lot } = await buyLot();

    const sale = await sell(productId);
    const saleSource = { kind: 'sale', id: sale.id, label: sale.saleNumber };
    expect((await resolve(findMovement(productId, 'sale').id)).source).toEqual(saleSource);
    await returnSale(sale.id);
    expect((await resolve(findMovement(productId, 'return').id)).source).toEqual(saleSource);

    const sent = await transfer(productId, lot.id, siteA, siteB);
    for (const siteId of [siteA, siteB]) {
      const movement = findMovement(productId, 'transfer', siteId);
      expect((await resolve(movement.id, pairedTo(siteId))).source).toMatchObject({
        kind: 'transfer',
        id: sent.id,
      });
    }

    const returned = await buyLot();
    await returnToSupplier(returned.purchase.id);
    const purchaseReturn = getDatabase()
      .select()
      .from(purchaseReturns)
      .where(eq(purchaseReturns.purchaseId, returned.purchase.id))
      .get()!;
    const returnMovement = findMovement(returned.productId, 'return');
    expect(returnMovement.reference).toBe(purchaseReturn.id);
    expect((await resolve(returnMovement.id)).source).toMatchObject({
      kind: 'purchase',
      id: returned.purchase.id,
    });
    expect(purchase.id).not.toBe(returned.purchase.id);
  });

  it('has no document for a direct lot receipt or a manual adjustment', async () => {
    const productId = createProduct();
    const { lotId } = await as().inventoryLots.receive({
      siteId: siteA,
      productId,
      lotNumber: 'L-DIRECT',
      quantity: 4,
      unitCost: 11,
    });
    await expect(resolve(findMovement(productId, 'purchase').id)).resolves.toMatchObject({
      source: null,
      lots: [{ id: lotId, blockedReason: null }],
    });

    const movementId = insertMovement({ productId, type: 'adjustment', reference: 'conteo' });
    await expect(resolve(movementId)).resolves.toEqual({ source: null, lots: [] });
  });

  it('hides documents of another site from a paired terminal and movements of another tenant', async () => {
    const { productId, purchase, movement } = await buyLot();
    const sale = await sell(productId);
    await expect(resolve(movement.id, pairedTo(siteB))).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });

    // A typed reference on the terminal's own movement must not reveal the other site's document.
    for (const [type, reference, id] of [
      ['purchase', purchase.purchaseNumber, purchase.id],
      ['sale', sale.saleNumber, sale.id],
    ] as const) {
      const movementId = insertMovement({ productId, type, reference, siteId: siteB });
      await expect(resolve(movementId, pairedTo(siteB))).resolves.toEqual({
        source: null,
        lots: [],
      });
      expect((await resolve(movementId)).source?.id).toBe(id);
    }

    const other = insertOtherTenantLot();
    await expect(resolve(other.movementId)).rejects.toMatchObject({ code: 'NOT_FOUND' });
  });
});

function insertMovement(values: {
  productId: string;
  type: 'purchase' | 'sale' | 'adjustment';
  reference: string;
  siteId?: string;
  tenantId?: string;
}) {
  const id = nanoid();
  getDatabase()
    .insert(inventoryMovements)
    .values({
      id,
      tenantId,
      siteId: siteA,
      quantity: 0,
      previousStock: 0,
      newStock: 0,
      createdBy: userId,
      ...values,
    })
    .run();
  return id;
}

function insertOtherTenantLot() {
  const db = getDatabase();
  const otherTenantId = nanoid();
  db.insert(tenants).values({ id: otherTenantId, name: 'Otro', slug: otherTenantId }).run();
  const productId = createProduct(otherTenantId);
  const lotId = nanoid();
  db.insert(inventoryLots)
    .values({
      id: lotId,
      tenantId: otherTenantId,
      siteId: siteA,
      productId,
      lotNumber: 'L-OTRO',
      onHand: 5,
      unitCost: 10,
    })
    .run();
  const movementId = insertMovement({
    tenantId: otherTenantId,
    productId,
    type: 'purchase',
    reference: lotId,
  });
  return { lotId, movementId };
}

describe('inventoryLots.adjustUntouchedUnitCost', () => {
  it('revalues the lot with an audited zero-quantity movement and leaves catalog and purchase costs alone', async () => {
    const db = getDatabase();
    const { productId, purchase, lot } = await buyLot();
    const readCosts = () => ({
      product: db
        .select({ cost: products.cost, initialCost: products.initialCost })
        .from(products)
        .where(eq(products.id, productId))
        .get(),
      item: db.select().from(purchaseItems).where(eq(purchaseItems.purchaseId, purchase.id)).get(),
      itemLot: db
        .select()
        .from(purchaseItemLots)
        .where(eq(purchaseItemLots.inventoryLotId, lot.id))
        .get(),
    });
    const costsBefore = readCosts();

    const envelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: now,
    };
    const openedAt = lot.valuationVersion;
    const raised = await adjust(lot.id, 12.5, fresh({ envelope }), openedAt);
    expect(raised).toMatchObject({
      previousUnitCost: 10,
      unitCost: 12.5,
      previousValueCents: 5000,
      carryingValueCents: 6250,
      deltaCents: 1250,
    });
    await expect(adjust(lot.id, 12.5, fresh({ envelope }), openedAt)).resolves.toEqual(raised);

    const lowered = await adjust(lot.id, 11);
    expect(lowered).toMatchObject({ previousUnitCost: 12.5, unitCost: 11, deltaCents: -750 });
    await expect(adjust(lot.id, 11)).rejects.toMatchObject(failsWith('LOT_UNIT_COST_UNCHANGED'));

    const { items } = await as().inventory.listStock({ page: 1, perPage: 20, search: productId });
    expect(items[0]?.inventoryValue).toBe(55);
    await expect(resolve(raised.movementId)).resolves.toMatchObject({
      source: null,
      lots: [{ id: lot.id, unitCost: 11, carryingValueCents: 5500 }],
    });

    const movements = db
      .select()
      .from(inventoryMovements)
      .where(eq(inventoryMovements.reference, `lot-cost-adjustment:${lot.id}`))
      .all();
    expect(movements).toHaveLength(2);
    for (const { deltaCents, movementId } of [raised, lowered]) {
      expect(movements.find(movement => movement.id === movementId)).toMatchObject({
        type: 'adjustment',
        quantity: 0,
        previousStock: 5,
        newStock: 5,
        inventoryValueDeltaCents: deltaCents,
        cogsValueDeltaCents: deltaCents,
      });
    }
    const audits = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.action, 'inventory_lot.adjust_unit_cost'),
          eq(auditLogs.resourceId, lot.id)
        )
      )
      .all();
    expect(audits).toHaveLength(2);

    expect(readCosts()).toEqual(costsBefore);
    await assertTenantDbConsistency(db, tenantId);
  });

  it('reverses the corrected value when the purchase is later voided or returned', async () => {
    const db = getDatabase();
    const voided = await buyLot();
    await adjust(voided.lot.id, 14);
    await as().purchases.void({ id: voided.purchase.id, reason: 'Compra duplicada' });
    const netCents = db
      .select()
      .from(inventoryMovements)
      .where(eq(inventoryMovements.productId, voided.productId))
      .all()
      .reduce((sum, movement) => sum + (movement.inventoryValueDeltaCents ?? 0), 0);
    expect(netCents).toBe(0);

    const returned = await buyLot();
    await adjust(returned.lot.id, 15);
    await returnToSupplier(returned.purchase.id);
    expect(readLot(returned.lot.id)).toMatchObject({ onHand: 4, carryingValueCents: 6000 });

    await assertTenantDbConsistency(db, tenantId);
  });

  it('rejects the current cost even when the receipt total does not match it exactly', async () => {
    const { productId } = await buyUnevenLot();
    const { lots } = await resolve(findMovement(productId, 'purchase').id);
    expect(lots[0]).toMatchObject({ unitCost: 0.04, carryingValueCents: 3550 });

    await expect(adjust(lots[0]!.id, 0.04)).rejects.toMatchObject(
      failsWith('LOT_UNIT_COST_UNCHANGED')
    );
    expect(readLot(lots[0]!.id).carryingValueCents).toBe(3550);
  });

  it('keeps a corrected lot total to the cent and leaves no residue once the lot is sold', async () => {
    const { productId, lot } = await buyUnevenLot();
    await expect(adjustTotal(lot.id, 36.5)).resolves.toMatchObject({
      unitCost: 0.04,
      previousValueCents: 3550,
      carryingValueCents: 3650,
      deltaCents: 100,
    });
    expect(readLot(lot.id)).toMatchObject({ unitCost: 0.04, carryingValueCents: 3650 });
    const audit = getDatabase()
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.resourceId, lot.id))
      .get()!;
    expect(audit.before).toMatchObject({ unitCost: 0.04, carryingValueCents: 3550 });
    expect(audit.after).toMatchObject({ unitCost: 0.04, carryingValueCents: 3650 });
    await expect(adjustTotal(lot.id, 36.5)).rejects.toMatchObject(
      failsWith('LOT_UNIT_COST_UNCHANGED')
    );

    await sell(productId, 333);
    await sell(productId, 667);
    const soldCents = getDatabase()
      .select()
      .from(inventoryMovements)
      .where(and(eq(inventoryMovements.productId, productId), eq(inventoryMovements.type, 'sale')))
      .all()
      .reduce((sum, movement) => sum + movement.inventoryValueDeltaCents!, 0);
    expect(soldCents).toBe(-3650);
    expect(readLot(lot.id)).toMatchObject({ onHand: 0, carryingValueCents: 0 });
    await assertTenantDbConsistency(getDatabase(), tenantId);
  });

  it('returns a lot to the supplier at its corrected total', async () => {
    const { productId, purchase, lot } = await buyUnevenLot();
    await adjustTotal(lot.id, 36.5);
    await returnToSupplier(purchase.id, 1000);
    expect(findMovement(productId, 'return').inventoryValueDeltaCents).toBe(-3650);
    expect(readLot(lot.id)).toMatchObject({ onHand: 0, carryingValueCents: 0 });
    await assertTenantDbConsistency(getDatabase(), tenantId);
  });

  it('derives the unit cost from the total by the receipt rule', async () => {
    const { lot } = await buyLot();
    await adjustTotal(lot.id, 50.03);
    expect(readLot(lot.id)).toMatchObject({ unitCost: 10.01, carryingValueCents: 5003 });
  });

  it.each([{}, { newUnitCost: 12, newTotalValue: 60 }])(
    'requires exactly one basis per correction (%j)',
    async basis => {
      const { lot } = await buyLot();
      await expect(
        as().inventoryLots.adjustUntouchedUnitCost({
          lotId: lot.id,
          ...basis,
          expectedVersion: lot.valuationVersion,
          reason: 'Error de digitación al recibir',
        })
      ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
      expect(readLot(lot.id)).toMatchObject({ unitCost: 10, carryingValueCents: 5000 });
    }
  );

  it('rejects a correction made from a card another user already changed', async () => {
    const { lot, movement } = await buyLot();
    const { lots } = await resolve(movement.id);
    await adjust(lot.id, 12, fresh(), lots[0]!.valuationVersion);
    await expect(adjust(lot.id, 11, fresh(), lots[0]!.valuationVersion)).rejects.toMatchObject(
      failsWith('STALE_VERSION')
    );
    expect(readLot(lot.id).unitCost).toBe(12);
  });

  it.each(['sale', 'correction'] as const)(
    'keeps one consistent cost when a sale and a correction race, %s first',
    async first => {
      const { productId, lot } = await buyLot();
      const actions = [() => sell(productId), () => adjust(lot.id, 12)];
      const results = await Promise.allSettled(
        (first === 'sale' ? actions : actions.reverse()).map(action => action())
      );
      const corrected = results[first === 'sale' ? 1 : 0]!.status === 'fulfilled';
      expect(readLot(lot.id)).toMatchObject({
        onHand: 4,
        carryingValueCents: corrected ? 4800 : 4000,
      });
      await assertTenantDbConsistency(getDatabase(), tenantId);
    }
  );

  const blockedStates: Array<
    [state: string, blockedReason: string, arrange: (bought: BoughtLot) => unknown]
  > = [
    ['sold', 'consumed', ({ productId }) => sell(productId)],
    [
      'sold and fully returned',
      'consumed',
      async ({ productId }) => returnSale((await sell(productId)).id),
    ],
    [
      'transferred out',
      'consumed',
      ({ productId, lot }) => transfer(productId, lot.id, siteA, siteB),
    ],
    [
      'partly returned to the supplier',
      'consumed',
      ({ purchase }) => returnToSupplier(purchase.id),
    ],
    [
      'used by a transformation',
      'consumed',
      ({ productId, lot }) =>
        getDatabase()
          .insert(inventoryTransformationInputs)
          .values({
            id: nanoid(),
            tenantId,
            transformationId: insertTransformation(),
            productId,
            lotId: lot.id,
            lotNumberSnapshot: lot.lotNumber,
            sourceStatusSnapshot: 'active',
            baseQuantity: 1,
            unitCost: 10,
            totalCost: 10,
          })
          .run(),
    ],
    [
      'extended by a transformation',
      'consumed',
      ({ productId, lot }) =>
        getDatabase()
          .insert(inventoryTransformationOutputs)
          .values({
            id: nanoid(),
            tenantId,
            transformationId: insertTransformation(),
            productId,
            lotId: lot.id,
            lotNumberSnapshot: lot.lotNumber,
            role: 'primary',
            baseQuantity: 1,
            allocationWeight: 1,
            allocatedCost: 10,
            unitCost: 10,
            previousProductCost: 10,
            previousProductInitialCost: 10,
            resultingProductCost: 10,
            resultingProductInitialCost: 10,
            resultingProductSyncVersion: 0,
            resultingBalanceVersion: 0,
          })
          .run(),
    ],
    [
      'fractionated',
      'consumed',
      async ({ productId, lot, movement }) => {
        const target = await buyLot();
        getDatabase()
          .insert(pharmacyLotFractionations)
          .values({
            id: nanoid(),
            tenantId,
            siteId: siteA,
            sourceProductId: productId,
            sourceLotId: lot.id,
            targetProductId: target.productId,
            targetLotId: target.lot.id,
            sourceQuantity: 1,
            targetQuantity: 10,
            unitsPerSource: 10,
            sourceLotNumber: lot.lotNumber,
            targetLotNumber: target.lot.lotNumber,
            transferredValueCents: 1000,
            sourceMovementId: movement.id,
            targetMovementId: target.movement.id,
            reason: 'Fraccionamiento',
            actorId: userId,
            occurredAt: now,
          })
          .run();
        expect((await resolve(target.movement.id)).lots[0]?.blockedReason).toBe('consumed');
      },
    ],
    ['counted with a variance', 'consumed', bought => insertCount(bought, 'approved', 4)],
    [
      'con variación en línea aprobada de una sesión parcialmente aprobada',
      'consumed',
      bought => insertCount(bought, 'counting', 4, 'approved'),
    ],
    ['under an open count', 'active_count', bought => insertCount(bought, 'counting', null)],
    [
      'recalled',
      'recalled',
      ({ lot }) => {
        const recallId = nanoid();
        const db = getDatabase();
        db.insert(pharmacyRecalls)
          .values({
            id: recallId,
            tenantId,
            scopeType: 'lot',
            lotId: lot.id,
            reason: 'Alerta sanitaria',
            status: 'active',
            initiatedBy: userId,
            initiatedAt: now,
          })
          .run();
        db.insert(pharmacyRecallLots)
          .values({ recallId, lotId: lot.id, tenantId, previousStatus: 'active' })
          .run();
      },
    ],
    [
      'quarantined',
      'not_active',
      ({ lot }) =>
        getDatabase()
          .update(inventoryLots)
          .set({ status: 'quarantined' })
          .where(eq(inventoryLots.id, lot.id))
          .run(),
    ],
    ['received twice', 'blended_lot', ({ productId }) => buy(productId, [{ 'L-1': 5 }])],
    [
      'without a frozen lot value',
      'legacy_valuation_unadopted',
      ({ lot }) =>
        getDatabase()
          .update(inventoryLots)
          .set({ carryingValueCents: null, valuationQuantity: null })
          .where(eq(inventoryLots.id, lot.id))
          .run(),
    ],
    [
      'without a frozen receipt value',
      'legacy_valuation_unadopted',
      ({ lot }) =>
        getDatabase()
          .update(purchaseItemLots)
          .set({ totalCostCents: null })
          .where(eq(purchaseItemLots.inventoryLotId, lot.id))
          .run(),
    ],
    [
      'from a voided purchase',
      'voided_purchase',
      ({ purchase }) => as().purchases.void({ id: purchase.id, reason: 'Compra anulada' }),
    ],
    [
      'invoiced by the supplier, open or paid',
      'payable_linked',
      async ({ purchase, movement }) => {
        const invoice = await as().providerPayables.createInvoice({
          providerId,
          purchaseId: purchase.id,
          documentNumber: `FAC-${nanoid(6)}`,
          issuedAt: today,
          dueAt: today,
          amount: 50,
        });
        expect((await resolve(movement.id)).lots[0]?.blockedReason).toBe('payable_linked');
        await as().providerPayables.recordPayment({
          providerId,
          amount: 50,
          method: 'transfer',
          paidAt: today,
          allocations: [{ invoiceId: invoice.id, amount: 50 }],
        });
      },
    ],
    [
      'on a consolidated supplier invoice',
      'payable_linked',
      ({ purchase }) => {
        const invoiceId = nanoid();
        const db = getDatabase();
        db.insert(providerPayableInvoices)
          .values({
            id: invoiceId,
            tenantId,
            providerId,
            siteId: siteA,
            kind: 'invoice',
            documentNumber: `FAC-${invoiceId}`,
            issuedAt: today,
            dueAt: today,
            amount: 50,
            createdBy: userId,
          })
          .run();
        db.insert(providerPayableInvoicePurchases)
          .values({ id: nanoid(), tenantId, invoiceId, purchaseId: purchase.id })
          .run();
      },
    ],
  ];

  it.each(blockedStates)('rejects a lot %s as %s', async (_state, blockedReason, arrange) => {
    const bought = await buyLot();
    await arrange(bought);

    const { lots } = await resolve(bought.movement.id);
    expect(lots[0]?.blockedReason).toBe(blockedReason);
    const errorCode =
      {
        consumed: 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED',
        payable_linked: 'LOT_UNIT_COST_ADJUSTMENT_PAYABLE_LINKED',
      }[blockedReason] ?? 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED';
    await expect(adjust(bought.lot.id, 99)).rejects.toMatchObject(failsWith(errorCode));
    expect(readLot(bought.lot.id).unitCost).toBe(10);
  });

  it('permite ajustar costo cuando el conteo fue cancelado o la línea del lote se canceló tras aprobación parcial', async () => {
    const cancelledSessionLot = await buyLot();
    insertCount(cancelledSessionLot, 'cancelled', null, 'cancelled');
    expect((await resolve(cancelledSessionLot.movement.id)).lots[0]?.blockedReason).toBeNull();

    const cancelledLineInApprovedLot = await buyLot();
    insertCount(cancelledLineInApprovedLot, 'approved', 4, 'cancelled');
    expect(
      (await resolve(cancelledLineInApprovedLot.movement.id)).lots[0]?.blockedReason
    ).toBeNull();
  });

  it('rejects a lot of another site from a paired terminal and a lot of another tenant', async () => {
    const { lot } = await buyLot();
    await expect(adjust(lot.id, 15, pairedTo(siteB))).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(adjust(insertOtherTenantLot().lotId, 15)).rejects.toMatchObject(
      failsWith('LOT_NOT_FOUND')
    );
  });
});
