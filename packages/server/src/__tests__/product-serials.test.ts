/** serialized-unit receipt, checkout and reversal lifecycle. */
import { randomUUID } from 'node:crypto';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { completeSale } from '../application/sales/completeSale.js';
import { discardDraft } from '../application/sales/discardDraft.js';
import { returnSale } from '../application/sales/returnSale.js';
import type { CompleteSaleContext } from '../application/sales/types.js';
import { voidSale } from '../application/sales/voidSale.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  companies,
  devices,
  idempotencyKeys,
  inventoryBalances,
  inventoryMovements,
  productSerials,
  products,
  providers,
  saleItemSerials,
  sales,
  sequentials,
  sites,
  syncOutbox,
  tenants,
  units,
  users,
} from '../db/schema.js';
import { createServer, type PuntovivoServer } from '../index.js';
import {
  applyInventoryBalanceDelta,
  getProductStockTotal,
} from '../services/inventory-balances.js';
import { productInventoryValueAt } from '../services/inventory-balances/derive.js';
import { receiveProductSerialUnits } from '../services/product-serials.js';
import { computeProfitInventoryShrinkage } from '../services/reports/profit-shrinkage.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { appRouter } from '../trpc/router.js';
import { TRANSACTIONAL_COMPLETION_REQUIRED_KINDS } from '../trpc/middleware/commandEnvelope.js';
import { hashCommandRequest } from '../services/idempotency/keyHasher.js';
import { freshCriticalContext, makeFreshContextFactory } from './utils/criticalCommandFixture.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let userEmail: string;
let deviceId: string;
let siteId: string;
let baseUnitId: string;
let boxUnitId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;

function buildSaleContext(): CompleteSaleContext {
  return {
    db: getDatabase(),
    tenantId,
    siteId,
    user: { id: userId, role: 'admin' },
    envelope: null,
    deviceId: null,
    log: undefined,
  };
}

function caller() {
  return appRouter.createCaller(fresh());
}

async function createTrackedProduct(label: string) {
  return caller().products.create({
    name: `Serialized ${label}`,
    sku: `SER-${label}-${nanoid(6)}`,
    cost: 40,
    initialCost: 40,
    price: 100,
    price2: 100,
    price3: 100,
    tracksSerials: true,
    unitAssignments: [{ unitId: baseUnitId, equivalence: 1, price: 100, isBase: true }],
  });
}

async function receiveSerials(productId: string, serialNumbers: string[], unitCost = 40) {
  return caller().productSerials.receive({
    siteId,
    productId,
    serialNumbers,
    unitCost,
    warrantyExpiresAt: '2028-12-31',
    notes: ' test receipt',
  });
}

async function createFreshSale(input: {
  productId: string;
  serialIds: string[];
  status?: 'draft' | 'completed';
}) {
  const status = input.status ?? 'completed';
  return completeSale(buildSaleContext(), {
    mode: 'fresh',
    customerId: null,
    items: [
      {
        productId: input.productId,
        unitId: baseUnitId,
        quantity: input.serialIds.length,
        unitPrice: 100,
        discount: 0,
        serialIds: input.serialIds,
      },
    ],
    paymentMethod: 'cash',
    paymentStatus: status === 'draft' ? 'pending' : 'paid',
    status,
    amountReceived: status === 'draft' ? 0 : input.serialIds.length * 100,
    discountAmount: 0,
  });
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const seededUser = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
  if (!seededUser) throw new Error('Expected seeded admin user');
  tenantId = seededUser.tenantId;
  userId = seededUser.id;
  userEmail = seededUser.email;

  const seededSite = await db
    .select()
    .from(sites)
    .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
    .get();
  if (!seededSite) throw new Error('Expected seeded site');
  siteId = seededSite.id;

  const seededUnits = await db.select().from(units).where(eq(units.tenantId, tenantId)).all();
  const baseUnit = seededUnits.find(unit => unit.abbreviation === 'UND');
  const boxUnit = seededUnits.find(unit => unit.abbreviation === 'CJ');
  if (!baseUnit || !boxUnit) throw new Error('Expected seeded units');
  baseUnitId = baseUnit.id;
  boxUnitId = boxUnit.id;

  const registration = await registerDeviceService(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'product-serials.test',
  });
  deviceId = registration.deviceId;
  fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId,
    email: seededUser.email,
    siteId,
    deviceId: registration.deviceId,
    defaultRole: 'admin',
  });

  await caller().cashSessions.open({
    registerName: 'Serialized inventory register',
    openingFloat: 500,
    denominations: [{ value: 100, count: 5 }],
  });
});

afterAll(async () => {
  await server.close();
});

describe('serialized catalog presence', () => {
  it('reports whether the tenant has any serialized product, for every role', async () => {
    const cashier = appRouter.createCaller(fresh({ role: 'cashier' }));
    expect(await cashier.productSerials.hasTrackedProducts()).toEqual({
      hasTrackedProducts: false,
    });
    await createTrackedProduct('presence');
    expect(await cashier.productSerials.hasTrackedProducts()).toEqual({
      hasTrackedProducts: true,
    });
  });
});

describe('serialized product policy', () => {
  it('requires zero stock, exclusive tracking and one-base-unit equivalences', async () => {
    await expect(
      caller().products.create({
        name: 'Serialized stocked product',
        sku: `SER-STOCK-${nanoid(6)}`,
        stock: 1,
        tracksSerials: true,
        unitAssignments: [{ unitId: baseUnitId, equivalence: 1, price: 100, isBase: true }],
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_TRACKING_REQUIRES_ZERO_STOCK' },
    });

    await expect(
      caller().products.create({
        name: 'Serialized lot product',
        sku: `SER-LOT-${nanoid(6)}`,
        tracksLots: true,
        tracksSerials: true,
        unitAssignments: [{ unitId: baseUnitId, equivalence: 1, price: 100, isBase: true }],
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_TRACKING_CONFLICT' },
    });

    await expect(
      caller().products.create({
        name: 'Serialized pack product',
        sku: `SER-PACK-${nanoid(6)}`,
        tracksSerials: true,
        unitAssignments: [
          { unitId: baseUnitId, equivalence: 1, price: 100, isBase: true },
          { unitId: boxUnitId, equivalence: 2, price: 200, isBase: false },
        ],
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_UNIT_EQUIVALENCE_REQUIRED' },
    });

    const tracked = await createTrackedProduct('matrix-parent');
    await expect(
      caller().products.createVariantMatrix({
        parentProductId: tracked.id,
        axes: [{ name: 'Color', values: ['Blue', 'Red'] }],
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_VARIANT_PARENT_UNSUPPORTED' },
    });
  });
});

describe('serialized inventory receipt', () => {
  it('normalizes identity, updates balance atomically and rejects aggregate writes', async () => {
    const product = await createTrackedProduct('receipt');
    const receipt = await receiveSerials(product.id, [' sn-a ', 'ＳＮ－Ｂ'], 40.005);

    expect(receipt.count).toBe(2);
    expect(receipt.items.map(item => item.serialNumber)).toEqual(['SN-A', 'SN-B']);
    expect(receipt.items.map(item => item.unitCost)).toEqual([40.01, 40.01]);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(2);

    const serialOutboxRows = await getDatabase()
      .select({ entityId: syncOutbox.entityId })
      .from(syncOutbox)
      .where(eq(syncOutbox.entityType, 'product_serials'))
      .all();
    expect(serialOutboxRows.map(row => row.entityId)).toEqual(
      expect.arrayContaining(receipt.items.map(item => item.id))
    );

    await expect(receiveSerials(product.id, ['SN-A'])).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_DUPLICATE' },
    });
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(2);

    await expect(
      caller().products.update({
        id: product.id,
        version: product.version,
        tracksSerials: false,
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_TRACKING_HAS_SERIALS' },
    });

    expect(() =>
      applyInventoryBalanceDelta(getDatabase(), {
        tenantId,
        siteId,
        productId: product.id,
        delta: 1,
      })
    ).toThrowError(
      expect.objectContaining({
        cause: expect.objectContaining({ errorCode: 'PRODUCT_SERIAL_TRACKING_STOCK_MANAGED' }),
      })
    );
  });

  it('limits serial receipts to managers and administrators', async () => {
    const product = await createTrackedProduct('role-guard');
    const cashier = appRouter.createCaller(fresh({ role: 'cashier' }));

    await expect(
      cashier.productSerials.receive({
        siteId,
        productId: product.id,
        serialNumbers: ['ROLE-GUARD-1'],
        unitCost: 40,
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(0);
  });

  it('hides serial purchase cost from roles without cost visibility', async () => {
    const product = await createTrackedProduct('cost-redaction');
    await receiveSerials(product.id, ['COST-REDACT-1'], 40);
    const listInput = { siteId, productId: product.id, sellableOnly: true };

    const cashierList = await appRouter
      .createCaller(fresh({ role: 'cashier' }))
      .productSerials.list(listInput);
    expect(cashierList.items.map(item => item.unitCost)).toEqual([null]);

    const adminList = await caller().productSerials.list(listInput);
    expect(adminList.items.map(item => item.unitCost)).toEqual([40]);
  });

  it('uses product-scoped serial identity and rejects a serial selected from another product', async () => {
    const first = await createTrackedProduct('identity-a');
    const second = await createTrackedProduct('identity-b');
    const firstReceipt = await receiveSerials(first.id, ['SHARED-SERIAL']);
    const secondReceipt = await receiveSerials(second.id, ['SHARED-SERIAL']);

    const lookup = await caller().productSerials.lookup({ serialNumber: 'shared-serial' });
    expect(lookup.items.map(item => item.productId).sort()).toEqual([first.id, second.id].sort());

    await expect(
      createFreshSale({
        productId: first.id,
        serialIds: [secondReceipt.items[0]!.id],
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_UNAVAILABLE' },
    });
    expect(getProductStockTotal(getDatabase(), tenantId, first.id)).toBe(1);
    expect(firstReceipt.items[0]!.status).toBe('in_stock');
  });

  it('keeps serial lookup and site-scoped availability isolated by tenant', async () => {
    const localProduct = await createTrackedProduct('tenant-isolation');
    await receiveSerials(localProduct.id, ['TENANT-SERIAL']);

    const db = getDatabase();
    const now = new Date().toISOString();
    const foreignTenantId = nanoid();
    const foreignCompanyId = nanoid();
    const foreignSiteId = nanoid();
    const foreignProductId = nanoid();
    await db.insert(tenants).values({
      id: foreignTenantId,
      name: 'Serialized Foreign Tenant',
      slug: `serial-foreign-${nanoid(6).toLowerCase()}`,
      settings: {},
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(companies).values({
      id: foreignCompanyId,
      tenantId: foreignTenantId,
      name: 'Serialized Foreign Company',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(sites).values({
      id: foreignSiteId,
      tenantId: foreignTenantId,
      companyId: foreignCompanyId,
      name: 'Serialized Foreign Site',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(products).values({
      id: foreignProductId,
      tenantId: foreignTenantId,
      name: 'Serialized Foreign Product',
      sku: 'SERIAL-FOREIGN',
      price: 100,
      cost: 40,
      tracksSerials: true,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(productSerials).values({
      id: nanoid(),
      tenantId: foreignTenantId,
      currentSiteId: foreignSiteId,
      productId: foreignProductId,
      serialNumber: 'TENANT-SERIAL',
      unitCost: 40,
      createdAt: now,
      updatedAt: now,
    });

    const lookup = await caller().productSerials.lookup({ serialNumber: 'tenant-serial' });
    expect(lookup.items).toHaveLength(1);
    expect(lookup.items[0]!.productId).toBe(localProduct.id);
    await expect(
      caller().productSerials.list({
        siteId: foreignSiteId,
        productId: foreignProductId,
        sellableOnly: true,
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'AUTHORITY_SITE_NOT_FOUND' },
    });
  });

  it('rejects receiving serials into a deactivated site', async () => {
    const product = await createTrackedProduct('inactive-site');
    const db = getDatabase();
    await db.update(sites).set({ isActive: false }).where(eq(sites.id, siteId)).run();
    try {
      await expect(receiveSerials(product.id, ['INACTIVE-SITE-SERIAL'])).rejects.toMatchObject({
        cause: { errorCode: 'AUTHORITY_SITE_NOT_FOUND' },
      });
    } finally {
      await db.update(sites).set({ isActive: true }).where(eq(sites.id, siteId)).run();
    }
  });
});

describe('serialized sale lifecycle', () => {
  it('sells, returns and resells one physical unit without losing history', async () => {
    const product = await createTrackedProduct('resale');
    const receipt = await receiveSerials(product.id, ['RESALE-A', 'RESALE-B']);
    const serialId = receipt.items[0]!.id;

    const firstSale = await createFreshSale({ productId: product.id, serialIds: [serialId] });
    const firstSaleId = (firstSale.sale as { id: string }).id;
    expect(
      (firstSale.sale as { items: Array<{ serialNumbers: string[] }> }).items[0]!.serialNumbers
    ).toEqual(['RESALE-A']);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(1);

    await returnSale(buildSaleContext(), { id: firstSaleId, reason: 'Customer return' });
    const returned = await getDatabase()
      .select()
      .from(productSerials)
      .where(eq(productSerials.id, serialId))
      .get();
    expect(returned).toMatchObject({ status: 'returned', saleItemId: null });
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(2);

    const returnedLookup = await caller().productSerials.lookup({ serialNumber: 'resale-a' });
    expect(returnedLookup.items[0]!.history).toHaveLength(1);
    expect(returnedLookup.items[0]!.history[0]!.saleId).toBe(firstSaleId);

    const secondSale = await createFreshSale({ productId: product.id, serialIds: [serialId] });
    const secondSaleId = (secondSale.sale as { id: string }).id;
    expect(secondSaleId).not.toBe(firstSaleId);
    const history = await getDatabase()
      .select()
      .from(saleItemSerials)
      .where(eq(saleItemSerials.productSerialId, serialId))
      .all();
    expect(history).toHaveLength(2);
    const historyOutboxRows = await getDatabase()
      .select({ entityId: syncOutbox.entityId })
      .from(syncOutbox)
      .where(eq(syncOutbox.entityType, 'sale_item_serials'))
      .all();
    expect(historyOutboxRows.map(row => row.entityId)).toEqual(
      expect.arrayContaining(history.map(row => row.id))
    );
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(1);
  });

  it('moves draft reservations through completion, discard and void atomically', async () => {
    const product = await createTrackedProduct('draft');
    const receipt = await receiveSerials(product.id, ['DRAFT-A', 'DRAFT-B']);
    const [firstSerial, secondSerial] = receipt.items;

    const draft = await createFreshSale({
      productId: product.id,
      serialIds: [firstSerial!.id],
      status: 'draft',
    });
    const draftId = (draft.sale as { id: string }).id;
    expect(
      await getDatabase()
        .select({ status: productSerials.status })
        .from(productSerials)
        .where(eq(productSerials.id, firstSerial!.id))
        .get()
    ).toMatchObject({ status: 'reserved' });

    await completeSale(buildSaleContext(), {
      mode: 'fromDraft',
      saleId: draftId,
      payments: [{ method: 'cash', amount: 100, reference: null }],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
    });
    expect(
      await getDatabase()
        .select({ status: productSerials.status })
        .from(productSerials)
        .where(eq(productSerials.id, firstSerial!.id))
        .get()
    ).toMatchObject({ status: 'sold' });

    const discardedDraft = await createFreshSale({
      productId: product.id,
      serialIds: [secondSerial!.id],
      status: 'draft',
    });
    const discardedDraftId = (discardedDraft.sale as { id: string }).id;
    await discardDraft(buildSaleContext(), { saleId: discardedDraftId });
    expect(
      await getDatabase()
        .select({ status: productSerials.status, saleItemId: productSerials.saleItemId })
        .from(productSerials)
        .where(eq(productSerials.id, secondSerial!.id))
        .get()
    ).toMatchObject({ status: 'in_stock', saleItemId: null });

    await voidSale(buildSaleContext(), { id: draftId, reason: 'Void completed draft' });
    const finalRows = await getDatabase()
      .select({ status: productSerials.status, saleItemId: productSerials.saleItemId })
      .from(productSerials)
      .where(eq(productSerials.productId, product.id))
      .all();
    expect(finalRows).toHaveLength(2);
    expect(finalRows.every(row => row.status === 'in_stock' && row.saleItemId === null)).toBe(true);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(2);
  });

  it('fails closed when draft provenance no longer matches the registry state', async () => {
    const product = await createTrackedProduct('drift');
    const receipt = await receiveSerials(product.id, ['DRIFT-A']);
    const draft = await createFreshSale({
      productId: product.id,
      serialIds: [receipt.items[0]!.id],
      status: 'draft',
    });
    const draftId = (draft.sale as { id: string }).id;

    getDatabase()
      .update(productSerials)
      .set({ status: 'defective' })
      .where(eq(productSerials.id, receipt.items[0]!.id))
      .run();

    await expect(
      completeSale(buildSaleContext(), {
        mode: 'fromDraft',
        saleId: draftId,
        payments: [{ method: 'cash', amount: 100, reference: null }],
        paymentMethod: 'cash',
        paymentStatus: 'paid',
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_UNAVAILABLE' },
    });
    expect(
      await getDatabase()
        .select({ status: sales.status })
        .from(sales)
        .where(eq(sales.id, draftId))
        .get()
    ).toMatchObject({ status: 'draft' });

    const missingHistoryProduct = await createTrackedProduct('missing-history');
    const missingHistoryReceipt = await receiveSerials(missingHistoryProduct.id, [
      'MISSING-HISTORY-A',
    ]);
    const missingHistoryDraft = await createFreshSale({
      productId: missingHistoryProduct.id,
      serialIds: [missingHistoryReceipt.items[0]!.id],
      status: 'draft',
    });
    const missingHistoryDraftId = (missingHistoryDraft.sale as { id: string }).id;
    getDatabase()
      .delete(saleItemSerials)
      .where(eq(saleItemSerials.productSerialId, missingHistoryReceipt.items[0]!.id))
      .run();

    await expect(
      completeSale(buildSaleContext(), {
        mode: 'fromDraft',
        saleId: missingHistoryDraftId,
        payments: [{ method: 'cash', amount: 100, reference: null }],
        paymentMethod: 'cash',
        paymentStatus: 'paid',
      })
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_UNAVAILABLE' },
    });
    expect(
      await getDatabase()
        .select({ status: sales.status })
        .from(sales)
        .where(eq(sales.id, missingHistoryDraftId))
        .get()
    ).toMatchObject({ status: 'draft' });
  });
});

describe('reactivación de series devueltas al proveedor y marcación como defectuosas', () => {
  async function createProviderAndSecondSite() {
    const db = getDatabase();
    const now = new Date().toISOString();
    const providerId = nanoid();
    db.insert(providers)
      .values({
        id: providerId,
        tenantId,
        name: `Proveedor ${nanoid(4)}`,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const company = db.select().from(companies).where(eq(companies.tenantId, tenantId)).get()!;
    const secondSiteId = nanoid();
    db.insert(sites)
      .values({
        id: secondSiteId,
        tenantId,
        companyId: company.id,
        name: `Sucursal Dos ${nanoid(4)}`,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const suffix = nanoid(4).toUpperCase();
    db.insert(sequentials)
      .values([
        {
          id: nanoid(),
          tenantId,
          siteId: secondSiteId,
          documentType: 'purchase',
          prefix: `CMP-${suffix}-`,
          currentValue: 0,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: nanoid(),
          tenantId,
          siteId: secondSiteId,
          documentType: 'order',
          prefix: `ORD-${suffix}-`,
          currentValue: 0,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();
    return { providerId, secondSiteId };
  }

  it('reactiva una serie tras anular una compra en otra sede y costo, preservando ambas compras', async () => {
    const { providerId, secondSiteId } = await createProviderAndSecondSite();
    const product = await createTrackedProduct('reactiva-anulacion');
    const firstPurchase = await caller().purchases.create({
      providerId,
      items: [
        {
          productId: product.id,
          unitId: baseUnitId,
          quantity: 1,
          costPerUnit: 80,
          serialNumbers: ['Equipo-Anul-1'],
        },
      ],
    });
    const originalSerial = getDatabase()
      .select()
      .from(productSerials)
      .where(eq(productSerials.productId, product.id))
      .get()!;
    expect(originalSerial.status).toBe('in_stock');

    await caller().purchases.void({ id: firstPurchase.id, reason: 'Error de costo inicial' });
    const afterVoid = getDatabase()
      .select()
      .from(productSerials)
      .where(eq(productSerials.id, originalSerial.id))
      .get()!;
    expect(afterVoid.status).toBe('returned_to_supplier');
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(0);

    // Re-compra en otra sede mezclando serie reactivada y serie nueva con costo impar
    const secondSiteCaller = appRouter.createCaller(fresh({ siteId: secondSiteId }));
    const secondPurchase = await secondSiteCaller.purchases.create({
      providerId,
      items: [
        {
          productId: product.id,
          unitId: baseUnitId,
          quantity: 2,
          costPerUnit: 50.005,
          serialNumbers: ['equipo-anul-1', 'Equipo-Anul-2'],
        },
      ],
    });

    const reactivated = getDatabase()
      .select()
      .from(productSerials)
      .where(eq(productSerials.id, originalSerial.id))
      .get()!;
    expect(reactivated.id).toBe(originalSerial.id);
    expect(reactivated.status).toBe('in_stock');
    expect(reactivated.currentSiteId).toBe(secondSiteId);
    expect(reactivated.sourcePurchaseItemId).toBe(secondPurchase.items[0]!.id);
    expect(reactivated.custodyVersion).toBeGreaterThan(afterVoid.custodyVersion);
    expect(reactivated.syncVersion).toBeGreaterThan(afterVoid.syncVersion ?? 0);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(2);
    expect(
      getDatabase()
        .select({ value: productInventoryValueAt(secondSiteId) })
        .from(products)
        .where(eq(products.id, product.id))
        .get()!.value
    ).toBe(100.02);
    expect(
      getDatabase()
        .select({ value: productInventoryValueAt(siteId) })
        .from(products)
        .where(eq(products.id, product.id))
        .get()!.value
    ).toBe(0);

    // Distribución de centavos sobrantes con totalCost impar en lote mixto reactivada + nueva
    const remProduct = await createTrackedProduct('reactiva-centavos');
    const remFirst = await caller().purchases.create({
      providerId,
      items: [
        {
          productId: remProduct.id,
          unitId: baseUnitId,
          quantity: 1,
          costPerUnit: 40,
          serialNumbers: ['Centavo-Uno'],
        },
      ],
    });
    await caller().purchases.void({ id: remFirst.id, reason: 'Corrección de costo' });
    const remRows = receiveProductSerialUnits(getDatabase(), {
      tenantId,
      siteId: secondSiteId,
      productId: remProduct.id,
      serialNumbers: ['Centavo-Uno', 'Centavo-Dos'],
      unitCost: 50,
      totalCost: 100.01,
      warrantyExpiresAt: null,
      notes: 'Lote con centavo residual',
      actorId: userId,
      now: new Date().toISOString(),
    });
    expect(remRows.map(r => r.unitCost)).toEqual([50.01, 50]);

    const lookup = await caller().productSerials.lookup({ serialNumber: 'Equipo-Anul-1' });
    const events =
      (lookup.items[0] as { events?: Array<{ eventType: string; purchaseNumber: string | null }> })
        .events ?? [];
    expect(events.map(e => e.eventType)).toEqual([
      'received',
      'returned_to_supplier',
      'reactivated',
    ]);
    expect(events[0]?.purchaseNumber).toBe(firstPurchase.purchaseNumber);
    expect(events[2]?.purchaseNumber).toBe(secondPurchase.purchaseNumber);
  });

  it('reactiva series tras devolución al proveedor por compra, orden y entrada directa preservando historial', async () => {
    const { providerId, secondSiteId } = await createProviderAndSecondSite();
    const product = await createTrackedProduct('reactiva-devolucion');
    const firstPurchase = await caller().purchases.create({
      providerId,
      items: [
        {
          productId: product.id,
          unitId: baseUnitId,
          quantity: 3,
          costPerUnit: 60,
          serialNumbers: ['Unidad-Dev-1', 'Unidad-Dev-2', 'Unidad-Dev-3'],
        },
      ],
    });
    const serialRows = getDatabase()
      .select()
      .from(productSerials)
      .where(eq(productSerials.productId, product.id))
      .all();
    const s1 = serialRows.find(s => s.serialNumber === 'UNIDAD-DEV-1')!;
    const s2 = serialRows.find(s => s.serialNumber === 'UNIDAD-DEV-2')!;
    const s3 = serialRows.find(s => s.serialNumber === 'UNIDAD-DEV-3')!;

    await caller().purchases.returnPurchase({
      id: firstPurchase.id,
      items: [
        {
          purchaseItemId: firstPurchase.items[0]!.id,
          quantity: 2,
          serialIds: [s1.id, s2.id],
        },
      ],
      reason: 'Cambio en garantía de proveedor',
    });

    // Reactivación 1: mediante orden de compra en otra sede
    const secondSiteCaller = appRouter.createCaller(fresh({ siteId: secondSiteId }));
    const order = await secondSiteCaller.orders.create({
      providerId,
      items: [{ productId: product.id, unitId: baseUnitId, quantity: 1, costPerUnit: 75 }],
    });
    const orderPurchase = await secondSiteCaller.purchases.createFromOrder({
      orderId: order.id,
      items: [
        {
          orderItemId: order.items[0]!.id,
          quantity: 1,
          serialNumbers: ['Unidad-Dev-1'],
        },
      ],
    });
    expect(orderPurchase.items[0]!.serials).toHaveLength(1);

    // Reactivación 2: mediante entrada directa limpia sourcePurchaseItemId
    await caller().productSerials.receive({
      siteId,
      productId: product.id,
      serialNumbers: ['Unidad-Dev-2'],
      unitCost: 70,
      notes: 'Reingreso directo',
    });
    const directReactivated = getDatabase()
      .select()
      .from(productSerials)
      .where(eq(productSerials.id, s2.id))
      .get()!;
    expect(directReactivated.sourcePurchaseItemId).toBeNull();
    expect(directReactivated.status).toBe('in_stock');

    // La compra original conserva las 3 series en historial, s1 y s2 como returned_to_supplier
    // en su sede original, y returnableQuantity = 1 (solo s3)
    const originalRead = await caller().purchases.getById({ id: firstPurchase.id });
    const item = originalRead.items[0]!;
    expect(item.returnableQuantity).toBe(1);
    expect(item.serials).toHaveLength(3);
    const readS1 = item.serials.find(s => s.id === s1.id)!;
    const readS2 = item.serials.find(s => s.id === s2.id)!;
    const readS3 = item.serials.find(s => s.id === s3.id)!;
    expect(readS1).toMatchObject({ status: 'returned_to_supplier', currentSiteId: siteId });
    expect(readS2).toMatchObject({ status: 'returned_to_supplier', currentSiteId: siteId });
    expect(readS3).toMatchObject({ status: 'in_stock', currentSiteId: siteId });

    // No se puede devolver una serie reactivada contra la compra anterior
    await expect(
      caller().purchases.returnPurchase({
        id: firstPurchase.id,
        items: [
          {
            purchaseItemId: firstPurchase.items[0]!.id,
            quantity: 1,
            serialIds: [s1.id],
          },
        ],
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'PRODUCT_SERIAL_UNAVAILABLE' } });
  });

  it('rechaza cualquier estado distinto de returned_to_supplier con serie y estado en detalles y revierte lotes mixtos', async () => {
    const product = await createTrackedProduct('conflictos-estado');
    const statuses = [
      'in_stock',
      'in_transit',
      'reserved',
      'sold',
      'returned',
      'defective',
      'missing',
    ] as const;
    const received = await receiveSerials(
      product.id,
      statuses.map((_s, idx) => `Conflicto-${idx + 1}`),
      35
    );
    for (let idx = 0; idx < statuses.length; idx++) {
      const targetStatus = statuses[idx]!;
      if (targetStatus !== 'in_stock') {
        getDatabase()
          .update(productSerials)
          .set({ status: targetStatus })
          .where(eq(productSerials.id, received.items[idx]!.id))
          .run();
      }
      await expect(receiveSerials(product.id, [`Conflicto-${idx + 1}`], 40)).rejects.toMatchObject({
        cause: {
          errorCode: 'PRODUCT_SERIAL_DUPLICATE',
          details: {
            serialNumbers: [`CONFLICTO-${idx + 1}`],
            conflicts: [{ serialNumber: `CONFLICTO-${idx + 1}`, status: targetStatus }],
          },
        },
        message: expect.stringContaining(`CONFLICTO-${idx + 1} (${targetStatus})`),
      });
    }

    // Lote mixto: una serie reactivable + una serie en stock revierte todo
    const returnedUnit = await receiveSerials(product.id, ['Mixta-Devuelta'], 30);
    getDatabase()
      .update(productSerials)
      .set({ status: 'returned_to_supplier' })
      .where(eq(productSerials.id, returnedUnit.items[0]!.id))
      .run();
    const stockBefore = getProductStockTotal(getDatabase(), tenantId, product.id);
    await expect(
      receiveSerials(product.id, ['Mixta-Devuelta', 'Conflicto-1'], 50)
    ).rejects.toMatchObject({
      cause: { errorCode: 'PRODUCT_SERIAL_DUPLICATE' },
    });
    expect(
      getDatabase()
        .select({ status: productSerials.status })
        .from(productSerials)
        .where(eq(productSerials.id, returnedUnit.items[0]!.id))
        .get()
    ).toEqual({ status: 'returned_to_supplier' });
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(stockBefore);
  });

  it('marca unidades in_stock y returned como defectuosas, rebaja stock y valor, registra merma damage y audita', async () => {
    const { secondSiteId } = await createProviderAndSecondSite();
    const product = await createTrackedProduct('defectuosas-flujo');
    const firstBatch = await receiveSerials(
      product.id,
      ['Defecto-Uno', 'Defecto-Dos', 'Defecto-Sano'],
      45
    );
    const secondSiteCaller = appRouter.createCaller(fresh({ siteId: secondSiteId }));
    await secondSiteCaller.productSerials.receive({
      siteId: secondSiteId,
      productId: product.id,
      serialNumbers: ['Defecto-Sede-Dos'],
      unitCost: 45,
      notes: 'Stock en segunda sede',
    });
    // Unidad de costo cero para validar que no produce -0
    const zeroCostUnit = await receiveSerials(product.id, ['Defecto-Costo-Cero'], 0);
    // Vender y devolver una unidad para probar estado returned -> defective
    const sale = await createFreshSale({
      productId: product.id,
      serialIds: [firstBatch.items[1]!.id],
      status: 'completed',
    });
    const saleId = (sale.sale as { id: string }).id;
    await returnSale(buildSaleContext(), {
      id: saleId,
      reason: 'Cliente reporta falla de fábrica',
    });

    // Total de stock en tenant: 5 (4 en siteId, 1 en secondSiteId)
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(5);
    const beforeValue = getDatabase()
      .select({ value: productInventoryValueAt(siteId) })
      .from(products)
      .where(eq(products.id, product.id))
      .get()!.value;
    expect(beforeValue).toBe(135);

    // Marcar in_stock como defectuosa
    const marked = await caller().productSerials.markDefective({
      serialId: firstBatch.items[0]!.id,
      reason: 'Pantalla fracturada en bodega',
    });
    expect(marked.status).toBe('defective');

    const siteBalance = getDatabase()
      .select({ onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, product.id)
        )
      )
      .get()!;
    expect(siteBalance.onHand).toBe(3);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(4);
    expect(
      getDatabase()
        .select({ value: productInventoryValueAt(siteId) })
        .from(products)
        .where(eq(products.id, product.id))
        .get()!.value
    ).toBe(90);

    const defectMovement = getDatabase()
      .select()
      .from(inventoryMovements)
      .where(
        and(
          eq(inventoryMovements.tenantId, tenantId),
          eq(inventoryMovements.reference, `serial-defective:${firstBatch.items[0]!.id}`)
        )
      )
      .get()!;
    expect(defectMovement).toMatchObject({
      type: 'adjustment',
      quantity: 1,
      previousStock: 5,
      newStock: 4,
      inventoryValueDeltaCents: -4500,
      cogsValueDeltaCents: -4500,
    });

    // Verificar clasificación determinística como merma 'damage'
    const shrinkage = computeProfitInventoryShrinkage(getDatabase(), {
      tenantId,
      fromDate: '2000-01-01T00:00:00.000Z',
      toDate: '2099-12-31T23:59:59.999Z',
      siteId,
      commercialRevenue: 1000,
      commercialGrossProfit: 500,
    });
    const damageRow = shrinkage.byReason.find(row => row.reason === 'damage');
    expect(damageRow?.cost).toBeGreaterThanOrEqual(45);

    // Verificar audit log
    const audit = getDatabase()
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'inventory.serial.mark_defective'),
          eq(auditLogs.resourceId, product.id)
        )
      )
      .get();
    expect(audit).toBeDefined();

    // Marcar unidad returned y unidad con costo 0 (sin -0)
    await caller().productSerials.markDefective({
      serialId: firstBatch.items[1]!.id,
      reason: 'Confirmada falla al revisar devolución',
    });
    await caller().productSerials.markDefective({
      serialId: zeroCostUnit.items[0]!.id,
      reason: 'Muestra sin costo dañada',
    });
    const zeroMovement = getDatabase()
      .select()
      .from(inventoryMovements)
      .where(eq(inventoryMovements.reference, `serial-defective:${zeroCostUnit.items[0]!.id}`))
      .get()!;
    expect(Object.is(zeroMovement.inventoryValueDeltaCents, -0)).toBe(false);
    expect(zeroMovement.inventoryValueDeltaCents).toBe(0);

    // Unidad defectuosa no se puede marcar de nuevo, vender ni re-recibir
    await expect(
      caller().productSerials.markDefective({
        serialId: firstBatch.items[0]!.id,
        reason: 'Segundo intento',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'PRODUCT_SERIAL_UNAVAILABLE' } });
    await expect(receiveSerials(product.id, ['Defecto-Uno'], 45)).rejects.toMatchObject({
      cause: {
        errorCode: 'PRODUCT_SERIAL_DUPLICATE',
        details: { conflicts: [{ serialNumber: 'DEFECTO-UNO', status: 'defective' }] },
      },
    });
    await expect(
      createFreshSale({
        productId: product.id,
        serialIds: [firstBatch.items[0]!.id],
        status: 'completed',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'PRODUCT_SERIAL_UNAVAILABLE' } });

    // Validación de permisos, serie inexistente y motivo vacío
    const cashier = appRouter.createCaller(fresh({ role: 'cashier' }));
    await expect(
      cashier.productSerials.markDefective({
        serialId: firstBatch.items[0]!.id,
        reason: 'Intento de cajero',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      caller().productSerials.markDefective({
        serialId: 'no-existe',
        reason: 'Motivo válido',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'PRODUCT_SERIAL_NOT_FOUND' } });
    await expect(
      caller().productSerials.markDefective({
        serialId: firstBatch.items[0]!.id,
        reason: '   ',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    // RBAC en lookup: cajero recibe events vacíos y canMarkDefective false
    const cashierLookup = await cashier.productSerials.lookup({ serialNumber: 'Defecto-Sede-Dos' });
    expect(cashierLookup.items[0]).toMatchObject({
      events: [],
      canMarkDefective: false,
    });
    const adminLookup = await caller().productSerials.lookup({ serialNumber: 'Defecto-Sede-Dos' });
    expect(adminLookup.items[0]).toMatchObject({
      canMarkDefective: true,
    });
    expect((adminLookup.items[0] as { events: unknown[] }).events.length).toBeGreaterThanOrEqual(1);

    // El conteo físico concilia el on_hand sin exigir las series marcadas como defectuosas
    const countSession = await caller().inventory.createCountSession({
      siteId,
      notes: 'Conteo posterior a marcación defectuosa',
      productIds: [product.id],
    });
    const line = countSession.lines.find(l => l.productId === product.id)!;
    expect(line.trackingMode).toBe('serials');
    const savedCount = await caller().inventory.saveCountSession({
      id: countSession.id,
      version: countSession.version,
      lines: [
        {
          lineId: line.id,
          version: 0,
          countedQuantity: 1,
          identities: [{ code: 'DEFECTO-SANO', quantity: 1 }],
        },
      ],
    });
    const submittedCount = await caller().inventory.submitCountSession({
      id: savedCount.id,
      version: savedCount.version,
    });
    expect(submittedCount.lines[0]!.expectedQuantity).toBe(1);
    expect(submittedCount.lines[0]!.discrepancy).toBe(0);
    await caller().inventory.approveCountSession({
      id: submittedCount.id,
      version: submittedCount.version,
    });
  });

  it('garantiza concurrencia segura, protección CAS por custody_version e inmutabilidad de eventos', async () => {
    const { providerId } = await createProviderAndSecondSite();
    const product = await createTrackedProduct('cas-concurrencia');
    const purchase = await caller().purchases.create({
      providerId,
      items: [
        {
          productId: product.id,
          unitId: baseUnitId,
          quantity: 2,
          costPerUnit: 50,
          serialNumbers: ['Carrera-Uno', 'Carrera-Dos'],
        },
      ],
    });
    await caller().purchases.void({ id: purchase.id, reason: 'Anulación para prueba concurrente' });

    // Confirmar que returnPurchasedProductSerials encoló custodyVersion post-trigger
    const serialOne = getDatabase()
      .select()
      .from(productSerials)
      .where(
        and(
          eq(productSerials.productId, product.id),
          eq(productSerials.serialNumber, 'CARRERA-UNO')
        )
      )
      .get()!;
    const outboxSnapshots = getDatabase()
      .select({ payload: syncOutbox.payload })
      .from(syncOutbox)
      .where(
        and(eq(syncOutbox.entityType, 'product_serials'), eq(syncOutbox.entityId, serialOne.id))
      )
      .all();
    const lastSnapshot = outboxSnapshots.at(-1)!.payload as { custodyVersion: number };
    expect(lastSnapshot.custodyVersion).toBe(serialOne.custodyVersion);

    // 1. Dos recepciones simultáneas vía Promise.allSettled solo activan una y dejan stock = 1
    const [a, b] = await Promise.allSettled([
      receiveSerials(product.id, ['Carrera-Uno'], 60),
      receiveSerials(product.id, ['Carrera-Uno'], 65),
    ]);
    expect([a, b].filter(r => r.status === 'fulfilled')).toHaveLength(1);
    expect([a, b].filter(r => r.status === 'rejected')).toHaveLength(1);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(1);

    // 2. Interceptor que avanza custody_version entre SELECT y UPDATE dispara el CAS (changes !== 1)
    const db = getDatabase();
    const rawSqlite = (db as unknown as { $client: import('better-sqlite3').Database }).$client;
    const serialTwo = db
      .select()
      .from(productSerials)
      .where(
        and(
          eq(productSerials.productId, product.id),
          eq(productSerials.serialNumber, 'CARRERA-DOS')
        )
      )
      .get()!;
    let bumped = false;
    const interceptedDb = new Proxy(db, {
      get(target, prop, receiver) {
        if (prop === 'update') {
          return (table: unknown) => {
            if (!bumped && table === productSerials) {
              bumped = true;
              rawSqlite
                .prepare(
                  'UPDATE product_serials SET custody_version = custody_version + 1 WHERE id = ?'
                )
                .run(serialTwo.id);
            }
            return target.update(table as never);
          };
        }
        return Reflect.get(target, prop, receiver);
      },
    });
    expect(() =>
      receiveProductSerialUnits(interceptedDb, {
        tenantId,
        siteId,
        productId: product.id,
        serialNumbers: ['Carrera-Dos'],
        unitCost: 70,
        warrantyExpiresAt: null,
        notes: 'Reactivación con versión desactualizada',
        now: new Date().toISOString(),
      })
    ).toThrow(/changed during reactivation/);
    expect(getProductStockTotal(db, tenantId, product.id)).toBe(1);

    // 3. El trigger BEFORE UPDATE impide modificar product_serial_events
    expect(() =>
      rawSqlite
        .prepare("UPDATE product_serial_events SET reason = 'alterado' WHERE product_serial_id = ?")
        .run(serialOne.id)
    ).toThrow(/product_serial_events is immutable/);
  });

  it('protege productSerials.markDefective con sobre de comando crítico, repetición idempotente y cerco de identidad', async () => {
    expect(TRANSACTIONAL_COMPLETION_REQUIRED_KINDS.has('productSerials.markDefective')).toBe(true);
    const product = await createTrackedProduct('sobre-critico');
    const received = await receiveSerials(product.id, ['Serie-Sobre-Uno', 'Serie-Sobre-Dos'], 50);
    const firstSerialId = received.items[0]!.id;
    const secondSerialId = received.items[1]!.id;

    // 1. Sin sobre de comando rechaza con MISSING_COMMAND_ENVELOPE
    const noEnvelopeCtx = fresh();
    delete (noEnvelopeCtx.req.headers as Record<string, string>)['x-puntovivo-envelope'];
    await expect(
      appRouter.createCaller(noEnvelopeCtx).productSerials.markDefective({
        serialId: firstSerialId,
        reason: 'Sin sobre de comando',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'MISSING_COMMAND_ENVELOPE' } });

    // 2. Reintento con el mismo sobre devuelve el resultado en caché sin descontar stock dos veces
    const replayEnvelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const replayCtxA = freshCriticalContext({
      db: getDatabase(),
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      role: 'admin',
      siteId,
      deviceId,
      envelope: replayEnvelope,
    });
    const replayCtxB = freshCriticalContext({
      db: getDatabase(),
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      role: 'admin',
      siteId,
      deviceId,
      envelope: replayEnvelope,
    });
    const firstResult = await appRouter.createCaller(replayCtxA).productSerials.markDefective({
      serialId: firstSerialId,
      reason: 'Reintento tras corte de red',
    });
    const replayedResult = await appRouter.createCaller(replayCtxB).productSerials.markDefective({
      serialId: firstSerialId,
      reason: 'Reintento tras corte de red',
    });
    expect(replayedResult).toEqual(firstResult);
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(1);

    // Auditoría y outbox llevan operationId e idempotencyKey del sobre
    const audit = getDatabase()
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'inventory.serial.mark_defective'),
          eq(auditLogs.operationId, replayEnvelope.operationId)
        )
      )
      .get();
    expect(audit).toBeDefined();
    const outboxRows = getDatabase()
      .select()
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, tenantId),
          eq(syncOutbox.idempotencyKey, replayEnvelope.idempotencyKey)
        )
      )
      .all();
    expect(outboxRows.length).toBeGreaterThanOrEqual(3);

    // 3. Una reserva activa en processing con el mismo hash bloquea con COMMAND_IN_PROGRESS
    const busyKey = randomUUID();
    const nowIso = new Date().toISOString();
    const currentDevice = getDatabase()
      .select()
      .from(devices)
      .where(eq(devices.id, deviceId))
      .get()!;
    expect(currentDevice.activeUserId).toBe(userId);
    const busyInput = {
      serialId: secondSerialId,
      reason: 'Solicitud mientras otra está en curso',
    };
    const busyRequestHash = hashCommandRequest({
      input: busyInput,
      siteId,
      actor: {
        userId,
        role: 'admin',
        sessionVersion: null,
        deviceIdentityVersion: currentDevice.identityVersion,
      },
    });
    getDatabase()
      .insert(idempotencyKeys)
      .values({
        id: nanoid(),
        tenantId,
        deviceId,
        idempotencyKey: busyKey,
        operationKind: 'productSerials.markDefective',
        requestHash: busyRequestHash,
        status: 'processing',
        lockedAt: nowIso,
        createdAt: nowIso,
        expiresAt: new Date(Date.now() + 3600_000).toISOString(),
      })
      .run();
    const busyCtx = freshCriticalContext({
      db: getDatabase(),
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      role: 'admin',
      siteId,
      deviceId,
      envelope: {
        operationId: randomUUID(),
        idempotencyKey: busyKey,
        clientCreatedAt: nowIso,
      },
    });
    await expect(
      appRouter.createCaller(busyCtx).productSerials.markDefective(busyInput)
    ).rejects.toMatchObject({ cause: { errorCode: 'COMMAND_IN_PROGRESS' } });

    // 4. Un sessionVersion obsoleto rechaza con AUTH_IDENTITY_CHANGED dentro de la transacción y revierte cambios
    const currentUser = getDatabase().select().from(users).where(eq(users.id, userId)).get()!;
    const staleCtx = freshCriticalContext({
      db: getDatabase(),
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      role: 'admin',
      sessionVersion: currentUser.sessionVersion + 99,
      siteId,
      deviceId,
    });
    await expect(
      appRouter.createCaller(staleCtx).productSerials.markDefective({
        serialId: secondSerialId,
        reason: 'Sesión desactualizada',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_IDENTITY_CHANGED' } });
    expect(getProductStockTotal(getDatabase(), tenantId, product.id)).toBe(1);
    const stillInStock = getDatabase()
      .select({ status: productSerials.status })
      .from(productSerials)
      .where(eq(productSerials.id, secondSerialId))
      .get()!;
    expect(stillInStock.status).toBe('in_stock');
  });

  it('registra nota del sistema traducible al anular compra sin motivo personalizado', async () => {
    const { providerId } = await createProviderAndSecondSite();
    const product = await createTrackedProduct('nota-anulacion');
    const purchase = await caller().purchases.create({
      providerId,
      items: [
        {
          productId: product.id,
          unitId: baseUnitId,
          quantity: 1,
          costPerUnit: 30,
          serialNumbers: ['Serie-Anul-Nota'],
        },
      ],
    });
    await caller().purchases.void({ id: purchase.id });

    const lookup = await caller().productSerials.lookup({ serialNumber: 'Serie-Anul-Nota' });
    const voidEvent = lookup.items[0]!.events.find(e => e.eventType === 'returned_to_supplier');
    expect(voidEvent?.reason).toBe(`Voided purchase ${purchase.purchaseNumber}`);
  });
});
