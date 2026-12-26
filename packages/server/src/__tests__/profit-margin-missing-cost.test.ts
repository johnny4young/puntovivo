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
  saleItems,
  salePayments,
  saleReturnItems,
  saleReturns,
  sales,
  sites,
  units,
  users,
} from '../db/schema.js';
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
});
