import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, desc, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  inventoryMovements,
  productBundleComponents,
  saleItemBundleComponents,
  saleItems,
  salePayments,
  saleReturnItems,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
  sites,
  units,
  users,
} from '../db/schema.js';
import { getProductStockTotal } from '../services/inventory-balances/derive.js';
import { isPurelyUncostedRow } from '../services/reports/profit-margin.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { computeDayCloseSummary } from '../services/reports/day-close.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { roundMoney } from '../lib/money.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteId: string;
let unitId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;

function buildContext(role: 'admin' | 'manager' | 'cashier' = 'admin'): Context {
  return {
    req: {
      server: server.app,
      headers: {},
      user: { userId, email: 'admin@localhost', role, tenantId },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as unknown as Context['res'],
    db: getDatabase(),
    user: { id: userId, email: 'admin@localhost', role, tenantId },
    tenantId,
    siteId,
  };
}

function criticalCaller(role: 'admin' | 'manager' | 'cashier' = 'admin') {
  return appRouter.createCaller(fresh({ role, siteId }));
}

describe('rentabilidad y productos sin costo registrado', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!admin) throw new Error('Expected seeded admin');
    tenantId = admin.tenantId;
    userId = admin.id;
    const site = db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!site) throw new Error('Expected seeded site');
    siteId = site.id;
    const unit = db.select().from(units).where(eq(units.tenantId, tenantId)).get();
    if (!unit) throw new Error('Expected seeded unit');
    unitId = unit.id;

    const device = await registerDevice(db, {
      tenantId,
      userId,
      name: 'Test POS',
      kind: 'web',
    });
    fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: 'admin@localhost',
      deviceId: device.deviceId,
      siteId,
    });
  });

  afterAll(async () => {
    await server?.close();
  });

  it('excluye productos sin costo del margen en Arroz y Panela y conserva el cuadre por medio de pago', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const arroz = await criticalCaller().products.create({
      name: 'Arroz Costeado',
      sku: 'sku-arroz-base',
      price: 1000,
      cost: 800,
      initialCost: 800,
      stock: 50,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });
    const panela = await criticalCaller().products.create({
      name: 'Panela Sin Costo',
      sku: 'sku-panela-nocost',
      price: 1000,
      cost: 0,
      initialCost: 0,
      stock: 50,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });

    await criticalCaller().cashSessions.open({
      registerName: 'Caja Base',
      openingFloat: 50000,
      denominations: [{ value: 50000, count: 1 }],
    });

    const sale = await criticalCaller().sales.create({
      paymentMethod: 'cash',
      items: [
        { productId: arroz.id, unitId, quantity: 10, unitPrice: 1000, discount: 0 },
        { productId: panela.id, unitId, quantity: 10, unitPrice: 1000, discount: 0 },
      ],
    });

    // Colocar la venta en un mes aislado para evitar interferencias
    const saleAt = '2026-06-10T15:00:00.000Z';
    db.update(sales)
      .set({ createdAt: saleAt, checkoutCompletedAt: saleAt })
      .where(eq(sales.id, sale.id))
      .run();

    await criticalCaller().cashSessions.close({
      actualCount: 70000,
      denominations: [
        { value: 50000, count: 1 },
        { value: 20000, count: 1 },
      ],
    });

    const report = await admin.reports.profit.margin({
      fromDate: '2026-06-10T00:00:00.000Z',
      toDate: '2026-06-10T23:59:59.999Z',
      limit: 50,
    });

    expect(report.summary).toMatchObject({
      revenue: 20000,
      costedRevenue: 10000,
      uncostedRevenue: 10000,
      uncostedLineCount: 1,
      uncostedProductCount: 1,
      cogs: 8000,
      grossProfit: 2000,
      grossMarginPct: 20,
    });
    expect(report.products[0]?.productId).toBe(arroz.id);
    expect(report.products[0]?.grossMarginPct).toBe(20);
    expect(report.products[1]?.productId).toBe(panela.id);
    expect(report.products[1]).toMatchObject({
      grossProfit: 0,
      grossMarginPct: null,
      uncostedRevenue: 10000,
      costedRevenue: 0,
    });
    expect(report.uncostedProducts.map(r => r.productId)).toEqual([panela.id]);
    expect(report.uncostedProductCount).toBe(1);
    expect(report.byPaymentMethod[0]).toMatchObject({
      method: 'cash',
      revenue: 20000,
      costedRevenue: 10000,
      uncostedRevenue: 10000,
      cogs: 8000,
      grossProfit: 2000,
      grossMarginPct: 20,
    });
    expect(report.inventoryShrinkage.commercialGrossMarginPct).toBe(20);
  });

  it('respeta costo cero intencional, lo reinicia al subir costo o recibir inventario y audita el cambio', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const sample = await criticalCaller().products.create({
      name: 'Muestra Gratis',
      sku: 'sku-muestra-cero',
      price: 5000,
      cost: 0,
      zeroCostConfirmed: true,
      initialCost: 0,
      stock: 10,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 5000, isBase: true }],
    });

    expect(sample.zeroCostConfirmed).toBe(true);

    await criticalCaller().cashSessions.open({
      registerName: 'Caja Muestra',
      openingFloat: 0,
      denominations: [],
    });
    const sale = await criticalCaller().sales.create({
      paymentMethod: 'cash',
      items: [{ productId: sample.id, unitId, quantity: 2, unitPrice: 5000, discount: 0 }],
    });
    const saleAt = '2026-06-11T15:00:00.000Z';
    db.update(sales)
      .set({ createdAt: saleAt, checkoutCompletedAt: saleAt })
      .where(eq(sales.id, sale.id))
      .run();
    await criticalCaller().cashSessions.close({
      actualCount: 10000,
      denominations: [{ value: 10000, count: 1 }],
    });

    const report = await admin.reports.profit.margin({
      fromDate: '2026-06-11T00:00:00.000Z',
      toDate: '2026-06-11T23:59:59.999Z',
      limit: 50,
    });
    expect(report.summary).toMatchObject({
      revenue: 10000,
      costedRevenue: 10000,
      uncostedRevenue: 0,
      grossProfit: 10000,
      grossMarginPct: 100,
    });

    // Cambiar solo zeroCostConfirmed produce un registro de auditoría
    const toggled = await criticalCaller().products.update({
      id: sample.id,
      version: sample.version,
      zeroCostConfirmed: false,
    });
    expect(toggled.zeroCostConfirmed).toBe(false);
    const latestAudit = db
      .select()
      .from(auditLogs)
      .where(and(eq(auditLogs.tenantId, tenantId), eq(auditLogs.resourceId, sample.id)))
      .orderBy(desc(auditLogs.createdAt))
      .get();
    expect(latestAudit?.action).toBe('product.update');
    expect(latestAudit?.after).toMatchObject({ zeroCostConfirmed: false });

    // Volver a confirmar cero y luego ingresar inventario con costo > 0 debe reiniciar zeroCostConfirmed a false
    const reconfirmed = await criticalCaller().products.update({
      id: sample.id,
      version: toggled.version,
      zeroCostConfirmed: true,
    });
    expect(reconfirmed.zeroCostConfirmed).toBe(true);

    await criticalCaller().inventory.recordEntry({
      productId: sample.id,
      unitId,
      mode: 'physical',
      quantity: 10,
      cost: 2000,
      notes: 'Entrada con costo real',
    });
    const afterEntry = await admin.products.getById({ id: sample.id });
    expect(afterEntry.cost).toBeGreaterThan(0);
    expect(afterEntry.zeroCostConfirmed).toBe(false);

    // La venta histórica congeló zero_cost_confirmed = true y no cambia
    const pastReport = await admin.reports.profit.margin({
      fromDate: '2026-06-11T00:00:00.000Z',
      toDate: '2026-06-11T23:59:59.999Z',
      limit: 50,
    });
    expect(pastReport.summary.uncostedRevenue).toBe(0);
    expect(pastReport.summary.grossMarginPct).toBe(100);
  });

  it('conserva aditividad en periodos solo de devolución sin costo y pagos mixtos con comisiones', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const panela = await criticalCaller().products.create({
      name: 'Panela Devolución',
      sku: 'sku-panela-dev',
      price: 1000,
      cost: 0,
      initialCost: 0,
      stock: 50,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });
    const arroz = await criticalCaller().products.create({
      name: 'Arroz Comisión',
      sku: 'sku-arroz-fee',
      price: 1000,
      cost: 800,
      initialCost: 800,
      stock: 50,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });

    // Día 1: venta de 10 panelas sin costo en efectivo + tarjeta (pago mixto)
    const day1 = '2026-06-12T14:00:00.000Z';
    const day2 = '2026-06-13T14:00:00.000Z';
    const sessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: sessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Dev',
        status: 'closed',
        openingFloat: 0,
        openingCountDenominations: [],
        expectedBalance: 10000,
        actualCount: 10000,
        openedAt: day1,
        closedAt: day1,
        createdAt: day1,
        updatedAt: day1,
      })
      .run();

    const sale1Id = nanoid();
    const saleItem1Id = nanoid();
    db.insert(sales)
      .values({
        id: sale1Id,
        tenantId,
        cashSessionId: sessionId,
        createdBy: userId,
        saleNumber: 'vta-dev-1',
        status: 'completed',
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        subtotal: 10000,
        taxAmount: 0,
        discountAmount: 0,
        total: 10000,
        createdAt: day1,
        checkoutCompletedAt: day1,
        updatedAt: day1,
      })
      .run();
    db.insert(saleItems)
      .values({
        id: saleItem1Id,
        saleId: sale1Id,
        productId: panela.id,
        quantity: 10,
        unitPrice: 1000,
        unitId,
        unitEquivalence: 1,
        costAtSale: 0,
        zeroCostConfirmed: false,
        total: 10000,
        taxAmount: 0,
      })
      .run();
    db.insert(salePayments)
      .values([
        {
          id: nanoid(),
          tenantId,
          saleId: sale1Id,
          method: 'cash',
          amount: 4000,
          feeAmount: 0,
          createdAt: day1,
        },
        {
          id: nanoid(),
          tenantId,
          saleId: sale1Id,
          method: 'card',
          amount: 6000,
          feeAmount: 300,
          createdAt: day1,
        },
      ])
      .run();

    // Día 2: devolución parcial de 3 panelas (-3000 sin costo)
    const retId = nanoid();
    db.insert(saleReturns)
      .values({
        id: retId,
        tenantId,
        saleId: sale1Id,
        createdBy: userId,
        subtotal: 3000,
        taxAmount: 0,
        discountAmount: 0,
        refundAmount: 3000,
        reason: 'Prueba devolución',
        createdAt: day2,
      })
      .run();
    db.insert(saleReturnItems)
      .values({
        id: nanoid(),
        tenantId,
        saleReturnId: retId,
        saleItemId: saleItem1Id,
        productId: panela.id,
        quantity: 3,
        unitEquivalence: 1,
        baseQuantity: 3,
        unitPrice: 1000,
        total: 3000,
        taxAmount: 0,
        costAmount: 0,
        createdAt: day2,
      })
      .run();

    const p1 = await admin.reports.profit.margin({
      fromDate: '2026-06-12T00:00:00.000Z',
      toDate: '2026-06-12T23:59:59.999Z',
      limit: 50,
    });
    const p2 = await admin.reports.profit.margin({
      fromDate: '2026-06-13T00:00:00.000Z',
      toDate: '2026-06-13T23:59:59.999Z',
      limit: 50,
    });
    const p12 = await admin.reports.profit.margin({
      fromDate: '2026-06-12T00:00:00.000Z',
      toDate: '2026-06-13T23:59:59.999Z',
      limit: 50,
    });

    // Día 1 tarjeta puramente sin costo con comisión 300: costedFees = 0, netProfit = 0
    const cardRow = p1.byPaymentMethod.find(r => r.method === 'card');
    expect(cardRow).toMatchObject({
      revenue: 6000,
      costedRevenue: 0,
      uncostedRevenue: 6000,
      fees: 300,
      costedFees: 0,
      netProfit: 0,
    });

    // Filtro por paymentMethod en pago mixto conserva centavos e incrementa uncostedLineCount
    const p1Card = await admin.reports.profit.margin({
      fromDate: '2026-06-12T00:00:00.000Z',
      toDate: '2026-06-12T23:59:59.999Z',
      paymentMethod: 'card',
      limit: 50,
    });
    expect(p1Card.summary).toMatchObject({
      revenue: 6000,
      costedRevenue: 0,
      uncostedRevenue: 6000,
      fees: 300,
      costedFees: 0,
      netProfit: 0,
      uncostedLineCount: 1,
    });

    // Día 2 solo devolución sin costo: grossMarginPct null y en uncostedProducts
    expect(p2.summary).toMatchObject({
      revenue: -3000,
      costedRevenue: 0,
      uncostedRevenue: -3000,
    });
    expect(p2.products[0]?.grossMarginPct).toBeNull();
    expect(p2.uncostedProducts.map(r => r.productId)).toEqual([panela.id]);

    // Aditividad exacta Period(1) + Period(2) === Period(1..2)
    expect(roundMoney(p1.summary.uncostedRevenue + p2.summary.uncostedRevenue)).toBe(
      p12.summary.uncostedRevenue
    );
    expect(roundMoney(p1.summary.costedRevenue + p2.summary.costedRevenue)).toBe(
      p12.summary.costedRevenue
    );

    // Ticket mixto con comisión de tarjeta: solo prorratea comisión sobre ingresos con costo
    const day3 = '2026-06-14T14:00:00.000Z';
    const mixedSaleId = nanoid();
    db.insert(sales)
      .values({
        id: mixedSaleId,
        tenantId,
        cashSessionId: sessionId,
        createdBy: userId,
        saleNumber: 'vta-mix-fee',
        status: 'completed',
        paymentMethod: 'card',
        paymentStatus: 'paid',
        subtotal: 20000,
        taxAmount: 0,
        discountAmount: 0,
        total: 20000,
        createdAt: day3,
        checkoutCompletedAt: day3,
        updatedAt: day3,
      })
      .run();
    db.insert(saleItems)
      .values([
        {
          id: nanoid(),
          saleId: mixedSaleId,
          productId: arroz.id,
          quantity: 10,
          unitPrice: 1000,
          unitId,
          unitEquivalence: 1,
          costAtSale: 800,
          zeroCostConfirmed: false,
          total: 10000,
          taxAmount: 0,
        },
        {
          id: nanoid(),
          saleId: mixedSaleId,
          productId: panela.id,
          quantity: 10,
          unitPrice: 1000,
          unitId,
          unitEquivalence: 1,
          costAtSale: 0,
          zeroCostConfirmed: false,
          total: 10000,
          taxAmount: 0,
        },
      ])
      .run();
    db.insert(salePayments)
      .values({
        id: nanoid(),
        tenantId,
        saleId: mixedSaleId,
        method: 'card',
        amount: 20000,
        feeAmount: 600,
        createdAt: day3,
      })
      .run();

    const p3 = await admin.reports.profit.margin({
      fromDate: '2026-06-14T00:00:00.000Z',
      toDate: '2026-06-14T23:59:59.999Z',
      limit: 50,
    });
    expect(p3.summary).toMatchObject({
      revenue: 20000,
      costedRevenue: 10000,
      uncostedRevenue: 10000,
      cogs: 8000,
      grossProfit: 2000,
      fees: 600,
      costedFees: 300,
      netProfit: 1700,
      netMarginPct: 17,
    });
  });

  it('no marca como sin costo líneas fraccionadas cuyo COGS redondea a cero y maneja combos de servicio', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    // Línea con costAtSale > 0 pero cogsCostCents = 0 (redondeo de cantidad diminuta)
    const specias = await criticalCaller().products.create({
      name: 'Especia Fraccionada',
      sku: 'sku-especia-frac',
      price: 100,
      cost: 50,
      initialCost: 50,
      stock: 10,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 100, isBase: true }],
    });
    const day4 = '2026-06-15T14:00:00.000Z';
    const sessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: sessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Frac',
        status: 'closed',
        openingFloat: 0,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 100,
        openedAt: day4,
        closedAt: day4,
        createdAt: day4,
        updatedAt: day4,
      })
      .run();
    const fracSaleId = nanoid();
    db.insert(sales)
      .values({
        id: fracSaleId,
        tenantId,
        cashSessionId: sessionId,
        createdBy: userId,
        saleNumber: 'vta-frac-1',
        status: 'completed',
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        subtotal: 100,
        taxAmount: 0,
        discountAmount: 0,
        total: 100,
        createdAt: day4,
        checkoutCompletedAt: day4,
        updatedAt: day4,
      })
      .run();
    db.insert(saleItems)
      .values({
        id: nanoid(),
        saleId: fracSaleId,
        productId: specias.id,
        quantity: 0.0001,
        unitPrice: 1000000,
        unitId,
        unitEquivalence: 1,
        costAtSale: 50,
        inventoryCostCents: 0,
        cogsCostCents: 0,
        zeroCostConfirmed: false,
        total: 100,
        taxAmount: 0,
      })
      .run();

    const fracReport = await admin.reports.profit.margin({
      fromDate: '2026-06-15T00:00:00.000Z',
      toDate: '2026-06-15T23:59:59.999Z',
      limit: 50,
    });
    expect(fracReport.summary.uncostedRevenue).toBe(0);
    expect(fracReport.summary.costedRevenue).toBe(100);

    // Combo de solo servicios con componentes en costo 0 confirmado congela zeroCostConfirmed = true
    const svcZero = await criticalCaller().products.create({
      name: 'Servicio Cero Confirmado',
      sku: 'sku-svc-zero',
      price: 2000,
      cost: 0,
      zeroCostConfirmed: true,
      initialCost: 0,
      stock: 0,
      tracksStock: false,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 2000, isBase: true }],
    });
    const comboSvc = await criticalCaller().products.create({
      name: 'Combo Servicios Cero',
      sku: 'sku-combo-svc',
      price: 3000,
      cost: 0,
      zeroCostConfirmed: false,
      initialCost: 0,
      stock: 0,
      tracksStock: false,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 3000, isBase: true }],
    });
    db.insert(productBundleComponents)
      .values({
        id: nanoid(),
        tenantId,
        bundleProductId: comboSvc.id,
        componentProductId: svcZero.id,
        quantity: 1,
        createdAt: day4,
        updatedAt: day4,
      })
      .run();

    await criticalCaller().cashSessions.open({
      registerName: 'Caja Combo',
      openingFloat: 0,
      denominations: [],
    });
    const comboSale = await criticalCaller().sales.create({
      paymentMethod: 'cash',
      items: [{ productId: comboSvc.id, unitId, quantity: 1, unitPrice: 3000, discount: 0 }],
    });
    const day5 = '2026-06-16T14:00:00.000Z';
    db.update(sales)
      .set({ createdAt: day5, checkoutCompletedAt: day5 })
      .where(eq(sales.id, comboSale.id))
      .run();
    await criticalCaller().cashSessions.close({
      actualCount: 3000,
      denominations: [{ value: 1000, count: 3 }],
    });

    const comboReport = await admin.reports.profit.margin({
      fromDate: '2026-06-16T00:00:00.000Z',
      toDate: '2026-06-16T23:59:59.999Z',
      limit: 50,
    });
    expect(comboReport.summary.uncostedRevenue).toBe(0);
    expect(comboReport.summary.grossMarginPct).toBe(100);

    // El filtro missingCost excluye combos con product_bundle_components y oculta zeroCostConfirmed a cajeros
    const filteredAdmin = await admin.products.list({ page: 1, perPage: 200, missingCost: true });
    expect(filteredAdmin.items.some(p => p.id === comboSvc.id)).toBe(false);
    expect(filteredAdmin.items.some(p => p.id === svcZero.id)).toBe(false);
    expect(filteredAdmin.items.some(p => p.sku === 'sku-panela-nocost')).toBe(true);

    const cashier = appRouter.createCaller(buildContext('cashier'));
    const listedCashier = await cashier.products.list({ page: 1, perPage: 200, missingCost: true });
    expect(listedCashier.items.some(p => p.sku === 'sku-arroz-base')).toBe(true);
    expect(listedCashier.items[0]?.zeroCostConfirmed).toBeNull();
  });

  it('reporta margen nulo en cierre del día cuando todas las ventas del día carecen de costo y refleja mermas sin ingreso costeado', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const uncosted = await criticalCaller().products.create({
      name: 'Producto Día Sin Costo',
      sku: 'sku-dia-nocost',
      price: 5000,
      cost: 0,
      initialCost: 0,
      stock: 20,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 5000, isBase: true }],
    });

    const day6 = '2026-06-17T14:00:00.000Z';
    const sessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: sessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Sin Costo',
        status: 'closed',
        openingFloat: 0,
        openingCountDenominations: [],
        expectedBalance: 10000,
        actualCount: 10000,
        openedAt: day6,
        closedAt: day6,
        createdAt: day6,
        updatedAt: day6,
      })
      .run();
    const saleId = nanoid();
    db.insert(sales)
      .values({
        id: saleId,
        tenantId,
        cashSessionId: sessionId,
        createdBy: userId,
        saleNumber: 'vta-dia-nc',
        status: 'completed',
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        subtotal: 10000,
        taxAmount: 0,
        discountAmount: 0,
        total: 10000,
        createdAt: day6,
        checkoutCompletedAt: day6,
        updatedAt: day6,
      })
      .run();
    db.insert(saleItems)
      .values({
        id: nanoid(),
        saleId,
        productId: uncosted.id,
        quantity: 2,
        unitPrice: 5000,
        unitId,
        unitEquivalence: 1,
        costAtSale: 0,
        zeroCostConfirmed: false,
        total: 10000,
        taxAmount: 0,
      })
      .run();
    db.insert(inventoryMovements)
      .values({
        id: nanoid(),
        tenantId,
        productId: uncosted.id,
        siteId,
        type: 'adjustment',
        quantity: 1,
        previousStock: 18,
        newStock: 17,
        cogsValueDeltaCents: -150000,
        inventoryValueDeltaCents: -150000,
        notes: 'Producto dañado',
        createdBy: userId,
        createdAt: day6,
      })
      .run();

    const dayClose = computeDayCloseSummary(db, {
      tenantId,
      sessionId,
      viewerUserId: userId,
      includeProfit: true,
      canViewAnyCashierSession: true,
    });
    expect(dayClose.margin).toEqual({
      grossProfit: null,
      grossMarginPct: null,
      uncostedRevenue: 10000,
    });
    expect(dayClose.topProducts[0]).toMatchObject({
      productId: uncosted.id,
      grossProfit: null,
      grossMarginPct: null,
    });

    const report = await admin.reports.profit.margin({
      fromDate: '2026-06-17T00:00:00.000Z',
      toDate: '2026-06-17T23:59:59.999Z',
      limit: 50,
    });
    expect(report.inventoryShrinkage).toMatchObject({
      totalCost: 1500,
      commercialGrossProfit: 0,
      commercialGrossMarginPct: 0,
      netMerchandiseProfit: -1500,
      netMerchandiseMarginPct: 0,
    });
  });

  it('advierte en la importación de productos sobre filas con costo vacío sin bloquear su creación', async () => {
    const admin = appRouter.createCaller(buildContext('admin'));
    const preview = await admin.launchMigration.previewProducts({
      dataMode: 'real',
      decimalFormat: 'dot',
      sourceName: 'catalogo.csv',
      rows: [
        {
          rowNumber: 2,
          values: { name: 'Café Importado', sku: 'imp-cafe-1', price: '4000', cost: '2500' },
        },
        {
          rowNumber: 3,
          values: { name: 'Sal Importada', sku: 'imp-sal-1', price: '1200', cost: '' },
        },
      ],
    });

    expect(preview.summary).toMatchObject({
      total: 2,
      ready: 2,
      duplicates: 0,
      invalid: 0,
      missingCost: 1,
    });
    expect(preview.rows[0]?.warnings).toEqual([]);
    expect(preview.rows[1]).toMatchObject({
      status: 'ready',
      issues: [],
      warnings: [{ code: 'missing_cost', field: 'cost' }],
    });

    const committed = await criticalCaller().launchMigration.importProducts({
      dataMode: 'real',
      decimalFormat: 'dot',
      previewHash: preview.previewHash,
      confirmedRealData: true,
      sourceName: 'catalogo.csv',
      rows: [
        {
          rowNumber: 2,
          values: { name: 'Café Importado', sku: 'imp-cafe-1', price: '4000', cost: '2500' },
        },
        {
          rowNumber: 3,
          values: { name: 'Sal Importada', sku: 'imp-sal-1', price: '1200', cost: '' },
        },
      ],
    });
    expect(committed.summary.imported).toBe(2);
    const createdSal = await admin.products.getById({ id: committed.importedRows[1]!.productId });
    expect(createdSal.cost).toBe(0);
    expect(createdSal.zeroCostConfirmed).toBe(false);
  });

  it('conserva byPaymentMethod y byPaymentChannel cuando una devolución entre períodos en pago mixto deja revenue=0 en un medio', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const confirmedZero = await criticalCaller().products.create({
      name: 'Servicio Confirmado Cero Split',
      sku: 'sku-split-zero-ok',
      price: 100,
      cost: 0,
      zeroCostConfirmed: true,
      initialCost: 0,
      stock: 10,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 100, isBase: true }],
    });
    const uncosted = await criticalCaller().products.create({
      name: 'Producto Sin Costo Split',
      sku: 'sku-split-nocost',
      price: 100,
      cost: 0,
      zeroCostConfirmed: false,
      initialCost: 0,
      stock: 10,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 100, isBase: true }],
    });

    const day1 = '2026-07-01T14:00:00.000Z';
    const day2 = '2026-07-02T14:00:00.000Z';
    const sessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: sessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Split Conservacion',
        status: 'closed',
        openingFloat: 0,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 100,
        openedAt: day1,
        closedAt: day1,
        createdAt: day1,
        updatedAt: day1,
      })
      .run();

    const saleId = nanoid();
    const confirmedItemId = nanoid();
    const uncostedItemId = nanoid();
    const cardPaymentId = nanoid();
    const cashPaymentId = nanoid();
    db.insert(sales)
      .values({
        id: saleId,
        tenantId,
        cashSessionId: sessionId,
        createdBy: userId,
        saleNumber: 'vta-split-cons',
        status: 'completed',
        paymentMethod: 'card',
        paymentStatus: 'paid',
        subtotal: 200,
        taxAmount: 0,
        discountAmount: 0,
        total: 200,
        createdAt: day1,
        checkoutCompletedAt: day1,
        updatedAt: day1,
      })
      .run();
    db.insert(saleItems)
      .values([
        {
          id: confirmedItemId,
          saleId,
          productId: confirmedZero.id,
          quantity: 1,
          unitPrice: 100,
          unitId,
          unitEquivalence: 1,
          costAtSale: 0,
          zeroCostConfirmed: true,
          total: 100,
          taxAmount: 0,
        },
        {
          id: uncostedItemId,
          saleId,
          productId: uncosted.id,
          quantity: 1,
          unitPrice: 100,
          unitId,
          unitEquivalence: 1,
          costAtSale: 0,
          zeroCostConfirmed: false,
          total: 100,
          taxAmount: 0,
        },
      ])
      .run();
    db.insert(salePayments)
      .values([
        {
          id: cardPaymentId,
          tenantId,
          saleId,
          method: 'card',
          amount: 100,
          feeAmount: 3,
          createdAt: day1,
        },
        {
          id: cashPaymentId,
          tenantId,
          saleId,
          method: 'cash',
          amount: 100,
          feeAmount: 0,
          createdAt: day1,
        },
      ])
      .run();

    const returnId = nanoid();
    db.insert(saleReturns)
      .values({
        id: returnId,
        tenantId,
        saleId,
        reason: 'Devolución línea sin costo',
        subtotal: 100,
        refundAmount: 100,
        createdBy: userId,
        createdAt: day2,
      })
      .run();
    db.insert(saleReturnItems)
      .values({
        id: nanoid(),
        tenantId,
        saleReturnId: returnId,
        saleItemId: uncostedItemId,
        productId: uncosted.id,
        productNameSnapshot: uncosted.name,
        quantity: 1,
        unitEquivalence: 1,
        baseQuantity: 1,
        unitPrice: 100,
        total: 100,
        taxAmount: 0,
        costAmount: 0,
      })
      .run();
    db.insert(saleReturnPaymentAllocations)
      .values({
        id: nanoid(),
        tenantId,
        saleReturnId: returnId,
        salePaymentId: cashPaymentId,
        originalMethod: 'cash',
        destination: 'cash',
        amount: 100,
        createdAt: day2,
      })
      .run();

    const day2Report = await admin.reports.profit.margin({
      fromDate: '2026-07-02T00:00:00.000Z',
      toDate: '2026-07-02T23:59:59.999Z',
      limit: 50,
    });

    const cardMethod = day2Report.byPaymentMethod.find(row => row.method === 'card');
    const cashMethod = day2Report.byPaymentMethod.find(row => row.method === 'cash');
    expect(cardMethod).toMatchObject({
      method: 'card',
      revenue: 0,
      costedRevenue: 50,
      uncostedRevenue: -50,
      fees: 0,
      costedFees: 1.5,
      grossProfit: 50,
      netProfit: 48.5,
    });
    expect(cashMethod).toMatchObject({
      method: 'cash',
      revenue: -100,
      costedRevenue: -50,
      uncostedRevenue: -50,
      fees: 0,
      costedFees: 0,
      grossProfit: -50,
      netProfit: -50,
    });

    const sumMethods = (pick: (row: (typeof day2Report.byPaymentMethod)[number]) => number) =>
      roundMoney(day2Report.byPaymentMethod.reduce((acc, row) => acc + pick(row), 0));
    const sumChannels = (pick: (row: (typeof day2Report.byPaymentChannel)[number]) => number) =>
      roundMoney(day2Report.byPaymentChannel.reduce((acc, row) => acc + pick(row), 0));

    expect(sumMethods(r => r.revenue)).toBe(day2Report.summary.revenue);
    expect(sumMethods(r => r.costedRevenue)).toBe(day2Report.summary.costedRevenue);
    expect(sumMethods(r => r.uncostedRevenue)).toBe(day2Report.summary.uncostedRevenue);
    expect(sumMethods(r => r.costedFees)).toBe(day2Report.summary.costedFees);
    expect(sumMethods(r => r.grossProfit)).toBe(day2Report.summary.grossProfit);
    expect(sumMethods(r => r.netProfit)).toBe(day2Report.summary.netProfit);

    expect(sumChannels(r => r.revenue)).toBe(day2Report.summary.revenue);
    expect(sumChannels(r => r.costedRevenue)).toBe(day2Report.summary.costedRevenue);
    expect(sumChannels(r => r.uncostedRevenue)).toBe(day2Report.summary.uncostedRevenue);
    expect(sumChannels(r => r.costedFees)).toBe(day2Report.summary.costedFees);
    expect(sumChannels(r => r.grossProfit)).toBe(day2Report.summary.grossProfit);
    expect(sumChannels(r => r.netProfit)).toBe(day2Report.summary.netProfit);
  });

  it('trata como sin costo un combo mixto con un componente costeado y otro sin costo, excluyendo costo parcial e igual en devolución parcial', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const costedComp = await criticalCaller().products.create({
      name: 'Componente Costeado',
      sku: 'sku-comp-500',
      price: 1000,
      cost: 500,
      initialCost: 500,
      stock: 20,
      tracksStock: true,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });
    const uncostedComp = await criticalCaller().products.create({
      name: 'Componente Sin Costo',
      sku: 'sku-comp-0-nc',
      price: 1000,
      cost: 0,
      zeroCostConfirmed: false,
      initialCost: 0,
      stock: 20,
      tracksStock: true,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });
    const confirmedZeroComp = await criticalCaller().products.create({
      name: 'Componente Cero Confirmado',
      sku: 'sku-comp-0-ok',
      price: 1000,
      cost: 0,
      zeroCostConfirmed: true,
      initialCost: 0,
      stock: 20,
      tracksStock: true,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1000, isBase: true }],
    });
    const mixedUncostedBundle = await criticalCaller().products.create({
      name: 'Combo Mixto Sin Costo',
      sku: 'sku-combo-mix-nc',
      price: 2000,
      cost: 0,
      tracksStock: false,
      stock: 0,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 2000, isBase: true }],
    });
    const mixedConfirmedBundle = await criticalCaller().products.create({
      name: 'Combo Mixto Cero Confirmado',
      sku: 'sku-combo-mix-ok',
      price: 2000,
      cost: 0,
      tracksStock: false,
      stock: 0,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 2000, isBase: true }],
    });

    await criticalCaller().products.setBundleComponents({
      productId: mixedUncostedBundle.id,
      components: [
        { componentProductId: costedComp.id, quantity: 1 },
        { componentProductId: uncostedComp.id, quantity: 1 },
      ],
    });
    await criticalCaller().products.setBundleComponents({
      productId: mixedConfirmedBundle.id,
      components: [
        { componentProductId: costedComp.id, quantity: 1 },
        { componentProductId: confirmedZeroComp.id, quantity: 1 },
      ],
    });

    await criticalCaller().cashSessions.open({
      registerName: 'Caja Combo Mixto',
      openingFloat: 0,
      denominations: [],
    });
    const saleMixed = await criticalCaller().sales.create({
      paymentMethod: 'cash',
      items: [
        { productId: mixedUncostedBundle.id, unitId, quantity: 2, unitPrice: 2000, discount: 0 },
        { productId: mixedConfirmedBundle.id, unitId, quantity: 1, unitPrice: 2000, discount: 0 },
      ],
    });
    const day1 = '2026-07-05T14:00:00.000Z';
    db.update(sales)
      .set({ createdAt: day1, checkoutCompletedAt: day1 })
      .where(eq(sales.id, saleMixed.id))
      .run();

    const saleItemUncosted = db
      .select()
      .from(saleItems)
      .where(
        and(eq(saleItems.saleId, saleMixed.id), eq(saleItems.productId, mixedUncostedBundle.id))
      )
      .get()!;
    await criticalCaller().sales.returnSale({
      id: saleMixed.id,
      reason: 'Devolución parcial combo mixto',
      items: [{ saleItemId: saleItemUncosted.id, quantity: 1 }],
    });
    const saleReturnRow = db
      .select()
      .from(saleReturns)
      .where(eq(saleReturns.saleId, saleMixed.id))
      .get()!;
    const day2 = '2026-07-06T14:00:00.000Z';
    db.update(saleReturns)
      .set({ createdAt: day2 })
      .where(eq(saleReturns.id, saleReturnRow.id))
      .run();
    db.update(saleReturnPaymentAllocations)
      .set({ createdAt: day2 })
      .where(eq(saleReturnPaymentAllocations.saleReturnId, saleReturnRow.id))
      .run();

    await criticalCaller().cashSessions.close({
      actualCount: 4000,
      denominations: [{ value: 1000, count: 4 }],
    });

    const reportDay1 = await admin.reports.profit.margin({
      fromDate: '2026-07-05T00:00:00.000Z',
      toDate: '2026-07-05T23:59:59.999Z',
      limit: 50,
    });
    expect(reportDay1.summary).toMatchObject({
      revenue: 6000,
      costedRevenue: 2000,
      uncostedRevenue: 4000,
      cogs: 500,
      grossProfit: 1500,
      grossMarginPct: 75,
      uncostedLineCount: 1,
      uncostedProductCount: 1,
    });
    expect(reportDay1.losingProducts).toHaveLength(0);
    expect(reportDay1.uncostedProducts.map(p => p.productId)).toEqual([mixedUncostedBundle.id]);
    expect(reportDay1.products.find(p => p.productId === mixedUncostedBundle.id)).toMatchObject({
      revenue: 4000,
      costedRevenue: 0,
      uncostedRevenue: 4000,
      cogs: 0,
      grossProfit: 0,
      grossMarginPct: null,
    });
    expect(reportDay1.products.find(p => p.productId === mixedConfirmedBundle.id)).toMatchObject({
      revenue: 2000,
      costedRevenue: 2000,
      uncostedRevenue: 0,
      cogs: 500,
      grossProfit: 1500,
      grossMarginPct: 75,
    });

    const reportDay2 = await admin.reports.profit.margin({
      fromDate: '2026-07-06T00:00:00.000Z',
      toDate: '2026-07-06T23:59:59.999Z',
      limit: 50,
    });
    expect(reportDay2.summary).toMatchObject({
      revenue: -2000,
      costedRevenue: 0,
      uncostedRevenue: -2000,
      cogs: 0,
      grossProfit: 0,
    });
    expect(reportDay2.products.find(p => p.productId === mixedUncostedBundle.id)).toMatchObject({
      revenue: -2000,
      costedRevenue: 0,
      uncostedRevenue: -2000,
      cogs: 0,
      grossProfit: 0,
      grossMarginPct: null,
    });

    const reportBoth = await admin.reports.profit.margin({
      fromDate: '2026-07-05T00:00:00.000Z',
      toDate: '2026-07-06T23:59:59.999Z',
      limit: 50,
    });
    expect(reportBoth.summary).toMatchObject({
      revenue: roundMoney(reportDay1.summary.revenue + reportDay2.summary.revenue),
      costedRevenue: roundMoney(
        reportDay1.summary.costedRevenue + reportDay2.summary.costedRevenue
      ),
      uncostedRevenue: roundMoney(
        reportDay1.summary.uncostedRevenue + reportDay2.summary.uncostedRevenue
      ),
      cogs: roundMoney(reportDay1.summary.cogs + reportDay2.summary.cogs),
      grossProfit: roundMoney(reportDay1.summary.grossProfit + reportDay2.summary.grossProfit),
    });
  });

  it('reporta margen nulo en reporte y cierre del día cuando ventas y devoluciones sin costo se compensan en cero', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const uncosted = await criticalCaller().products.create({
      name: 'Producto Neto Cero Sin Costo',
      sku: 'sku-neto-cero-nc',
      price: 100,
      cost: 0,
      zeroCostConfirmed: false,
      initialCost: 0,
      stock: 10,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 100, isBase: true }],
    });

    const day1 = '2026-07-10T14:00:00.000Z';
    const day2 = '2026-07-11T14:00:00.000Z';
    const session1Id = nanoid();
    const session2Id = nanoid();
    db.insert(cashSessions)
      .values([
        {
          id: session1Id,
          tenantId,
          siteId,
          cashierId: userId,
          registerName: 'Caja Neto Cero D1',
          status: 'closed',
          openingFloat: 0,
          openingCountDenominations: [],
          expectedBalance: 100,
          actualCount: 100,
          openedAt: day1,
          closedAt: day1,
          createdAt: day1,
          updatedAt: day1,
        },
        {
          id: session2Id,
          tenantId,
          siteId,
          cashierId: userId,
          registerName: 'Caja Neto Cero D2',
          status: 'closed',
          openingFloat: 0,
          openingCountDenominations: [],
          expectedBalance: 0,
          actualCount: 0,
          openedAt: day2,
          closedAt: day2,
          createdAt: day2,
          updatedAt: day2,
        },
      ])
      .run();

    const sale1Id = nanoid();
    const sale1ItemId = nanoid();
    const sale2Id = nanoid();
    db.insert(sales)
      .values([
        {
          id: sale1Id,
          tenantId,
          cashSessionId: session1Id,
          createdBy: userId,
          saleNumber: 'vta-net0-d1',
          status: 'completed',
          paymentMethod: 'cash',
          paymentStatus: 'paid',
          subtotal: 100,
          taxAmount: 0,
          discountAmount: 0,
          total: 100,
          createdAt: day1,
          checkoutCompletedAt: day1,
          updatedAt: day1,
        },
        {
          id: sale2Id,
          tenantId,
          cashSessionId: session2Id,
          createdBy: userId,
          saleNumber: 'vta-net0-d2',
          status: 'completed',
          paymentMethod: 'cash',
          paymentStatus: 'paid',
          subtotal: 100,
          taxAmount: 0,
          discountAmount: 0,
          total: 100,
          createdAt: day2,
          checkoutCompletedAt: day2,
          updatedAt: day2,
        },
      ])
      .run();
    db.insert(saleItems)
      .values([
        {
          id: sale1ItemId,
          saleId: sale1Id,
          productId: uncosted.id,
          quantity: 1,
          unitPrice: 100,
          unitId,
          unitEquivalence: 1,
          costAtSale: 0,
          zeroCostConfirmed: false,
          total: 100,
          taxAmount: 0,
        },
        {
          id: nanoid(),
          saleId: sale2Id,
          productId: uncosted.id,
          quantity: 1,
          unitPrice: 100,
          unitId,
          unitEquivalence: 1,
          costAtSale: 0,
          zeroCostConfirmed: false,
          total: 100,
          taxAmount: 0,
        },
      ])
      .run();

    const returnId = nanoid();
    db.insert(saleReturns)
      .values({
        id: returnId,
        tenantId,
        saleId: sale1Id,
        reason: 'Devolución compensada',
        subtotal: 100,
        refundAmount: 100,
        createdBy: userId,
        createdAt: day2,
      })
      .run();
    db.insert(saleReturnItems)
      .values({
        id: nanoid(),
        tenantId,
        saleReturnId: returnId,
        saleItemId: sale1ItemId,
        productId: uncosted.id,
        productNameSnapshot: uncosted.name,
        quantity: 1,
        unitEquivalence: 1,
        baseQuantity: 1,
        unitPrice: 100,
        total: 100,
        taxAmount: 0,
        costAmount: 0,
      })
      .run();

    const day2Report = await admin.reports.profit.margin({
      fromDate: '2026-07-11T00:00:00.000Z',
      toDate: '2026-07-11T23:59:59.999Z',
      limit: 50,
    });
    expect(day2Report.summary).toMatchObject({
      revenue: 0,
      costedRevenue: 0,
      uncostedRevenue: 0,
      uncostedLineCount: 1,
      uncostedProductCount: 1,
      cogs: 0,
    });
    expect(day2Report.products[0]).toMatchObject({
      productId: uncosted.id,
      grossProfit: 0,
      grossMarginPct: null,
      uncostedLineCount: 1,
    });
    expect(day2Report.byPaymentMethod[0]).toMatchObject({
      method: 'cash',
      revenue: 0,
      costedRevenue: 0,
      uncostedRevenue: 0,
      uncostedLineCount: 2,
      cogs: 0,
      grossProfit: 0,
    });
    expect(day2Report.byPaymentChannel[0]).toMatchObject({
      channelKey: 'cash',
      method: 'cash',
      revenue: 0,
      costedRevenue: 0,
      uncostedRevenue: 0,
      uncostedLineCount: 2,
      cogs: 0,
      grossProfit: 0,
    });
    expect(isPurelyUncostedRow(day2Report.byPaymentMethod[0]!)).toBe(true);
    expect(isPurelyUncostedRow(day2Report.byPaymentChannel[0]!)).toBe(true);

    const dayClose = computeDayCloseSummary(db, {
      tenantId,
      sessionId: session2Id,
      viewerUserId: userId,
      includeProfit: true,
      canViewAnyCashierSession: true,
    });
    expect(dayClose.margin).toEqual({
      grossProfit: null,
      grossMarginPct: null,
      uncostedRevenue: 0,
    });
    expect(dayClose.topProducts[0]).toMatchObject({
      productId: uncosted.id,
      grossProfit: null,
      grossMarginPct: null,
    });
  });

  it('clasifica como sin costo un combo mixto con componente de stock costeado y servicio sin costo no confirmado', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const stockComp = await criticalCaller().products.create({
      name: 'Componente Stock 1000',
      sku: 'sku-mix-ns-stock',
      price: 1500,
      cost: 1000,
      initialCost: 1000,
      stock: 10,
      tracksStock: true,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1500, isBase: true }],
    });
    const uncostedService = await criticalCaller().products.create({
      name: 'Servicio Sin Costo No Confirmado',
      sku: 'sku-mix-ns-0-nc',
      price: 1500,
      cost: 0,
      zeroCostConfirmed: false,
      tracksStock: false,
      stock: 0,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1500, isBase: true }],
    });
    const confirmedZeroService = await criticalCaller().products.create({
      name: 'Servicio Cero Confirmado',
      sku: 'sku-mix-ns-0-ok',
      price: 1500,
      cost: 0,
      zeroCostConfirmed: true,
      tracksStock: false,
      stock: 0,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 1500, isBase: true }],
    });
    const uncostedCombo = await criticalCaller().products.create({
      name: 'Combo Stock + Servicio Sin Costo',
      sku: 'sku-combo-stock-ns-nc',
      price: 3000,
      cost: 0,
      tracksStock: false,
      stock: 0,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 3000, isBase: true }],
    });
    const costedCombo = await criticalCaller().products.create({
      name: 'Combo Stock + Servicio Cero Confirmado',
      sku: 'sku-combo-stock-ns-ok',
      price: 3000,
      cost: 0,
      tracksStock: false,
      stock: 0,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 3000, isBase: true }],
    });

    await criticalCaller().products.setBundleComponents({
      productId: uncostedCombo.id,
      components: [
        { componentProductId: stockComp.id, quantity: 1 },
        { componentProductId: uncostedService.id, quantity: 1 },
      ],
    });
    await criticalCaller().products.setBundleComponents({
      productId: costedCombo.id,
      components: [
        { componentProductId: stockComp.id, quantity: 1 },
        { componentProductId: confirmedZeroService.id, quantity: 1 },
      ],
    });

    await criticalCaller().cashSessions.open({
      registerName: 'Caja Combo Servicio Mixto',
      openingFloat: 0,
      denominations: [],
    });
    const sale = await criticalCaller().sales.create({
      paymentMethod: 'cash',
      items: [
        { productId: uncostedCombo.id, unitId, quantity: 1, unitPrice: 3000, discount: 0 },
        { productId: costedCombo.id, unitId, quantity: 1, unitPrice: 3000, discount: 0 },
      ],
    });
    const day1 = '2026-07-15T14:00:00.000Z';
    db.update(sales)
      .set({ createdAt: day1, checkoutCompletedAt: day1 })
      .where(eq(sales.id, sale.id))
      .run();

    const uncostedSaleItem = db
      .select()
      .from(saleItems)
      .where(and(eq(saleItems.saleId, sale.id), eq(saleItems.productId, uncostedCombo.id)))
      .get()!;
    expect(uncostedSaleItem.cogsCostCents).toBe(0);
    expect(uncostedSaleItem.costAtSale).toBe(0);
    expect(uncostedSaleItem.zeroCostConfirmed).toBe(false);

    // Solo el componente de stock queda en sale_item_bundle_components para reponer inventario en devoluciones.
    const uncostedSnaps = db
      .select()
      .from(saleItemBundleComponents)
      .where(eq(saleItemBundleComponents.saleItemId, uncostedSaleItem.id))
      .all();
    expect(uncostedSnaps).toHaveLength(1);
    expect(uncostedSnaps[0]?.componentProductId).toBe(stockComp.id);
    expect(uncostedSnaps[0]?.cogsCostCents).toBe(100_000);
    expect(getProductStockTotal(db, tenantId, stockComp.id)).toBe(8);

    const reportDay1 = await admin.reports.profit.margin({
      fromDate: '2026-07-15T00:00:00.000Z',
      toDate: '2026-07-15T23:59:59.999Z',
      limit: 50,
    });
    expect(reportDay1.summary).toMatchObject({
      revenue: 6000,
      costedRevenue: 3000,
      uncostedRevenue: 3000,
      cogs: 1000,
      grossProfit: 2000,
      grossMarginPct: 66.67,
      uncostedLineCount: 1,
      uncostedProductCount: 1,
    });
    expect(reportDay1.products.find(p => p.productId === uncostedCombo.id)).toMatchObject({
      revenue: 3000,
      costedRevenue: 0,
      uncostedRevenue: 3000,
      cogs: 0,
      grossProfit: 0,
      grossMarginPct: null,
    });
    expect(reportDay1.products.find(p => p.productId === costedCombo.id)).toMatchObject({
      revenue: 3000,
      costedRevenue: 3000,
      uncostedRevenue: 0,
      cogs: 1000,
      grossProfit: 2000,
      grossMarginPct: 66.67,
    });

    // Devolver el combo sin costo repone el stock del componente sin restar COGS al reporte.
    await criticalCaller().sales.returnSale({
      id: sale.id,
      reason: 'Devolución combo servicio sin costo',
      items: [{ saleItemId: uncostedSaleItem.id, quantity: 1 }],
    });
    expect(getProductStockTotal(db, tenantId, stockComp.id)).toBe(9);
    const saleReturnRow = db
      .select()
      .from(saleReturns)
      .where(eq(saleReturns.saleId, sale.id))
      .get()!;
    const day2 = '2026-07-16T14:00:00.000Z';
    db.update(saleReturns)
      .set({ createdAt: day2 })
      .where(eq(saleReturns.id, saleReturnRow.id))
      .run();
    db.update(saleReturnPaymentAllocations)
      .set({ createdAt: day2 })
      .where(eq(saleReturnPaymentAllocations.saleReturnId, saleReturnRow.id))
      .run();

    await criticalCaller().cashSessions.close({
      actualCount: 3000,
      denominations: [{ value: 1000, count: 3 }],
    });

    const reportDay2 = await admin.reports.profit.margin({
      fromDate: '2026-07-16T00:00:00.000Z',
      toDate: '2026-07-16T23:59:59.999Z',
      limit: 50,
    });
    expect(reportDay2.summary).toMatchObject({
      revenue: -3000,
      costedRevenue: 0,
      uncostedRevenue: -3000,
      cogs: 0,
      grossProfit: 0,
    });
    expect(reportDay2.byPaymentMethod[0]).toMatchObject({
      method: 'cash',
      revenue: -3000,
      costedRevenue: 0,
      uncostedRevenue: -3000,
      uncostedLineCount: 1,
      cogs: 0,
    });
  });

  it('no cuenta uncostedLineCount al filtrar por medio de pago cuya participación sin costo redondea a $0 en pago mixto', async () => {
    const db = getDatabase();
    const admin = appRouter.createCaller(buildContext('admin'));

    const costed = await criticalCaller().products.create({
      name: 'Costeado 99.99',
      sku: 'sku-split-9999',
      price: 99.99,
      cost: 50,
      initialCost: 50,
      stock: 5,
      tracksStock: true,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 99.99, isBase: true }],
    });
    const uncosted = await criticalCaller().products.create({
      name: 'Sin Costo 0.01',
      sku: 'sku-split-0001',
      price: 0.01,
      cost: 0,
      zeroCostConfirmed: false,
      stock: 5,
      tracksStock: true,
      taxRate: 0,
      unitAssignments: [{ unitId, equivalence: 1, price: 0.01, isBase: true }],
    });

    const day = '2026-07-20T14:00:00.000Z';
    const sessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: sessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Split 0.01',
        openingFloat: 0,
        openingCountDenominations: [],
        status: 'closed',
        openedAt: day,
        closedAt: '2026-07-20T22:00:00.000Z',
        expectedBalance: 99.99,
        actualCount: 99.99,
        overShort: 0,
        createdAt: day,
        updatedAt: day,
      })
      .run();

    const saleId = nanoid();
    db.insert(sales)
      .values({
        id: saleId,
        tenantId,
        cashSessionId: sessionId,
        createdBy: userId,
        saleNumber: 'vta-split-0001',
        subtotal: 100,
        taxAmount: 0,
        discountAmount: 0,
        total: 100,
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        status: 'completed',
        createdAt: day,
        checkoutCompletedAt: day,
      })
      .run();
    db.insert(saleItems)
      .values([
        {
          id: nanoid(),
          saleId,
          productId: costed.id,
          quantity: 1,
          unitPrice: 99.99,
          unitId,
          unitEquivalence: 1,
          costAtSale: 50,
          zeroCostConfirmed: false,
          total: 99.99,
          taxAmount: 0,
        },
        {
          id: nanoid(),
          saleId,
          productId: uncosted.id,
          quantity: 1,
          unitPrice: 0.01,
          unitId,
          unitEquivalence: 1,
          costAtSale: 0,
          zeroCostConfirmed: false,
          total: 0.01,
          taxAmount: 0,
        },
      ])
      .run();
    db.insert(salePayments)
      .values([
        {
          id: nanoid(),
          tenantId,
          saleId,
          method: 'cash',
          amount: 99.99,
          feeAmount: 0,
          createdAt: day,
        },
        {
          id: nanoid(),
          tenantId,
          saleId,
          method: 'card',
          amount: 0.01,
          feeAmount: 0,
          createdAt: day,
        },
      ])
      .run();

    const cardReport = await admin.reports.profit.margin({
      fromDate: '2026-07-20T00:00:00.000Z',
      toDate: '2026-07-20T23:59:59.999Z',
      paymentMethod: 'card',
      limit: 50,
    });
    expect(cardReport.summary).toMatchObject({
      revenue: 0.01,
      costedRevenue: 0.01,
      uncostedRevenue: 0,
      uncostedLineCount: 0,
      uncostedProductCount: 0,
    });
    expect(cardReport.uncostedProducts).toEqual([]);
    expect(cardReport.products.some(p => p.productId === uncosted.id)).toBe(false);
    expect(cardReport.byPaymentMethod.find(r => r.method === 'card')?.uncostedLineCount).toBe(0);
    expect(cardReport.byPaymentMethod.find(r => r.method === 'cash')?.uncostedLineCount).toBe(1);

    const cashReport = await admin.reports.profit.margin({
      fromDate: '2026-07-20T00:00:00.000Z',
      toDate: '2026-07-20T23:59:59.999Z',
      paymentMethod: 'cash',
      limit: 50,
    });
    expect(cashReport.summary).toMatchObject({
      revenue: 99.99,
      costedRevenue: 99.98,
      uncostedRevenue: 0.01,
      uncostedLineCount: 1,
      uncostedProductCount: 1,
    });
    expect(cashReport.uncostedProducts.map(p => p.productId)).toEqual([uncosted.id]);
  });
});
