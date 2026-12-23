import { randomUUID } from 'node:crypto';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { TRPCError } from '@trpc/server';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  companies,
  devices,
  inventoryCountIdentities,
  inventoryCountLines,
  inventoryCountSessions,
  inventoryLotEvents,
  inventoryLots,
  inventoryMovements,
  inventoryTransformationInputs,
  inventoryTransformationOutputs,
  inventoryTransformations,
  pharmacyFneLedger,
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
import { ServerErrorWithCode } from '../lib/errorCodes.js';
import { signAccessToken } from '../security/authTokens.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { computeProfitInventoryShrinkage } from '../services/reports/profit-shrinkage.js';
import { createContext, type Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { assertTenantDbConsistency } from './utils/tenantDbConsistency.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let userSessionVersion: number;
let primarySiteId: string;
let secondarySiteId: string;
let baseUnitId: string;
let providerId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;
let pairedSiteADeviceId: string;

function expectErrorCode(error: unknown, code: string): void {
  expect(error).toBeInstanceOf(TRPCError);
  expect((error as TRPCError).cause).toBeInstanceOf(ServerErrorWithCode);
  expect(((error as TRPCError).cause as ServerErrorWithCode).errorCode).toBe(code);
}

async function createLotProduct(name: string, initialCost = 10) {
  const db = getDatabase();
  const id = nanoid();
  const now = new Date().toISOString();
  db.insert(products)
    .values({
      id,
      tenantId,
      name,
      sku: `LOT-${nanoid(8)}`,
      price: 50,
      price2: 50,
      price3: 50,
      cost: initialCost,
      initialCost,
      tracksStock: true,
      tracksLots: true,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  db.insert(unitXProduct)
    .values({
      id: nanoid(),
      productId: id,
      unitId: baseUnitId,
      equivalence: 1,
      price: 50,
      isBase: true,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  return id;
}

async function createPurchaseWithLots(args: {
  productId: string;
  siteId?: string;
  items: Array<{
    quantity: number;
    costPerUnit: number;
    lotReceipts: Array<{ lotNumber: string; quantity: number; expiresAt?: string | null }>;
  }>;
}) {
  const siteId = args.siteId ?? primarySiteId;
  const caller = appRouter.createCaller(fresh({ siteId }));
  const purchase = await caller.purchases.create({
    providerId,
    items: args.items.map(item => ({
      productId: args.productId,
      unitId: baseUnitId,
      quantity: item.quantity,
      costPerUnit: item.costPerUnit,
      lotReceipts: item.lotReceipts.map(r => ({
        lotNumber: r.lotNumber,
        baseQuantity: r.quantity,
        expiresAt: r.expiresAt ?? null,
      })),
    })),
  });
  const db = getDatabase();
  const movement = db
    .select()
    .from(inventoryMovements)
    .where(
      and(
        eq(inventoryMovements.tenantId, tenantId),
        eq(inventoryMovements.type, 'purchase'),
        eq(inventoryMovements.reference, purchase.id),
        eq(inventoryMovements.productId, args.productId)
      )
    )
    .get();
  const lots = db
    .select()
    .from(inventoryLots)
    .where(
      and(
        eq(inventoryLots.tenantId, tenantId),
        eq(inventoryLots.siteId, siteId),
        eq(inventoryLots.productId, args.productId)
      )
    )
    .all();
  return { purchase, movement: movement!, lots };
}

async function makePairedContext(opts: {
  siteIdHeader: string;
  deviceIdHeader: string;
  envelope?: { operationId: string; idempotencyKey: string; clientCreatedAt: string };
}): Promise<Context> {
  const accessToken = signAccessToken(server.app, {
    id: userId,
    email: 'admin@localhost',
    role: 'admin',
    tenantId,
    sessionVersion: userSessionVersion,
  });
  const req = {
    server: server.app,
    headers: {
      authorization: `Bearer ${accessToken}`,
      'x-site-id': opts.siteIdHeader,
      'x-device-id': opts.deviceIdHeader,
      ...(opts.envelope ? { 'x-puntovivo-envelope': JSON.stringify(opts.envelope) } : {}),
    },
  } as unknown as Context['req'];
  return createContext({ req, res: {} as Context['res'] });
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const now = new Date().toISOString();

  const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
  if (!admin) throw new Error('Expected seeded admin');
  tenantId = admin.tenantId;
  userId = admin.id;
  userSessionVersion = admin.sessionVersion;

  const tenantSites = db.select().from(sites).where(eq(sites.tenantId, tenantId)).all();
  primarySiteId = tenantSites[0]!.id;
  if (tenantSites.length > 1) {
    secondarySiteId = tenantSites[1]!.id;
  } else {
    secondarySiteId = nanoid();
    db.insert(sites)
      .values({
        id: secondarySiteId,
        tenantId,
        companyId: tenantSites[0]!.companyId,
        name: 'Sucursal Norte',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  }

  const unit = db.select().from(units).where(eq(units.tenantId, tenantId)).get();
  if (!unit) throw new Error('Expected seeded unit');
  baseUnitId = unit.id;

  const existingProvider = db
    .select()
    .from(providers)
    .where(eq(providers.tenantId, tenantId))
    .get();
  if (existingProvider) {
    providerId = existingProvider.id;
  } else {
    providerId = nanoid();
    db.insert(providers)
      .values({
        id: providerId,
        tenantId,
        name: 'Proveedor Lotes',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  }

  const reg = await registerDeviceService(db, {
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
    siteId: primarySiteId,
    deviceId: reg.deviceId,
    defaultRole: 'admin',
  });

  const pairedReg = await registerDeviceService(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'paired-site-a-device',
  });
  pairedSiteADeviceId = pairedReg.deviceId;
  db.update(devices)
    .set({ kind: 'hub_client', authorityRole: 'hub_client', pairedSiteId: primarySiteId })
    .where(eq(devices.id, pairedSiteADeviceId))
    .run();

  // Open a cash session on primarySiteId so sales tests can complete sales.
  const openSession = db
    .select()
    .from(cashSessions)
    .where(
      and(
        eq(cashSessions.tenantId, tenantId),
        eq(cashSessions.siteId, primarySiteId),
        eq(cashSessions.cashierId, userId),
        eq(cashSessions.status, 'open')
      )
    )
    .get();
  if (!openSession) {
    await appRouter.createCaller(fresh()).cashSessions.open({
      registerName: 'Caja 1',
      openingFloat: 0,
    });
  }
});

afterAll(async () => {
  await server.close();
});

describe('inventory.resolveMovementSource', () => {
  it('resolves purchase movements with 1 lot, 2 lots on one line, and same product across 2 lines', async () => {
    const productId = await createLotProduct('Café Lote Multi');
    const single = await createPurchaseWithLots({
      productId,
      items: [
        { quantity: 5, costPerUnit: 12, lotReceipts: [{ lotNumber: 'L-SINGLE', quantity: 5 }] },
      ],
    });
    const caller = appRouter.createCaller(fresh());
    const singleResolved = await caller.inventory.resolveMovementSource({
      movementId: single.movement.id,
    });
    expect(singleResolved.source).toEqual({
      kind: 'purchase',
      id: single.purchase.id,
      label: single.purchase.purchaseNumber,
    });
    expect(singleResolved.lots).toHaveLength(1);
    expect(singleResolved.lots[0]).toMatchObject({
      lotNumber: 'L-SINGLE',
      onHand: 5,
      unitCost: 12,
      carryingValueCents: 6000,
      blockedReason: null,
    });

    const multiProductId = await createLotProduct('Café Dos Lotes Misma Línea');
    const multiLine = await createPurchaseWithLots({
      productId: multiProductId,
      items: [
        {
          quantity: 10,
          costPerUnit: 15,
          lotReceipts: [
            { lotNumber: 'L-A', quantity: 4 },
            { lotNumber: 'L-B', quantity: 6 },
          ],
        },
      ],
    });
    const multiResolved = await caller.inventory.resolveMovementSource({
      movementId: multiLine.movement.id,
    });
    expect(multiResolved.lots.map(l => l.lotNumber).sort()).toEqual(['L-A', 'L-B']);

    const twoLinesProductId = await createLotProduct('Café Mismo Producto 2 Líneas');
    const twoLines = await createPurchaseWithLots({
      productId: twoLinesProductId,
      items: [
        { quantity: 3, costPerUnit: 8, lotReceipts: [{ lotNumber: 'L-LINE-1', quantity: 3 }] },
        { quantity: 7, costPerUnit: 9, lotReceipts: [{ lotNumber: 'L-LINE-2', quantity: 7 }] },
      ],
    });
    const twoLinesResolved = await caller.inventory.resolveMovementSource({
      movementId: twoLines.movement.id,
    });
    expect(twoLinesResolved.lots.map(l => l.lotNumber).sort()).toEqual(['L-LINE-1', 'L-LINE-2']);
  });

  it('resolves sale, sale return, purchase return, transfer (including bidirectional pairedSiteId), direct lot receipt, and manual adjustment', async () => {
    const db = getDatabase();
    const productId = await createLotProduct('Producto Trazabilidad Completa');
    const { purchase, lots } = await createPurchaseWithLots({
      productId,
      items: [
        { quantity: 10, costPerUnit: 20, lotReceipts: [{ lotNumber: 'L-TRACE', quantity: 10 }] },
      ],
    });
    const lot = lots[0]!;

    // 1. Sale
    const sale = await appRouter.createCaller(fresh()).sales.create({
      items: [{ productId, unitId: baseUnitId, quantity: 2, unitPrice: 40 }],
      paymentMethod: 'cash',
      amountReceived: 80,
    });
    const saleMovement = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'sale'),
          eq(inventoryMovements.reference, sale.id)
        )
      )
      .get()!;
    const saleResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: saleMovement.id });
    expect(saleResolved.source).toEqual({
      kind: 'sale',
      id: sale.id,
      label: sale.saleNumber,
    });

    // 2. Sale return
    const saleDetail = await appRouter.createCaller(fresh()).sales.getById({ id: sale.id });
    await appRouter.createCaller(fresh()).sales.returnSale({
      id: sale.id,
      reason: 'defective',
      items: [{ saleItemId: saleDetail.items[0]!.id, quantity: 1 }],
    });
    const saleReturnMovement = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'return'),
          eq(inventoryMovements.reference, sale.id)
        )
      )
      .get()!;
    const saleReturnResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: saleReturnMovement.id });
    expect(saleReturnResolved.source).toEqual({
      kind: 'sale',
      id: sale.id,
      label: sale.saleNumber,
    });

    // 3. Purchase return
    const purchaseDetail = await appRouter
      .createCaller(fresh())
      .purchases.getById({ id: purchase.id });
    const purchaseItemLotRow = db
      .select()
      .from(purchaseItemLots)
      .where(
        and(eq(purchaseItemLots.tenantId, tenantId), eq(purchaseItemLots.inventoryLotId, lot.id))
      )
      .get()!;
    await appRouter.createCaller(fresh()).purchases.returnPurchase({
      id: purchase.id,
      reason: 'Damaged units',
      items: [
        {
          purchaseItemId: purchaseDetail.items[0]!.id,
          quantity: 1,
          lotAllocations: [{ purchaseItemLotId: purchaseItemLotRow.id, baseQuantity: 1 }],
        },
      ],
    });
    const purchaseReturnRow = db
      .select()
      .from(purchaseReturns)
      .where(
        and(eq(purchaseReturns.tenantId, tenantId), eq(purchaseReturns.purchaseId, purchase.id))
      )
      .get()!;
    const purchaseReturnMovement = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'return'),
          eq(inventoryMovements.reference, purchaseReturnRow.id)
        )
      )
      .get()!;
    const purchaseReturnResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: purchaseReturnMovement.id });
    expect(purchaseReturnResolved.source).toEqual({
      kind: 'purchase',
      id: purchase.id,
      label: purchase.purchaseNumber,
    });

    // 4. Transfer (outgoing from site A -> site B, and incoming from site B -> site A)
    const transferOut = await appRouter.createCaller(fresh()).transfers.create({
      fromSiteId: primarySiteId,
      toSiteId: secondarySiteId,
      items: [{ productId, quantity: 2, lotAllocations: [{ lotId: lot.id, quantity: 2 }] }],
    });
    const outMovementOnSiteA = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'transfer'),
          eq(inventoryMovements.reference, transferOut.id),
          eq(inventoryMovements.siteId, primarySiteId)
        )
      )
      .get()!;
    const pairedCtx = await makePairedContext({
      siteIdHeader: primarySiteId,
      deviceIdHeader: pairedSiteADeviceId,
    });
    const outResolved = await appRouter
      .createCaller(pairedCtx)
      .inventory.resolveMovementSource({ movementId: outMovementOnSiteA.id });
    expect(outResolved.source?.kind).toBe('transfer');
    expect(outResolved.source?.id).toBe(transferOut.id);

    // Incoming transfer from site B -> site A: destination movement sits at primarySiteId
    const siteBLot = db
      .select()
      .from(inventoryLots)
      .where(
        and(
          eq(inventoryLots.tenantId, tenantId),
          eq(inventoryLots.siteId, secondarySiteId),
          eq(inventoryLots.productId, productId)
        )
      )
      .get()!;
    const transferIn = await appRouter
      .createCaller(fresh({ siteId: secondarySiteId }))
      .transfers.create({
        fromSiteId: secondarySiteId,
        toSiteId: primarySiteId,
        items: [{ productId, quantity: 1, lotAllocations: [{ lotId: siteBLot.id, quantity: 1 }] }],
      });
    const inMovementOnSiteA = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'transfer'),
          eq(inventoryMovements.reference, transferIn.id),
          eq(inventoryMovements.siteId, primarySiteId)
        )
      )
      .get()!;
    const inResolved = await appRouter
      .createCaller(pairedCtx)
      .inventory.resolveMovementSource({ movementId: inMovementOnSiteA.id });
    expect(inResolved.source?.kind).toBe('transfer');
    expect(inResolved.source?.id).toBe(transferIn.id);

    // Cross-site movement on secondarySiteId is rejected by RECORD_SITE_GUARDS for pairedSiteADeviceId
    const outMovementOnSiteB = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'transfer'),
          eq(inventoryMovements.reference, transferOut.id),
          eq(inventoryMovements.siteId, secondarySiteId)
        )
      )
      .get()!;
    await expect(
      appRouter
        .createCaller(pairedCtx)
        .inventory.resolveMovementSource({ movementId: outMovementOnSiteB.id })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    // 5. Direct lot receipt & manual movement
    const directProductId = await createLotProduct('Lote Directo');
    const directLot = await appRouter.createCaller(fresh()).inventoryLots.receive({
      siteId: primarySiteId,
      productId: directProductId,
      lotNumber: 'L-DIRECT',
      quantity: 4,
      unitCost: 11,
    });
    const directMovement = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.type, 'purchase'),
          eq(inventoryMovements.reference, directLot.lotId)
        )
      )
      .get()!;
    const directResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: directMovement.id });
    expect(directResolved.source).toBeNull();
    expect(directResolved.lots).toHaveLength(1);
    expect(directResolved.lots[0]?.blockedReason).toBeNull();

    const manualMovementId = nanoid();
    db.insert(inventoryMovements)
      .values({
        id: manualMovementId,
        tenantId,
        productId: directProductId,
        siteId: primarySiteId,
        type: 'adjustment',
        quantity: 0,
        previousStock: 4,
        newStock: 4,
        reference: 'manual-adjustment',
        notes: 'Manual note',
        createdBy: userId,
        createdAt: new Date().toISOString(),
      })
      .run();
    const manualResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: manualMovementId });
    expect(manualResolved).toEqual({ source: null, lots: [] });

    // 6. Cross-tenant isolation
    const otherTenantId = nanoid();
    const otherCompanyId = nanoid();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Otro Tenant',
        slug: `other-${nanoid(6)}`,
        createdAt: now,
      })
      .run();
    db.insert(companies)
      .values({ id: otherCompanyId, tenantId: otherTenantId, name: 'Otra Empresa', createdAt: now })
      .run();
    const otherSiteId = nanoid();
    db.insert(sites)
      .values({
        id: otherSiteId,
        tenantId: otherTenantId,
        companyId: otherCompanyId,
        name: 'Otra Sede',
        createdAt: now,
      })
      .run();
    const otherUserId = nanoid();
    db.insert(users)
      .values({
        id: otherUserId,
        tenantId: otherTenantId,
        email: `other-${nanoid(6)}@example.com`,
        passwordHash: 'hash',
        name: 'Other Admin',
        role: 'admin',
        createdAt: now,
      })
      .run();
    const otherReg = await registerDeviceService(db, {
      tenantId: otherTenantId,
      userId: otherUserId,
      kind: 'web',
      name: 'other-dev',
    });
    const otherFresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId: otherTenantId,
      userId: otherUserId,
      email: 'other@example.com',
      siteId: otherSiteId,
      deviceId: otherReg.deviceId,
      defaultRole: 'admin',
    });
    await expect(
      appRouter
        .createCaller(otherFresh())
        .inventory.resolveMovementSource({ movementId: directMovement.id })
    ).rejects.toMatchObject({ code: 'NOT_FOUND' });
  });

  it('hides from a paired terminal the documents of another site named by a typed reference', async () => {
    const db = getDatabase();
    const productId = await createLotProduct('Producto Referencia Ajena');
    const { purchase } = await createPurchaseWithLots({
      productId,
      items: [{ quantity: 3, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-A', quantity: 3 }] }],
    });
    const sale = await appRouter.createCaller(fresh()).sales.create({
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 40 }],
      paymentMethod: 'cash',
      amountReceived: 40,
    });
    const { deviceId } = await registerDeviceService(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'paired-site-b-device',
    });
    db.update(devices)
      .set({ kind: 'hub_client', authorityRole: 'hub_client', pairedSiteId: secondarySiteId })
      .where(eq(devices.id, deviceId))
      .run();
    const paired = appRouter.createCaller(
      await makePairedContext({ siteIdHeader: secondarySiteId, deviceIdHeader: deviceId })
    );
    for (const { type, reference, source } of [
      {
        type: 'purchase' as const,
        reference: purchase.purchaseNumber,
        source: { kind: 'purchase', id: purchase.id, label: purchase.purchaseNumber },
      },
      {
        type: 'sale' as const,
        reference: sale.saleNumber,
        source: { kind: 'sale', id: sale.id, label: sale.saleNumber },
      },
    ]) {
      const movementId = nanoid();
      db.insert(inventoryMovements)
        .values({
          id: movementId,
          tenantId,
          productId,
          siteId: secondarySiteId,
          type,
          quantity: 0,
          previousStock: 2,
          newStock: 2,
          reference,
          createdBy: userId,
          createdAt: new Date().toISOString(),
        })
        .run();
      await expect(paired.inventory.resolveMovementSource({ movementId })).resolves.toEqual({
        source: null,
        lots: [],
      });
      const tenantWide = await appRouter
        .createCaller(fresh())
        .inventory.resolveMovementSource({ movementId });
      expect(tenantWide.source).toEqual(source);
    }
  });
});

describe('inventoryLots.adjustUntouchedUnitCost', () => {
  it('adjusts untouched lot cost, updates listStock valuation, creates quantity=0 movement + audit log, supports idempotency and multiple adjustments without mutating catalog/purchase costs', async () => {
    const db = getDatabase();
    const productId = await createLotProduct('Producto Ajuste Costo', 10);
    const { purchase, lots } = await createPurchaseWithLots({
      productId,
      items: [
        { quantity: 10, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-ADJ-1', quantity: 10 }] },
      ],
    });
    const lot = lots[0]!;
    const beforeProduct = db.select().from(products).where(eq(products.id, productId)).get()!;
    const beforePurchaseItem = db
      .select()
      .from(purchaseItems)
      .where(eq(purchaseItems.purchaseId, purchase.id))
      .get()!;
    const beforePurchaseLot = db
      .select()
      .from(purchaseItemLots)
      .where(eq(purchaseItemLots.inventoryLotId, lot.id))
      .get()!;

    // First adjustment with fixed envelope to test idempotent replay
    const envelope1 = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const res1 = await appRouter
      .createCaller(fresh({ envelope: envelope1 }))
      .inventoryLots.adjustUntouchedUnitCost({
        lotId: lot.id,
        newUnitCost: 12.5,
        reason: 'Corrección de costo digitado en recepción',
      });
    expect(res1).toMatchObject({
      lotId: lot.id,
      previousUnitCost: 10,
      unitCost: 12.5,
      previousValueCents: 10000,
      carryingValueCents: 12500,
      deltaCents: 2500,
    });

    // Idempotent replay returns exact same result and does not duplicate movements
    const replay = await appRouter
      .createCaller(fresh({ envelope: envelope1 }))
      .inventoryLots.adjustUntouchedUnitCost({
        lotId: lot.id,
        newUnitCost: 12.5,
        reason: 'Corrección de costo digitado en recepción',
      });
    expect(replay).toEqual(res1);

    // Valuation in inventory.listStock reflects 125.00
    const stockList = await appRouter
      .createCaller(fresh())
      .inventory.listStock({ page: 1, perPage: 20, search: 'Producto Ajuste Costo' });
    const stockRow = stockList.items.find(row => row.id === productId);
    expect(stockRow?.inventoryValue).toBe(125);

    // Resolve the revaluation movement itself -> source: null, lots: [lot]
    const adjResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: res1.movementId });
    expect(adjResolved.source).toBeNull();
    expect(adjResolved.lots).toHaveLength(1);
    expect(adjResolved.lots[0]).toMatchObject({
      id: lot.id,
      unitCost: 12.5,
      carryingValueCents: 12500,
    });

    // Second consecutive adjustment downward (tests negative deltaCents + shrinkage exclusion)
    const res2 = await appRouter.createCaller(fresh()).inventoryLots.adjustUntouchedUnitCost({
      lotId: lot.id,
      newUnitCost: 11,
      reason: 'Segundo ajuste por descuento confirmado',
    });
    expect(res2).toMatchObject({
      previousUnitCost: 12.5,
      unitCost: 11,
      previousValueCents: 12500,
      carryingValueCents: 11000,
      deltaCents: -1500,
    });

    // Two adjustment movements (both quantity = 0, paired deltas) and two audit logs
    const adjMovements = db
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.reference, `lot-cost-adjustment:${lot.id}`)
        )
      )
      .all();
    expect(adjMovements).toHaveLength(2);
    for (const mv of adjMovements) {
      expect(mv.type).toBe('adjustment');
      expect(mv.quantity).toBe(0);
      expect(mv.previousStock).toBe(mv.newStock);
      expect(mv.inventoryValueDeltaCents).toBe(mv.cogsValueDeltaCents);
    }

    const audits = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'inventory_lot.adjust_unit_cost'),
          eq(auditLogs.resourceId, lot.id)
        )
      )
      .all();
    expect(audits).toHaveLength(2);

    // Products, purchases, purchase_items, purchase_item_lots remain untouched
    const afterProduct = db.select().from(products).where(eq(products.id, productId)).get()!;
    const afterPurchaseItem = db
      .select()
      .from(purchaseItems)
      .where(eq(purchaseItems.purchaseId, purchase.id))
      .get()!;
    const afterPurchaseLot = db
      .select()
      .from(purchaseItemLots)
      .where(eq(purchaseItemLots.inventoryLotId, lot.id))
      .get()!;
    expect(afterProduct.cost).toBe(beforeProduct.cost);
    expect(afterProduct.initialCost).toBe(beforeProduct.initialCost);
    expect(afterPurchaseItem.costPerUnit).toBe(beforePurchaseItem.costPerUnit);
    expect(afterPurchaseItem.baseUnitCost).toBe(beforePurchaseItem.baseUnitCost);
    expect(afterPurchaseLot.unitCost).toBe(beforePurchaseLot.unitCost);

    // Shrinkage report excludes quantity = 0 negative-delta revaluation movements
    const shrinkage = computeProfitInventoryShrinkage(db, {
      tenantId,
      fromDate: '2020-01-01T00:00:00.000Z',
      toDate: '2099-01-01T00:00:00.000Z',
      commercialRevenue: 1000,
      commercialGrossProfit: 500,
    });
    expect(shrinkage.topProducts.find(p => p.productId === productId)).toBeUndefined();

    // Unchanged unit cost fails with LOT_UNIT_COST_UNCHANGED
    try {
      await appRouter.createCaller(fresh()).inventoryLots.adjustUntouchedUnitCost({
        lotId: lot.id,
        newUnitCost: 11,
        reason: 'Sin cambios reales',
      });
      expect.unreachable('Should reject unchanged unit cost');
    } catch (error) {
      expectErrorCode(error, 'LOT_UNIT_COST_UNCHANGED');
    }

    await assertTenantDbConsistency(db, tenantId);
  });

  it('keeps accounting consistency when voidPurchase or returnPurchase runs after a lot unit cost adjustment', async () => {
    const db = getDatabase();
    // 1. Adjust then voidPurchase
    const pVoid = await createLotProduct('Producto Ajuste Y Anulación', 10);
    const createdVoid = await createPurchaseWithLots({
      productId: pVoid,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-VOID-ADJ', quantity: 5 }] },
      ],
    });
    await appRouter.createCaller(fresh()).inventoryLots.adjustUntouchedUnitCost({
      lotId: createdVoid.lots[0]!.id,
      newUnitCost: 14,
      reason: 'Ajuste previo a anular compra',
    });
    await appRouter.createCaller(fresh()).purchases.void({
      id: createdVoid.purchase.id,
      reason: 'Anulación tras ajuste de costo',
    });
    const voidMovements = db
      .select()
      .from(inventoryMovements)
      .where(
        and(eq(inventoryMovements.tenantId, tenantId), eq(inventoryMovements.productId, pVoid))
      )
      .all();
    const netValueCents = voidMovements.reduce(
      (sum, mv) => sum + (mv.inventoryValueDeltaCents ?? 0),
      0
    );
    expect(netValueCents).toBe(0);

    // 2. Adjust then returnPurchase
    const pRet = await createLotProduct('Producto Ajuste Y Devolución', 10);
    const createdRet = await createPurchaseWithLots({
      productId: pRet,
      items: [
        { quantity: 4, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-RET-ADJ', quantity: 4 }] },
      ],
    });
    await appRouter.createCaller(fresh()).inventoryLots.adjustUntouchedUnitCost({
      lotId: createdRet.lots[0]!.id,
      newUnitCost: 15,
      reason: 'Ajuste previo a devolución',
    });
    const retDetail = await appRouter
      .createCaller(fresh())
      .purchases.getById({ id: createdRet.purchase.id });
    const retItemLot = db
      .select()
      .from(purchaseItemLots)
      .where(
        and(
          eq(purchaseItemLots.tenantId, tenantId),
          eq(purchaseItemLots.inventoryLotId, createdRet.lots[0]!.id)
        )
      )
      .get()!;
    await appRouter.createCaller(fresh()).purchases.returnPurchase({
      id: createdRet.purchase.id,
      reason: 'Devolución parcial',
      items: [
        {
          purchaseItemId: retDetail.items[0]!.id,
          quantity: 2,
          lotAllocations: [{ purchaseItemLotId: retItemLot.id, baseQuantity: 2 }],
        },
      ],
    });
    const remainingLot = db
      .select()
      .from(inventoryLots)
      .where(eq(inventoryLots.id, createdRet.lots[0]!.id))
      .get()!;
    expect(remainingLot.onHand).toBe(2);
    expect(remainingLot.carryingValueCents).toBe(3000);

    await assertTenantDbConsistency(db, tenantId);
  });

  it('blocks adjustments when originating purchase has ANY linked payable invoice (direct open, direct paid, consolidated)', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();

    async function assertPayableBlocked(lotId: string, movementId: string) {
      const resolved = await appRouter
        .createCaller(fresh())
        .inventory.resolveMovementSource({ movementId });
      expect(resolved.lots[0]).toMatchObject({
        id: lotId,
        blockedReason: 'payable_linked',
      });
      try {
        await appRouter.createCaller(fresh()).inventoryLots.adjustUntouchedUnitCost({
          lotId,
          newUnitCost: 25,
          reason: 'Intento sobre compra facturada',
        });
        expect.unreachable('Should reject payable-linked lot');
      } catch (error) {
        expectErrorCode(error, 'LOT_UNIT_COST_ADJUSTMENT_PAYABLE_LINKED');
      }
    }

    // 1 & 2. Direct invoice (open, then paid so outstanding === 0)
    const pDirect = await createLotProduct('Producto CxP Directa');
    const directPurchase = await createPurchaseWithLots({
      productId: pDirect,
      items: [
        { quantity: 5, costPerUnit: 20, lotReceipts: [{ lotNumber: 'L-CXP-DIR', quantity: 5 }] },
      ],
    });
    const directInvoice = await appRouter.createCaller(fresh()).providerPayables.createInvoice({
      providerId,
      purchaseId: directPurchase.purchase.id,
      documentNumber: `FAC-DIR-${nanoid(6)}`,
      issuedAt: now.slice(0, 10),
      dueAt: now.slice(0, 10),
      amount: 100,
    });
    await assertPayableBlocked(directPurchase.lots[0]!.id, directPurchase.movement.id);

    // Pay direct invoice in full
    await appRouter.createCaller(fresh()).providerPayables.recordPayment({
      providerId,
      amount: 100,
      method: 'transfer',
      paidAt: now.slice(0, 10),
      allocations: [{ invoiceId: directInvoice.id, amount: 100 }],
    });
    await assertPayableBlocked(directPurchase.lots[0]!.id, directPurchase.movement.id);

    // 3. Consolidated M:N invoice
    const pConsA = await createLotProduct('Producto CxP Consolidada A');
    const pConsB = await createLotProduct('Producto CxP Consolidada B');
    const consA = await createPurchaseWithLots({
      productId: pConsA,
      items: [
        { quantity: 2, costPerUnit: 30, lotReceipts: [{ lotNumber: 'L-CXP-CA', quantity: 2 }] },
      ],
    });
    const consB = await createPurchaseWithLots({
      productId: pConsB,
      items: [
        { quantity: 3, costPerUnit: 40, lotReceipts: [{ lotNumber: 'L-CXP-CB', quantity: 3 }] },
      ],
    });
    const consInvoiceId = nanoid();
    db.insert(providerPayableInvoices)
      .values({
        id: consInvoiceId,
        tenantId,
        providerId,
        siteId: primarySiteId,
        purchaseId: null,
        kind: 'invoice',
        documentNumber: `FAC-CONS-${nanoid(6)}`,
        issuedAt: now.slice(0, 10),
        dueAt: now.slice(0, 10),
        amount: 180,
        createdBy: userId,
        createdAt: now,
      })
      .run();
    db.insert(providerPayableInvoicePurchases)
      .values([
        {
          id: nanoid(),
          tenantId,
          invoiceId: consInvoiceId,
          purchaseId: consA.purchase.id,
          createdAt: now,
        },
        {
          id: nanoid(),
          tenantId,
          invoiceId: consInvoiceId,
          purchaseId: consB.purchase.id,
          createdAt: now,
        },
      ])
      .run();
    await assertPayableBlocked(consA.lots[0]!.id, consA.movement.id);
    await assertPayableBlocked(consB.lots[0]!.id, consB.movement.id);
  });

  it('rejects every non-untouched, active-count, pharmacy, blended, legacy, and voided-purchase lot state', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();

    async function expectRejected(lotId: string, expectedCode: string) {
      try {
        await appRouter.createCaller(fresh()).inventoryLots.adjustUntouchedUnitCost({
          lotId,
          newUnitCost: 99,
          reason: 'Intento que debe ser rechazado',
        });
        expect.unreachable(`Expected rejection with ${expectedCode}`);
      } catch (error) {
        expectErrorCode(error, expectedCode);
      }
    }

    // 1. Sold lot (sale_item_lots — also covers race where a sale happens before adjustment)
    const pSold = await createLotProduct('Lote Vendido');
    const soldPurchase = await createPurchaseWithLots({
      productId: pSold,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-SOLD', quantity: 5 }] },
      ],
    });
    await appRouter.createCaller(fresh()).sales.create({
      items: [{ productId: pSold, unitId: baseUnitId, quantity: 1, unitPrice: 30 }],
      paymentMethod: 'cash',
      amountReceived: 30,
    });
    await expectRejected(soldPurchase.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    // 2. Transferred lot (both source and destination)
    const pTransfer = await createLotProduct('Lote Transferido');
    const transferPurchase = await createPurchaseWithLots({
      productId: pTransfer,
      items: [{ quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-TRF', quantity: 5 }] }],
    });
    await appRouter.createCaller(fresh()).transfers.create({
      fromSiteId: primarySiteId,
      toSiteId: secondarySiteId,
      items: [
        {
          productId: pTransfer,
          quantity: 2,
          lotAllocations: [{ lotId: transferPurchase.lots[0]!.id, quantity: 2 }],
        },
      ],
    });
    const destLot = db
      .select()
      .from(inventoryLots)
      .where(
        and(
          eq(inventoryLots.tenantId, tenantId),
          eq(inventoryLots.siteId, secondarySiteId),
          eq(inventoryLots.productId, pTransfer)
        )
      )
      .get()!;
    await expectRejected(transferPurchase.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');
    await expectRejected(destLot.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    // 3. Purchase return lot
    const pReturn = await createLotProduct('Lote Devuelto Proveedor');
    const retPurchase = await createPurchaseWithLots({
      productId: pReturn,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-PRET', quantity: 5 }] },
      ],
    });
    const retDetail = await appRouter
      .createCaller(fresh())
      .purchases.getById({ id: retPurchase.purchase.id });
    const retPil = db
      .select()
      .from(purchaseItemLots)
      .where(
        and(
          eq(purchaseItemLots.tenantId, tenantId),
          eq(purchaseItemLots.inventoryLotId, retPurchase.lots[0]!.id)
        )
      )
      .get()!;
    await appRouter.createCaller(fresh()).purchases.returnPurchase({
      id: retPurchase.purchase.id,
      reason: 'Return 1 unit',
      items: [
        {
          purchaseItemId: retDetail.items[0]!.id,
          quantity: 1,
          lotAllocations: [{ purchaseItemLotId: retPil.id, baseQuantity: 1 }],
        },
      ],
    });
    await expectRejected(retPurchase.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    // 4. Transformation input & output lots
    const pTransIn = await createLotProduct('Lote Transformación In');
    const pTransOut = await createLotProduct('Lote Transformación Out');
    const transInP = await createPurchaseWithLots({
      productId: pTransIn,
      items: [{ quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-TIN', quantity: 5 }] }],
    });
    const transOutP = await createPurchaseWithLots({
      productId: pTransOut,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-TOUT', quantity: 5 }] },
      ],
    });
    const transId = nanoid();
    db.insert(inventoryTransformations)
      .values({
        id: transId,
        tenantId,
        siteId: primarySiteId,
        recipeNameSnapshot: 'Corte',
        kindSnapshot: 'cut',
        status: 'completed',
        totalInputCost: 10,
        totalOutputCost: 10,
        executedBy: userId,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(inventoryTransformationInputs)
      .values({
        id: nanoid(),
        tenantId,
        transformationId: transId,
        productId: pTransIn,
        lotId: transInP.lots[0]!.id,
        lotNumberSnapshot: 'L-TIN',
        sourceStatusSnapshot: 'active',
        baseQuantity: 1,
        unitCost: 10,
        totalCost: 10,
        createdAt: now,
      })
      .run();
    db.insert(inventoryTransformationOutputs)
      .values({
        id: nanoid(),
        tenantId,
        transformationId: transId,
        productId: pTransOut,
        lotId: transOutP.lots[0]!.id,
        lotNumberSnapshot: 'L-TOUT',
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
        createdAt: now,
      })
      .run();
    await expectRejected(transInP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');
    await expectRejected(transOutP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    // 5. Pharmacy: fractionation, FNE outflow, recall, destruction lot event
    const pPharmA = await createLotProduct('Farma Fracc A');
    const pPharmB = await createLotProduct('Farma Fracc B');
    const pharmA = await createPurchaseWithLots({
      productId: pPharmA,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-FR-A', quantity: 5 }] },
      ],
    });
    const pharmB = await createPurchaseWithLots({
      productId: pPharmB,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-FR-B', quantity: 5 }] },
      ],
    });
    db.insert(pharmacyLotFractionations)
      .values({
        id: nanoid(),
        tenantId,
        siteId: primarySiteId,
        sourceProductId: pPharmA,
        sourceLotId: pharmA.lots[0]!.id,
        targetProductId: pPharmB,
        targetLotId: pharmB.lots[0]!.id,
        sourceQuantity: 1,
        targetQuantity: 10,
        unitsPerSource: 10,
        sourceLotNumber: 'L-FR-A',
        targetLotNumber: 'L-FR-B',
        transferredValueCents: 1000,
        sourceMovementId: pharmA.movement.id,
        targetMovementId: pharmB.movement.id,
        reason: 'Fraccionamiento',
        actorId: userId,
        occurredAt: now,
        createdAt: now,
      })
      .run();
    await expectRejected(pharmA.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');
    await expectRejected(pharmB.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    const pFne = await createLotProduct('Farma FNE');
    const fneP = await createPurchaseWithLots({
      productId: pFne,
      items: [{ quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-FNE', quantity: 5 }] }],
    });
    db.insert(pharmacyFneLedger)
      .values({
        id: nanoid(),
        tenantId,
        siteId: primarySiteId,
        productId: pFne,
        lotId: fneP.lots[0]!.id,
        lotNumber: 'L-FNE',
        businessDate: now.slice(0, 10),
        movementType: 'dispensation',
        quantityDelta: -1,
        balanceAfter: 4,
        actorId: userId,
        occurredAt: now,
        createdAt: now,
      })
      .run();
    await expectRejected(fneP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    const pRecall = await createLotProduct('Farma Recall');
    const recallP = await createPurchaseWithLots({
      productId: pRecall,
      items: [{ quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-REC', quantity: 5 }] }],
    });
    const recallId = nanoid();
    db.insert(pharmacyRecalls)
      .values({
        id: recallId,
        tenantId,
        scopeType: 'lot',
        lotId: recallP.lots[0]!.id,
        reason: 'Alerta sanitaria',
        status: 'active',
        initiatedBy: userId,
        initiatedAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(pharmacyRecallLots)
      .values({
        recallId,
        lotId: recallP.lots[0]!.id,
        tenantId,
        previousStatus: 'active',
        createdAt: now,
      })
      .run();
    await expectRejected(recallP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED');

    const pEvent = await createLotProduct('Farma Evento Destrucción');
    const eventP = await createPurchaseWithLots({
      productId: pEvent,
      items: [{ quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-EVT', quantity: 5 }] }],
    });
    db.insert(inventoryLotEvents)
      .values({
        id: nanoid(),
        tenantId,
        siteId: primarySiteId,
        productId: pEvent,
        lotId: eventP.lots[0]!.id,
        eventType: 'destruction',
        previousStatus: 'active',
        nextStatus: 'active',
        quantitySnapshot: 5,
        reason: 'Destrucción parcial',
        actorId: userId,
        occurredAt: now,
        createdAt: now,
      })
      .run();
    await expectRejected(eventP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    // 6. Active physical count vs approved count with variance
    const pCountActive = await createLotProduct('Lote Conteo Activo');
    const countActiveP = await createPurchaseWithLots({
      productId: pCountActive,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-CNT-A', quantity: 5 }] },
      ],
    });
    const sessionAId = nanoid();
    const lineAId = nanoid();
    db.insert(inventoryCountSessions)
      .values({
        id: sessionAId,
        tenantId,
        siteId: primarySiteId,
        status: 'counting',
        createdBy: userId,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(inventoryCountLines)
      .values({
        id: lineAId,
        tenantId,
        sessionId: sessionAId,
        productId: pCountActive,
        unitId: baseUnitId,
        trackingMode: 'lots',
        expectedQuantity: 5,
        unitCostSnapshot: 10,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(inventoryCountIdentities)
      .values({
        id: nanoid(),
        tenantId,
        lineId: lineAId,
        kind: 'lots',
        sourceId: countActiveP.lots[0]!.id,
        code: 'L-CNT-A',
        expectedQuantity: 5,
        expectedStatus: 'active',
        expectedCustodyVersion: 0,
        unitCost: 10,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const activeCountResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: countActiveP.movement.id });
    expect(activeCountResolved.lots[0]?.blockedReason).toBe('active_count');
    await expectRejected(countActiveP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED');

    // Approved count with variance -> consumed
    db.update(inventoryCountSessions)
      .set({ status: 'approved', approvedBy: userId, approvedAt: now })
      .where(eq(inventoryCountSessions.id, sessionAId))
      .run();
    db.update(inventoryCountIdentities)
      .set({ countedQuantity: 4, appliedValueBeforeCents: 5000, appliedValueDeltaCents: -1000 })
      .where(eq(inventoryCountIdentities.lineId, lineAId))
      .run();
    await expectRejected(countActiveP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED');

    // 7. Blended lot (two receipts into same lotNumber)
    const pBlended = await createLotProduct('Lote Mezclado');
    const blend1 = await createPurchaseWithLots({
      productId: pBlended,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-BLEND', quantity: 5 }] },
      ],
    });
    await createPurchaseWithLots({
      productId: pBlended,
      items: [
        { quantity: 5, costPerUnit: 12, lotReceipts: [{ lotNumber: 'L-BLEND', quantity: 5 }] },
      ],
    });
    const blendedResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: blend1.movement.id });
    expect(blendedResolved.lots[0]?.blockedReason).toBe('blended_lot');
    await expectRejected(blend1.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED');

    // 8. Legacy lot with carryingValueCents === null
    const pLegacy = await createLotProduct('Lote Legacy');
    const legacyP = await createPurchaseWithLots({
      productId: pLegacy,
      items: [{ quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-LEG', quantity: 5 }] }],
    });
    db.update(inventoryLots)
      .set({ carryingValueCents: null, valuationQuantity: null })
      .where(eq(inventoryLots.id, legacyP.lots[0]!.id))
      .run();
    const legacyResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: legacyP.movement.id });
    expect(legacyResolved.lots[0]?.blockedReason).toBe('legacy_valuation_unadopted');
    await expectRejected(legacyP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED');

    // 9. Legacy purchase_item_lots with totalCostCents === null
    const pLegacyPil = await createLotProduct('Lote Legacy PIL');
    const legacyPilP = await createPurchaseWithLots({
      productId: pLegacyPil,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-LEG-PIL', quantity: 5 }] },
      ],
    });
    db.update(purchaseItemLots)
      .set({ totalCostCents: null })
      .where(eq(purchaseItemLots.inventoryLotId, legacyPilP.lots[0]!.id))
      .run();
    const legacyPilResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: legacyPilP.movement.id });
    expect(legacyPilResolved.lots[0]?.blockedReason).toBe('legacy_valuation_unadopted');
    await expectRejected(legacyPilP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED');

    // 10. Voided purchase
    const pVoided = await createLotProduct('Lote Compra Anulada');
    const voidedP = await createPurchaseWithLots({
      productId: pVoided,
      items: [
        { quantity: 5, costPerUnit: 10, lotReceipts: [{ lotNumber: 'L-VOID', quantity: 5 }] },
      ],
    });
    await appRouter.createCaller(fresh()).purchases.void({
      id: voidedP.purchase.id,
      reason: 'Compra anulada',
    });
    const voidedResolved = await appRouter
      .createCaller(fresh())
      .inventory.resolveMovementSource({ movementId: voidedP.movement.id });
    expect(voidedResolved.lots[0]?.blockedReason).toBe('voided_purchase');
    await expectRejected(voidedP.lots[0]!.id, 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED');

    // 11. Paired site isolation on adjustUntouchedUnitCost via RECORD_SITE_GUARDS
    const pSiteB = await createLotProduct('Lote Sede B');
    const siteBLot = await appRouter
      .createCaller(fresh({ siteId: secondarySiteId }))
      .inventoryLots.receive({
        siteId: secondarySiteId,
        productId: pSiteB,
        lotNumber: 'L-SITE-B',
        quantity: 5,
        unitCost: 10,
      });
    const pairedCtx = await makePairedContext({
      siteIdHeader: primarySiteId,
      deviceIdHeader: pairedSiteADeviceId,
      envelope: {
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      },
    });
    await expect(
      appRouter.createCaller(pairedCtx).inventoryLots.adjustUntouchedUnitCost({
        lotId: siteBLot.lotId,
        newUnitCost: 15,
        reason: 'Intento desde otra sede emparejada',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
  });
});
