/**
 * Integration tests for operational shrinkage & expiry write-offs in Profitability.
 */

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  companies,
  initialInventory,
  inventoryMovements,
  products,
  saleItems,
  salePayments,
  sales,
  sites,
  tenants,
  transferOrderItems,
  transferOrders,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { seedCommittedSaleSession } from './utils/cashSessionFixture.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { resolveUtcDayWindow } from '../services/reports/day-window.js';
import { resolveTenantLocale } from '../services/tenant-locale.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';

const FROM_DAY = '2026-04-01';
const TO_DAY = '2026-04-30';
const IN_RANGE_AT = '2026-04-15T15:00:00.000Z';
const OUT_OF_RANGE_AT = '2026-03-20T15:00:00.000Z';

describe('reports.profit.margin — inventoryShrinkage', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let otherTenantId: string;
  let userId: string;
  let siteA: string;
  let siteB: string;
  let unitId: string;
  const prodExpiry = nanoid();
  const prodDamage = nanoid();
  const prodShrink = nanoid();
  const otherProd = nanoid();

  function buildContext(tid = tenantId): Context {
    return {
      req: {
        server: server.app,
        headers: {},
        user: { userId, email: 'admin@localhost', role: 'admin', tenantId: tid },
        jwtVerify: async () => {},
      } as unknown as Context['req'],
      res: {} as unknown as Context['res'],
      db: getDatabase(),
      user: { id: userId, email: 'admin@localhost', role: 'admin', tenantId: tid },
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
    userId = admin.id;

    const firstSite = db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!firstSite) throw new Error('Expected seeded site');
    siteA = firstSite.id;

    siteB = nanoid();
    db.insert(sites)
      .values({
        id: siteB,
        tenantId,
        companyId: firstSite.companyId,
        name: 'Sede Sur',
        isActive: true,
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();

    const existingUnit = db.select().from(units).where(eq(units.tenantId, tenantId)).get();
    if (existingUnit) {
      unitId = existingUnit.id;
    } else {
      unitId = nanoid();
      db.insert(units)
        .values({
          id: unitId,
          tenantId,
          name: 'Unidad',
          abbreviation: 'UND',
          createdAt: IN_RANGE_AT,
          updatedAt: IN_RANGE_AT,
        })
        .run();
    }

    db.insert(products)
      .values([
        {
          id: prodExpiry,
          tenantId,
          name: 'Leche Entera 1L',
          sku: 'LAC-001',
          price: 5000,
          cost: 3000,
          isActive: true,
          createdAt: IN_RANGE_AT,
          updatedAt: IN_RANGE_AT,
        },
        {
          id: prodDamage,
          tenantId,
          name: 'Aceite Botella Vidrio',
          sku: 'ACE-002',
          price: 12000,
          cost: 8000,
          isActive: true,
          createdAt: IN_RANGE_AT,
          updatedAt: IN_RANGE_AT,
        },
        {
          id: prodShrink,
          tenantId,
          name: 'Queso Campesino',
          sku: 'QUE-003',
          price: 10000,
          cost: 6000,
          isActive: true,
          createdAt: IN_RANGE_AT,
          updatedAt: IN_RANGE_AT,
        },
      ])
      .run();

    db.insert(unitXProduct)
      .values([
        {
          id: nanoid(),
          productId: prodExpiry,
          unitId,
          equivalence: 1,
          price: 5000,
          isBase: true,
        },
        {
          id: nanoid(),
          productId: prodDamage,
          unitId,
          equivalence: 1,
          price: 12000,
          isBase: true,
        },
        {
          id: nanoid(),
          productId: prodShrink,
          unitId,
          equivalence: 1,
          price: 10000,
          isBase: true,
        },
      ])
      .run();

    // Seed a completed sale on Site A: revenue 100,000, COGS 60,000 -> grossProfit 40,000
    const sessionA = await seedCommittedSaleSession({
      tenantId,
      siteId: siteA,
      cashierId: userId,
    });
    const saleId = nanoid();
    db.insert(sales)
      .values({
        id: saleId,
        tenantId,
        cashSessionId: sessionA,
        createdBy: userId,
        saleNumber: 'VTA-642-001',
        subtotal: 100_000,
        taxAmount: 0,
        discountAmount: 0,
        total: 100_000,
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        status: 'completed',
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(saleItems)
      .values({
        id: nanoid(),
        saleId,
        productId: prodExpiry,
        unitId,
        quantity: 20,
        unitPrice: 5000,
        costAtSale: 3000,
        taxRate: 0,
        taxAmount: 0,
        discount: 0,
        total: 100_000,
      })
      .run();
    db.insert(salePayments)
      .values({
        id: nanoid(),
        saleId,
        tenantId,
        method: 'cash',
        amount: 100_000,
        feeAmount: 0,
        createdAt: IN_RANGE_AT,
      })
      .run();

    // Seed an initial_inventory entry with mode='initial' that must be excluded even if negative
    const initEntryId = nanoid();
    db.insert(initialInventory)
      .values({
        id: initEntryId,
        tenantId,
        productId: prodShrink,
        unitId,
        siteId: siteA,
        mode: 'initial',
        quantity: 10,
        unitEquivalence: 1,
        normalizedQuantity: 10,
        cost: 6000,
        previousStock: 12,
        newStock: 10,
        createdBy: userId,
        createdAt: IN_RANGE_AT,
      })
      .run();

    // Seed inventory movements on Site A & Site B
    db.insert(inventoryMovements)
      .values([
        // 1. Qualifying expiry write-off (Site A): -15,000.50 COP (-1_500_050 cents)
        {
          id: nanoid(),
          tenantId,
          productId: prodExpiry,
          siteId: siteA,
          type: 'adjustment',
          quantity: 5,
          previousStock: 20,
          newStock: 15,
          inventoryValueDeltaCents: -1_500_050,
          cogsValueDeltaCents: -1_500_050,
          reference: 'pharmacy-destruction:lot-99',
          notes: 'Baja por vencimiento de lote',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 2. Qualifying damage write-off (Site A): -8,000 COP (-800_000 cents)
        {
          id: nanoid(),
          tenantId,
          productId: prodDamage,
          siteId: siteA,
          type: 'adjustment',
          quantity: 1,
          previousStock: 10,
          newStock: 9,
          inventoryValueDeltaCents: -800_000,
          cogsValueDeltaCents: -800_000,
          reference: 'manual-adjustment',
          notes: 'Rotura de botella en pasillo',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 3. Qualifying historical unvalued shrinkage (Site A): NULL cents
        {
          id: nanoid(),
          tenantId,
          productId: prodShrink,
          siteId: siteA,
          type: 'adjustment',
          quantity: 2,
          previousStock: 10,
          newStock: 8,
          inventoryValueDeltaCents: null,
          cogsValueDeltaCents: null,
          reference: 'inventory-count:cnt-01',
          notes: 'Diferencia en conteo',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 4. Qualifying shrinkage on Site B: -6,000 COP (-600_000 cents)
        {
          id: nanoid(),
          tenantId,
          productId: prodShrink,
          siteId: siteB,
          type: 'adjustment',
          quantity: 1,
          previousStock: 8,
          newStock: 7,
          inventoryValueDeltaCents: -600_000,
          cogsValueDeltaCents: -600_000,
          reference: 'manual-adjustment',
          notes: 'Merma operativa',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 5. EXCLUDED: positive adjustment (stock increase)
        {
          id: nanoid(),
          tenantId,
          productId: prodExpiry,
          siteId: siteA,
          type: 'adjustment',
          quantity: 4,
          previousStock: 15,
          newStock: 19,
          inventoryValueDeltaCents: 1_200_000,
          cogsValueDeltaCents: 1_200_000,
          reference: 'manual-adjustment',
          notes: 'Sobrante encontrado',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 6. EXCLUDED: opening / catalog edit
        {
          id: nanoid(),
          tenantId,
          productId: prodExpiry,
          siteId: siteA,
          type: 'adjustment',
          quantity: 3,
          previousStock: 19,
          newStock: 16,
          inventoryValueDeltaCents: -900_000,
          cogsValueDeltaCents: -900_000,
          reference: 'product-update',
          notes: 'Stock changed from product edit',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 7. EXCLUDED: initial inventory mode='initial'
        {
          id: nanoid(),
          tenantId,
          productId: prodShrink,
          siteId: siteA,
          type: 'adjustment',
          quantity: 2,
          previousStock: 12,
          newStock: 10,
          inventoryValueDeltaCents: -1_200_000,
          cogsValueDeltaCents: -1_200_000,
          reference: initEntryId,
          notes: 'Initial inventory entry',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 8. EXCLUDED: transfer & sale movements
        {
          id: nanoid(),
          tenantId,
          productId: prodExpiry,
          siteId: siteA,
          type: 'transfer',
          quantity: 5,
          previousStock: 16,
          newStock: 11,
          inventoryValueDeltaCents: -1_500_000,
          cogsValueDeltaCents: -1_500_000,
          reference: 'trf-1',
          notes: 'Traslado a sede B',
          createdBy: userId,
          createdAt: IN_RANGE_AT,
        },
        // 9. EXCLUDED: out of date range
        {
          id: nanoid(),
          tenantId,
          productId: prodExpiry,
          siteId: siteA,
          type: 'adjustment',
          quantity: 10,
          previousStock: 30,
          newStock: 20,
          inventoryValueDeltaCents: -3_000_000,
          cogsValueDeltaCents: -3_000_000,
          reference: 'manual-adjustment',
          notes: 'Vencido mes anterior',
          createdBy: userId,
          createdAt: OUT_OF_RANGE_AT,
        },
      ])
      .run();

    // Seed another tenant's shrinkage to verify tenant isolation
    otherTenantId = nanoid();
    const otherCompanyId = nanoid();
    const otherSiteId = nanoid();
    const otherUserId = nanoid();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Other Tenant',
        slug: `other-${otherTenantId}`,
        isActive: true,
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(companies)
      .values({
        id: otherCompanyId,
        tenantId: otherTenantId,
        name: 'Other Co',
        taxId: '900999888-1',
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(sites)
      .values({
        id: otherSiteId,
        tenantId: otherTenantId,
        companyId: otherCompanyId,
        name: 'Other Site',
        isActive: true,
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(users)
      .values({
        id: otherUserId,
        tenantId: otherTenantId,
        email: `admin@${otherTenantId}.test`,
        name: 'Other Admin',
        passwordHash: 'hash',
        role: 'admin',
        isActive: true,
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(products)
      .values({
        id: otherProd,
        tenantId: otherTenantId,
        name: 'Producto Ajeno',
        sku: 'OTR-1',
        price: 5000,
        cost: 3000,
        isActive: true,
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(inventoryMovements)
      .values({
        id: nanoid(),
        tenantId: otherTenantId,
        productId: otherProd,
        siteId: otherSiteId,
        type: 'adjustment',
        quantity: 20,
        previousStock: 40,
        newStock: 20,
        inventoryValueDeltaCents: -9_999_900,
        cogsValueDeltaCents: -9_999_900,
        reference: 'manual-adjustment',
        notes: 'Vencimiento otro tenant',
        createdBy: otherUserId,
        createdAt: IN_RANGE_AT,
      })
      .run();
  });

  afterAll(async () => {
    await server.close();
  });

  it('computes exact cent shrinkage and net merchandise profit without altering commercial grossProfit or byPaymentMethod', async () => {
    const caller = appRouter.createCaller(buildContext());
    const report = await caller.reports.profit.margin({
      fromDay: FROM_DAY,
      toDay: TO_DAY,
      limit: 50,
    });

    // Commercial totals remain untouched
    expect(report.summary.revenue).toBe(100_000);
    expect(report.summary.cogs).toBe(60_000);
    expect(report.summary.grossProfit).toBe(40_000);
    expect(report.byPaymentMethod).toEqual([
      expect.objectContaining({
        method: 'cash',
        revenue: 100_000,
        cogs: 60_000,
        grossProfit: 40_000,
      }),
    ]);

    // Total valued shrinkage across Site A + Site B: 15,000.50 + 8,000 + 6,000 = 29,000.50
    // Plus 1 historical unvalued movement (counted without inventing cost)
    expect(report.inventoryShrinkage.totalCost).toBe(29_000.5);
    expect(report.inventoryShrinkage.totalMovements).toBe(4);
    expect(report.inventoryShrinkage.unvaluedMovementCount).toBe(1);
    expect(report.inventoryShrinkage.commercialGrossProfit).toBe(40_000);
    expect(report.inventoryShrinkage.commercialGrossMarginPct).toBe(40);
    expect(report.inventoryShrinkage.netMerchandiseProfit).toBe(10_999.5);
    expect(report.inventoryShrinkage.netMerchandiseMarginPct).toBe(11);

    expect(report.inventoryShrinkage.byReason).toEqual([
      {
        reason: 'expiry',
        movementCount: 1,
        unvaluedMovementCount: 0,
        quantity: 5,
        cost: 15_000.5,
      },
      {
        reason: 'damage',
        movementCount: 1,
        unvaluedMovementCount: 0,
        quantity: 1,
        cost: 8_000,
      },
      {
        reason: 'shrinkage',
        movementCount: 2,
        unvaluedMovementCount: 1,
        quantity: 3,
        cost: 6_000,
      },
    ]);

    expect(report.inventoryShrinkage.topProducts).toEqual([
      expect.objectContaining({
        productId: prodExpiry,
        sku: 'LAC-001',
        cost: 15_000.5,
        primaryReason: 'expiry',
      }),
      expect.objectContaining({
        productId: prodDamage,
        sku: 'ACE-002',
        cost: 8_000,
        primaryReason: 'damage',
      }),
      expect.objectContaining({
        productId: prodShrink,
        sku: 'QUE-003',
        cost: 6_000,
        unvaluedMovementCount: 1,
        primaryReason: 'shrinkage',
      }),
    ]);
  });

  it('scopes inventoryShrinkage strictly by siteId and keeps full commercial bridge under paymentMethod filter', async () => {
    const caller = appRouter.createCaller(buildContext());
    const siteAReport = await caller.reports.profit.margin({
      fromDay: FROM_DAY,
      toDay: TO_DAY,
      siteId: siteA,
      paymentMethod: 'card',
      limit: 50,
    });

    // Site A has only 15,000.50 + 8,000 = 23,000.50 valued + 1 unvalued (Site B's 6,000 excluded)
    expect(siteAReport.inventoryShrinkage.totalCost).toBe(23_000.5);
    expect(siteAReport.inventoryShrinkage.totalMovements).toBe(3);
    expect(siteAReport.inventoryShrinkage.unvaluedMovementCount).toBe(1);
    // Even though paymentMethod='card' filtered summary to 0, the reconciliation bridge uses Site A's full commercial gross profit
    expect(siteAReport.summary.grossProfit).toBe(0);
    expect(siteAReport.inventoryShrinkage.commercialGrossProfit).toBe(40_000);
    expect(siteAReport.inventoryShrinkage.netMerchandiseProfit).toBe(16_999.5);
  });

  it('labels top products only with base units owned by the caller tenant', async () => {
    const db = getDatabase();
    const foreignUnitId = nanoid();
    const foreignLinkId = nanoid();
    db.insert(units)
      .values({
        id: foreignUnitId,
        tenantId: otherTenantId,
        name: 'Ajena',
        abbreviation: 'AJN',
        createdAt: IN_RANGE_AT,
        updatedAt: IN_RANGE_AT,
      })
      .run();
    db.insert(unitXProduct)
      .values({
        id: foreignLinkId,
        productId: prodExpiry,
        unitId: foreignUnitId,
        equivalence: 1,
        price: 5000,
        isBase: true,
      })
      .run();
    try {
      const caller = appRouter.createCaller(buildContext());
      const report = await caller.reports.profit.margin({
        fromDay: FROM_DAY,
        toDay: TO_DAY,
        limit: 50,
      });
      const tenantUnit = db.select().from(units).where(eq(units.id, unitId)).get();
      expect(
        report.inventoryShrinkage.topProducts.find(item => item.productId === prodExpiry)
          ?.unitAbbreviation
      ).toBe(tenantUnit?.abbreviation);
    } finally {
      db.delete(unitXProduct).where(eq(unitXProduct.id, foreignLinkId)).run();
      db.delete(units).where(eq(units.id, foreignUnitId)).run();
    }
  });

  describe('through the real adjustment writer', () => {
    const dayOffset = (days: number) =>
      new Date(Date.now() + days * 86_400_000).toISOString().slice(0, 10);

    async function writeOff(sku: string, notes: string) {
      const db = getDatabase();
      const device = await registerDevice(db, {
        tenantId,
        userId,
        kind: 'web',
        name: `shrinkage-${sku}`,
      });
      const fresh = makeFreshContextFactory({
        db,
        serverApp: server.app,
        tenantId,
        userId,
        email: 'admin@localhost',
        siteId: siteA,
        deviceId: device.deviceId,
        defaultRole: 'admin',
      });
      const product = await appRouter.createCaller(fresh()).products.create({
        name: `Producto ${sku}`,
        sku,
        price: 3000,
        cost: 1500,
        initialCost: 1000,
        stock: 5,
        siteId: siteA,
      });
      await appRouter
        .createCaller(fresh())
        .inventory.adjustStock({ productId: product.id, newStock: 4, notes, siteId: siteA });
      const report = await appRouter.createCaller(buildContext()).reports.profit.margin({
        fromDay: dayOffset(-1),
        toDay: dayOffset(1),
        limit: 50,
      });
      return report.inventoryShrinkage.topProducts.find(item => item.sku === sku);
    }

    it('values write-offs on the commercial cost basis used by COGS', async () => {
      expect((await writeOff('BASIS-1', 'Conteo de góndola'))?.cost).toBe(1500);
    });

    it('classifies on whole words in the notes only', async () => {
      expect(
        (await writeOff('WORDS-1', 'Ciudadano reporta faltante por defecto del protocolo'))
          ?.primaryReason
      ).toBe('shrinkage');
    });
  });

  it('returns zeroed shrinkage when the range has no qualifying write-offs', async () => {
    const caller = appRouter.createCaller(buildContext());
    const emptyRange = await caller.reports.profit.margin({
      fromDay: '2026-05-01',
      toDay: '2026-05-31',
      limit: 50,
    });

    expect(emptyRange.inventoryShrinkage).toEqual({
      totalCost: 0,
      totalMovements: 0,
      unvaluedMovementCount: 0,
      commercialGrossProfit: 0,
      commercialGrossMarginPct: 0,
      netMerchandiseProfit: 0,
      netMerchandiseMarginPct: 0,
      byReason: [],
      topProducts: [],
      transferShortages: [],
    });
  });
});

describe('reports.profit.margin — faltantes en traslados', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let otherTenantId: string;
  let otherUserId: string;
  let otherSiteA: string;
  let otherSiteB: string;
  let userId: string;
  let siteOriginId: string;
  let siteOriginName: string;
  let siteDestId: string;
  let siteDestName: string;
  let fresh: ReturnType<typeof makeFreshContextFactory>;

  const dayOffset = (days: number) =>
    new Date(Date.now() + days * 86_400_000).toISOString().slice(0, 10);

  function buildContext(tid = tenantId): Context {
    return {
      req: {
        server: server.app,
        headers: {},
        user: { userId, email: 'admin@localhost', role: 'admin', tenantId: tid },
        jwtVerify: async () => {},
      } as unknown as Context['req'],
      res: {} as unknown as Context['res'],
      db: getDatabase(),
      user: { id: userId, email: 'admin@localhost', role: 'admin', tenantId: tid },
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
    userId = admin.id;

    const firstSite = db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!firstSite) throw new Error('Expected seeded site');
    siteOriginId = firstSite.id;
    siteOriginName = firstSite.name;

    siteDestId = nanoid();
    siteDestName = 'Sede Norte';
    db.insert(sites)
      .values({
        id: siteDestId,
        tenantId,
        companyId: firstSite.companyId,
        name: siteDestName,
        isActive: true,
        createdAt: '2025-01-01T12:00:00.000Z',
        updatedAt: '2025-01-01T12:00:00.000Z',
      })
      .run();

    otherTenantId = nanoid();
    otherUserId = nanoid();
    otherSiteA = nanoid();
    otherSiteB = nanoid();
    const otherCompanyId = nanoid();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Otra Empresa Traslados',
        slug: `otra-traslados-${otherTenantId}`,
        isActive: true,
        createdAt: '2025-01-01T12:00:00.000Z',
        updatedAt: '2025-01-01T12:00:00.000Z',
      })
      .run();
    db.insert(companies)
      .values({
        id: otherCompanyId,
        tenantId: otherTenantId,
        name: 'Otra Empresa SAS',
        createdAt: '2025-01-01T12:00:00.000Z',
        updatedAt: '2025-01-01T12:00:00.000Z',
      })
      .run();
    db.insert(sites)
      .values([
        {
          id: otherSiteA,
          tenantId: otherTenantId,
          companyId: otherCompanyId,
          name: 'Sede Ajena Uno',
          isActive: true,
          createdAt: '2025-01-01T12:00:00.000Z',
          updatedAt: '2025-01-01T12:00:00.000Z',
        },
        {
          id: otherSiteB,
          tenantId: otherTenantId,
          companyId: otherCompanyId,
          name: 'Sede Ajena Dos',
          isActive: true,
          createdAt: '2025-01-01T12:00:00.000Z',
          updatedAt: '2025-01-01T12:00:00.000Z',
        },
      ])
      .run();
    db.insert(users)
      .values({
        id: otherUserId,
        tenantId: otherTenantId,
        email: `otro-${otherTenantId}@localhost`,
        passwordHash: 'hash-de-prueba',
        name: 'Otro Usuario',
        role: 'admin',
        isActive: true,
        createdAt: '2025-01-01T12:00:00.000Z',
        updatedAt: '2025-01-01T12:00:00.000Z',
      })
      .run();

    const device = await registerDevice(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'dispositivo-mermas-traslado',
    });
    fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: 'admin@localhost',
      siteId: siteOriginId,
      deviceId: device.deviceId,
      defaultRole: 'admin',
    });
  });

  afterAll(async () => {
    await server.close();
  });

  function setTransferTimestamps(transferId: string, createdAt: string, receivedAt: string | null) {
    const db = getDatabase();
    db.update(transferOrders)
      .set({ createdAt, receivedAt })
      .where(eq(transferOrders.id, transferId))
      .run();
  }

  it('registra faltante parcial, multilínea, multilote, pérdida total, anulación y ajuste manual sin doble conteo', async () => {
    const caller = () => appRouter.createCaller(fresh());

    // 1. Producto sin lotes: envío diferido de 10 @ 1000, recepción parcial de 6 -> pérdida 4000
    const arroz = await caller().products.create({
      name: 'Arroz blanco kilo',
      sku: 'tr-arroz-uno',
      price: 2500,
      cost: 1000,
      initialCost: 1000,
      stock: 30,
      siteId: siteOriginId,
    });
    // Segundo producto para traslado multilínea
    const frijol = await caller().products.create({
      name: 'Frijol rojo kilo',
      sku: 'tr-frijol-dos',
      price: 3000,
      cost: 1500,
      initialCost: 1500,
      stock: 20,
      siteId: siteOriginId,
    });

    const multiTransfer = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [
        { productId: arroz.id, quantity: 10 },
        { productId: frijol.id, quantity: 4 },
      ],
    });
    const arrozItem = multiTransfer.items.find(i => i.productId === arroz.id)!;
    const frijolItem = multiTransfer.items.find(i => i.productId === frijol.id)!;

    await caller().transfers.receive({
      transferId: multiTransfer.id,
      lines: [
        { itemId: arrozItem.id, receivedQuantity: 6 },
        { itemId: frijolItem.id, receivedQuantity: 3 },
      ],
      discrepancyNotes: 'Faltaron bolsas al recibir',
    });

    // 2. Producto con lotes y costos distintos: 5 @ 1000 + 5 @ 2000; recibe 5 del primero y 3 del segundo -> pérdida 4000
    const jarabe = await caller().products.create({
      name: 'Jarabe infantil',
      sku: 'tr-jarabe-lote',
      price: 5000,
      cost: 1200,
      tracksLots: true,
      stock: 0,
      siteId: siteOriginId,
    });
    const loteBarato = await caller().inventoryLots.receive({
      siteId: siteOriginId,
      productId: jarabe.id,
      lotNumber: 'lote-jarabe-uno',
      expiresAt: '2030-12-31',
      quantity: 5,
      unitCost: 1000,
    });
    const loteCaro = await caller().inventoryLots.receive({
      siteId: siteOriginId,
      productId: jarabe.id,
      lotNumber: 'lote-jarabe-dos',
      expiresAt: '2030-12-31',
      quantity: 5,
      unitCost: 2000,
    });
    const lotTransfer = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [
        {
          productId: jarabe.id,
          quantity: 10,
          lotAllocations: [
            { lotId: loteBarato.lotId, quantity: 5 },
            { lotId: loteCaro.lotId, quantity: 5 },
          ],
        },
      ],
    });
    const lotItem = lotTransfer.items[0]!;
    const shippedBarato = lotItem.lots.find(l => l.sourceLotId === loteBarato.lotId)!;
    const shippedCaro = lotItem.lots.find(l => l.sourceLotId === loteCaro.lotId)!;
    await caller().transfers.receive({
      transferId: lotTransfer.id,
      lines: [
        {
          itemId: lotItem.id,
          receivedQuantity: 8,
          lotAllocations: [
            { transferItemLotId: shippedBarato.id, receivedQuantity: 5 },
            { transferItemLotId: shippedCaro.id, receivedQuantity: 3 },
          ],
        },
      ],
    });

    // 3. Pérdida total (receivedQuantity = 0): 3 @ 1000 -> pérdida 3000, valorada
    const totalLossTransfer = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: arroz.id, quantity: 3 }],
    });
    await caller().transfers.receive({
      transferId: totalLossTransfer.id,
      lines: [{ itemId: totalLossTransfer.items[0]!.id, receivedQuantity: 0 }],
    });

    // 4. Anulación tras recepción parcial: sigue contando exactamente una vez
    const voidAfterPartial = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: frijol.id, quantity: 4 }],
    });
    await caller().transfers.receive({
      transferId: voidAfterPartial.id,
      lines: [{ itemId: voidAfterPartial.items[0]!.id, receivedQuantity: 2 }],
    });
    await caller().transfers.void({
      transferId: voidAfterPartial.id,
      reason: 'Anulación después de faltante',
    });

    // 5. Anulación estando en tránsito -> NO debe contar
    const voidInTransit = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: arroz.id, quantity: 2 }],
    });
    await caller().transfers.void({
      transferId: voidInTransit.id,
      reason: 'Cancelado antes de llegar',
    });

    // 6. Recepción completa y luego anulación -> NO debe contar
    const voidAfterFull = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: arroz.id, quantity: 2 }],
    });
    await caller().transfers.receive({
      transferId: voidAfterFull.id,
      lines: [{ itemId: voidAfterFull.items[0]!.id, receivedQuantity: 2 }],
    });
    await caller().transfers.void({
      transferId: voidAfterFull.id,
      reason: 'Anulación de traslado completo',
    });

    // 7. Ajuste manual posterior sobre arroz (baja 1 unidad @ 1000 desde total 23 -> 22) -> suma aparte y consolida en topProducts
    await caller().inventory.adjustStock({
      productId: arroz.id,
      newStock: 22,
      notes: 'Bolsa rota en bodega',
      siteId: siteOriginId,
    });

    const report = await appRouter.createCaller(buildContext()).reports.profit.margin({
      fromDay: dayOffset(-1),
      toDay: dayOffset(1),
      limit: 50,
    });

    const shrinkage = report.inventoryShrinkage;
    // Faltantes en traslados: arroz(4000) + frijol(1500) + jarabe(4000) + arroz total(3000) + frijol anulado(3000) = 15500 (5 líneas)
    // Más ajuste manual daño en arroz: 1000 (1 movimiento) -> total 16500, 6 movimientos
    expect(shrinkage.totalCost).toBe(16_500);
    expect(shrinkage.totalMovements).toBe(6);
    expect(shrinkage.unvaluedMovementCount).toBe(0);

    expect(shrinkage.byReason).toEqual([
      {
        reason: 'damage',
        movementCount: 1,
        unvaluedMovementCount: 0,
        quantity: 1,
        cost: 1000,
      },
      {
        reason: 'transfer_shortage',
        movementCount: 5,
        unvaluedMovementCount: 0,
        quantity: 12,
        cost: 15_500,
      },
    ]);

    expect(shrinkage.transferShortages).toHaveLength(5);
    const ids = new Set(shrinkage.transferShortages.map(r => r.transferItemId));
    expect(ids.size).toBe(5);
    expect(shrinkage.transferShortages).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          transferItemId: arrozItem.id,
          transferId: multiTransfer.id,
          fromSiteId: siteOriginId,
          fromSiteName: siteOriginName,
          toSiteId: siteDestId,
          toSiteName: siteDestName,
          productId: arroz.id,
          quantity: 4,
          cost: 4000,
          unvalued: false,
        }),
        expect.objectContaining({
          transferItemId: frijolItem.id,
          transferId: multiTransfer.id,
          productId: frijol.id,
          quantity: 1,
          cost: 1500,
          unvalued: false,
        }),
        expect.objectContaining({
          transferItemId: lotItem.id,
          transferId: lotTransfer.id,
          productId: jarabe.id,
          quantity: 2,
          cost: 4000,
          unvalued: false,
        }),
        expect.objectContaining({
          transferItemId: totalLossTransfer.items[0]!.id,
          transferId: totalLossTransfer.id,
          productId: arroz.id,
          quantity: 3,
          cost: 3000,
          unvalued: false,
        }),
        expect.objectContaining({
          transferItemId: voidAfterPartial.items[0]!.id,
          transferId: voidAfterPartial.id,
          productId: frijol.id,
          quantity: 2,
          cost: 3000,
          unvalued: false,
        }),
      ])
    );

    const arrozTop = shrinkage.topProducts.find(p => p.productId === arroz.id);
    expect(arrozTop).toEqual(
      expect.objectContaining({
        movementCount: 3,
        quantity: 8,
        cost: 8000,
        primaryReason: 'transfer_shortage',
      })
    );
  });

  it('respeta límites de fecha por receivedAt, filtro por sede aditivo, aislamiento de tenant y casos sin costo o costo cero', async () => {
    const db = getDatabase();
    const caller = () => appRouter.createCaller(fresh());
    const locale = await resolveTenantLocale(db, tenantId);
    const windowStartIso = resolveUtcDayWindow('2025-08-01', locale.timezone).startIso;
    const windowEndExclusiveIso = resolveUtcDayWindow(
      '2025-08-31',
      locale.timezone
    ).endExclusiveIso;

    const aceite = await caller().products.create({
      name: 'Aceite vegetal litro',
      sku: 'tr-aceite-limites',
      price: 4000,
      cost: 2000,
      initialCost: 2000,
      stock: 50,
      siteId: siteOriginId,
    });
    const salGratis = await caller().products.create({
      name: 'Muestra gratis sal',
      sku: 'tr-muestra-cero',
      price: 1000,
      cost: 0,
      initialCost: 0,
      stock: 20,
      siteId: siteOriginId,
    });

    // A) Enviado antes de fromDate, recibido dentro -> INCLUIR (cost 2000)
    const tBeforeInside = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: aceite.id, quantity: 3 }],
    });
    await caller().transfers.receive({
      transferId: tBeforeInside.id,
      lines: [{ itemId: tBeforeInside.items[0]!.id, receivedQuantity: 2 }],
    });
    setTransferTimestamps(tBeforeInside.id, '2025-07-20T12:00:00.000Z', '2025-08-05T12:00:00.000Z');

    // B) Recibido exactamente en fromDate -> INCLUIR (cost 4000)
    const tAtFrom = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: aceite.id, quantity: 4 }],
    });
    await caller().transfers.receive({
      transferId: tAtFrom.id,
      lines: [{ itemId: tAtFrom.items[0]!.id, receivedQuantity: 2 }],
    });
    setTransferTimestamps(tAtFrom.id, '2025-07-31T10:00:00.000Z', windowStartIso);

    // C) Recibido exactamente en toDate exclusivo -> EXCLUIR
    const tAtExclusiveTo = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: aceite.id, quantity: 3 }],
    });
    await caller().transfers.receive({
      transferId: tAtExclusiveTo.id,
      lines: [{ itemId: tAtExclusiveTo.items[0]!.id, receivedQuantity: 1 }],
    });
    setTransferTimestamps(tAtExclusiveTo.id, '2025-08-15T10:00:00.000Z', windowEndExclusiveIso);

    // D) Enviado dentro, recibido después de toDate -> EXCLUIR
    const tAfter = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: aceite.id, quantity: 3 }],
    });
    await caller().transfers.receive({
      transferId: tAfter.id,
      lines: [{ itemId: tAfter.items[0]!.id, receivedQuantity: 1 }],
    });
    setTransferTimestamps(tAfter.id, '2025-08-10T10:00:00.000Z', '2025-09-10T10:00:00.000Z');

    // E) Aún en tránsito dentro del rango -> EXCLUIR
    const tInTransit = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: aceite.id, quantity: 2 }],
    });
    setTransferTimestamps(tInTransit.id, '2025-08-12T10:00:00.000Z', null);

    // F) Traslado inmediato dentro del rango -> EXCLUIR
    const tImmediate = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: false,
      items: [{ productId: aceite.id, quantity: 2 }],
    });
    setTransferTimestamps(tImmediate.id, '2025-08-14T10:00:00.000Z', null);

    // G) Costo cero legítimo (0 / 0) -> INCLUIR como valorado (unvalued: false, cost: 0)
    const tZeroCost = await caller().transfers.create({
      fromSiteId: siteOriginId,
      toSiteId: siteDestId,
      defer: true,
      items: [{ productId: salGratis.id, quantity: 5 }],
    });
    await caller().transfers.receive({
      transferId: tZeroCost.id,
      lines: [{ itemId: tZeroCost.items[0]!.id, receivedQuantity: 3 }],
    });
    setTransferTimestamps(tZeroCost.id, '2025-08-08T10:00:00.000Z', '2025-08-09T10:00:00.000Z');

    // H) Traslado histórico sin costo congelado (shippedCogsValueCents = null) desde siteDestId -> siteOriginId
    const legacyTransferId = nanoid();
    const legacyItemId = nanoid();
    db.insert(transferOrders)
      .values({
        id: legacyTransferId,
        tenantId,
        fromSiteId: siteDestId,
        toSiteId: siteOriginId,
        status: 'completed',
        createdBy: userId,
        receivedBy: userId,
        createdAt: '2025-08-10T10:00:00.000Z',
        receivedAt: '2025-08-11T10:00:00.000Z',
        updatedAt: '2025-08-11T10:00:00.000Z',
      })
      .run();
    db.insert(transferOrderItems)
      .values({
        id: legacyItemId,
        transferOrderId: legacyTransferId,
        productId: aceite.id,
        quantity: 6,
        receivedQuantity: 4,
        shippedInventoryValueCents: null,
        shippedCogsValueCents: null,
        receivedInventoryValueCents: null,
        receivedCogsValueCents: null,
        createdAt: '2025-08-10T10:00:00.000Z',
      })
      .run();

    // I) Faltante de otro tenant dentro del rango -> EXCLUIR siempre
    const foreignProdId = nanoid();
    const foreignTransferId = nanoid();
    db.insert(products)
      .values({
        id: foreignProdId,
        tenantId: otherTenantId,
        name: 'Producto ajeno',
        sku: 'tr-ajeno',
        price: 5000,
        cost: 2500,
        isActive: true,
        createdAt: '2025-08-01T00:00:00.000Z',
        updatedAt: '2025-08-01T00:00:00.000Z',
      })
      .run();
    db.insert(transferOrders)
      .values({
        id: foreignTransferId,
        tenantId: otherTenantId,
        fromSiteId: otherSiteA,
        toSiteId: otherSiteB,
        status: 'completed',
        createdBy: otherUserId,
        receivedBy: otherUserId,
        createdAt: '2025-08-02T10:00:00.000Z',
        receivedAt: '2025-08-03T10:00:00.000Z',
        updatedAt: '2025-08-03T10:00:00.000Z',
      })
      .run();
    db.insert(transferOrderItems)
      .values({
        id: nanoid(),
        transferOrderId: foreignTransferId,
        productId: foreignProdId,
        quantity: 10,
        receivedQuantity: 1,
        shippedInventoryValueCents: 2_500_000,
        shippedCogsValueCents: 2_500_000,
        receivedInventoryValueCents: 250_000,
        receivedCogsValueCents: 250_000,
        createdAt: '2025-08-02T10:00:00.000Z',
      })
      .run();

    const query = {
      fromDay: '2025-08-01',
      toDay: '2025-08-31',
      limit: 50,
    };

    const allSites = await appRouter.createCaller(buildContext()).reports.profit.margin(query);
    const originOnly = await appRouter
      .createCaller(buildContext())
      .reports.profit.margin({ ...query, siteId: siteOriginId });
    const destOnly = await appRouter
      .createCaller(buildContext())
      .reports.profit.margin({ ...query, siteId: siteDestId });

    // En rango: A (2000, origin), B (4000, origin), G (0 valorado, origin), H (0 sin costo, dest)
    expect(allSites.inventoryShrinkage.totalCost).toBe(6000);
    expect(allSites.inventoryShrinkage.totalMovements).toBe(4);
    expect(allSites.inventoryShrinkage.unvaluedMovementCount).toBe(1);

    // Origen: A + B + G -> 6000, 3 movimientos, 0 sin costo
    expect(originOnly.inventoryShrinkage.totalCost).toBe(6000);
    expect(originOnly.inventoryShrinkage.totalMovements).toBe(3);
    expect(originOnly.inventoryShrinkage.unvaluedMovementCount).toBe(0);

    // Destino (como origen de H): 0 valorado, 1 movimiento, 1 sin costo
    expect(destOnly.inventoryShrinkage.totalCost).toBe(0);
    expect(destOnly.inventoryShrinkage.totalMovements).toBe(1);
    expect(destOnly.inventoryShrinkage.unvaluedMovementCount).toBe(1);

    // Invariante aditivo: origin + dest === allSites
    expect(originOnly.inventoryShrinkage.totalCost + destOnly.inventoryShrinkage.totalCost).toBe(
      allSites.inventoryShrinkage.totalCost
    );
    expect(
      originOnly.inventoryShrinkage.totalMovements + destOnly.inventoryShrinkage.totalMovements
    ).toBe(allSites.inventoryShrinkage.totalMovements);

    const legacyRow = allSites.inventoryShrinkage.transferShortages.find(
      r => r.transferItemId === legacyItemId
    );
    expect(legacyRow).toEqual(
      expect.objectContaining({
        cost: 0,
        unvalued: true,
        fromSiteId: siteDestId,
        fromSiteName: siteDestName,
        toSiteId: siteOriginId,
        toSiteName: siteOriginName,
      })
    );

    const zeroCostRow = allSites.inventoryShrinkage.transferShortages.find(
      r => r.transferItemId === tZeroCost.items[0]!.id
    );
    expect(zeroCostRow).toEqual(
      expect.objectContaining({
        cost: 0,
        unvalued: false,
        quantity: 2,
      })
    );
  });

  it('limita transferShortages a 20 filas ordenadas por costo y fecha manteniendo totales completos', async () => {
    const db = getDatabase();
    const prodId = nanoid();
    db.insert(products)
      .values({
        id: prodId,
        tenantId,
        name: 'Café molido tope',
        sku: 'tr-cafe-tope',
        price: 5000,
        cost: 1000,
        isActive: true,
        createdAt: '2025-10-01T00:00:00.000Z',
        updatedAt: '2025-10-01T00:00:00.000Z',
      })
      .run();

    // Inserta 21 faltantes en octubre 2025 con costos distintos (100..2100)
    let expectedTotalCost = 0;
    for (let i = 1; i <= 21; i += 1) {
      const tid = nanoid();
      const iid = `tr-item-${String(i).padStart(2, '0')}`;
      const lossCents = i * 10_000; // 100..2100
      expectedTotalCost += i * 100;
      const day = String(i).padStart(2, '0');
      db.insert(transferOrders)
        .values({
          id: tid,
          tenantId,
          fromSiteId: siteOriginId,
          toSiteId: siteDestId,
          status: 'completed',
          createdBy: userId,
          receivedBy: userId,
          createdAt: `2025-10-${day}T08:00:00.000Z`,
          receivedAt: `2025-10-${day}T12:00:00.000Z`,
          updatedAt: `2025-10-${day}T12:00:00.000Z`,
        })
        .run();
      db.insert(transferOrderItems)
        .values({
          id: iid,
          transferOrderId: tid,
          productId: prodId,
          quantity: 2,
          receivedQuantity: 1,
          shippedInventoryValueCents: lossCents * 2,
          shippedCogsValueCents: lossCents * 2,
          receivedInventoryValueCents: lossCents,
          receivedCogsValueCents: lossCents,
          createdAt: `2025-10-${day}T08:00:00.000Z`,
        })
        .run();
    }

    const report = await appRouter.createCaller(buildContext()).reports.profit.margin({
      fromDay: '2025-10-01',
      toDay: '2025-10-31',
      limit: 50,
    });

    expect(report.inventoryShrinkage.totalMovements).toBe(21);
    expect(report.inventoryShrinkage.totalCost).toBe(expectedTotalCost);
    expect(report.inventoryShrinkage.byReason).toEqual([
      {
        reason: 'transfer_shortage',
        movementCount: 21,
        unvaluedMovementCount: 0,
        quantity: 21,
        cost: expectedTotalCost,
      },
    ]);
    expect(report.inventoryShrinkage.transferShortages).toHaveLength(20);
    expect(report.inventoryShrinkage.transferShortages[0]!.cost).toBe(2100);
    expect(report.inventoryShrinkage.transferShortages[19]!.cost).toBe(200);
  });
});
