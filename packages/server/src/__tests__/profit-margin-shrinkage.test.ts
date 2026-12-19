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
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { seedCommittedSaleSession } from './utils/cashSessionFixture.js';
import { registerDevice } from '../services/devices/devicesService.js';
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
    });
  });
});
