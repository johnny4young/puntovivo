/** Promociones en mesas: rondas, horario por ronda, combinación por categoría, cuentas divididas y precuenta. */
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { asc, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import {
  cashSessions,
  categories,
  companies,
  customers,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  inventoryBalances,
  productTaxComponents,
  products,
  restaurantChecks,
  restaurantRounds,
  restaurantServices,
  restaurantTables,
  saleItemTaxComponents,
  saleItems,
  saleReturnItems,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  unitXProduct,
  units,
  users,
  vatRates,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import {
  createPromotion,
  normalizeToUtcIso,
  quotePromotions,
  transitionPromotion,
  updatePromotion,
  type PromotionPricingLine,
  type PromotionRuleInput,
} from '../services/promotions.js';
import { legacyComponent } from '../services/tax-components.js';
import { quotePersistedDraftPromotions } from '../application/sales/promotion-quote.js';
import { buildRestaurantPrecheck } from '../services/restaurant/precheck.js';
import {
  resolveFiscalDocumentSnapshot,
  resolveLines,
} from '../services/fiscal/orchestrator/snapshots.js';
import { buildColombiaUbl21DraftXml } from '../services/fiscal/packs/co/ubl21-xml.js';
import {
  inferHistoricalPriceIncludesTax,
  toAdapterLines,
} from '../services/fiscal/orchestrator/tax-lines.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let adminId: string;
let siteId: string;
let baseUnitId: string;
let fresh: ReturnType<typeof makeFreshContextFactory>;

const manager = () => appRouter.createCaller(fresh({ role: 'manager' }));
const cashier = () => appRouter.createCaller(fresh({ role: 'cashier' }));

function baseRule(overrides: Partial<PromotionRuleInput> = {}): PromotionRuleInput {
  return {
    name: `Promo mesa ${nanoid(6)}`,
    ruleKind: 'percentage',
    discountPct: 10,
    discountAmount: null,
    buyQuantity: null,
    payQuantity: null,
    siteId: null,
    productId: null,
    categoryId: null,
    combineCategoryProducts: false,
    customerId: null,
    minQuantity: 1,
    startsAt: null,
    endsAt: null,
    scheduleDays: null,
    scheduleStartTime: null,
    scheduleEndTime: null,
    priority: 0,
    combinable: false,
    ...overrides,
  };
}

function activatePromo(overrides: Partial<PromotionRuleInput>) {
  const created = createPromotion(db, {
    tenantId,
    actorId: adminId,
    rule: baseRule(overrides),
  });
  return transitionPromotion(db, {
    tenantId,
    actorId: adminId,
    id: created.id,
    version: created.version,
    status: 'active',
  });
}

function pausePromo(promo: { id: string; version: number }) {
  return transitionPromotion(db, {
    tenantId,
    actorId: adminId,
    id: promo.id,
    version: promo.version,
    status: 'paused',
  });
}

async function createTable(name: string): Promise<string> {
  const id = nanoid();
  const now = new Date().toISOString();
  await db.insert(restaurantTables).values({
    id,
    tenantId,
    siteId,
    name,
    seatCount: 10,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  return id;
}

async function createCategory(name: string): Promise<string> {
  const id = nanoid();
  const now = new Date().toISOString();
  await db.insert(categories).values({
    id,
    tenantId,
    name,
    createdAt: now,
    updatedAt: now,
  });
  return id;
}

async function createProduct(args: {
  name: string;
  price: number;
  categoryId?: string | null;
  taxRate?: number;
}): Promise<string> {
  const id = nanoid();
  const now = new Date().toISOString();
  const taxRate = args.taxRate ?? 0;
  await db.insert(products).values({
    id,
    tenantId,
    name: args.name,
    sku: `rest-promo-${nanoid(8).toLowerCase()}`,
    categoryId: args.categoryId ?? null,
    price: args.price,
    price2: args.price,
    price3: args.price,
    cost: Math.round(args.price * 0.4),
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate,
    taxKind: 'iva',
    initialCost: Math.round(args.price * 0.4),
    minStock: 0,
    tracksStock: false,
    tracksLots: false,
    tracksSerials: false,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(unitXProduct).values({
    id: nanoid(),
    productId: id,
    unitId: baseUnitId,
    equivalence: 1,
    price: args.price,
    price2: args.price,
    price3: args.price,
    isBase: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(inventoryBalances).values({
    id: nanoid(),
    tenantId,
    siteId,
    productId: id,
    onHand: 100,
    createdAt: now,
    updatedAt: now,
  });
  return id;
}

async function createCustomer(name: string): Promise<string> {
  const id = nanoid();
  const now = new Date().toISOString();
  await db.insert(customers).values({
    id,
    tenantId,
    name,
    email: `cliente-${nanoid(6).toLowerCase()}@ejemplo.test`,
    createdAt: now,
    updatedAt: now,
  });
  return id;
}

function makePricingLine(
  overrides: Partial<PromotionPricingLine> & {
    lineKey: string;
    productId: string;
    unitPrice: number;
  }
): PromotionPricingLine {
  return {
    categoryId: null,
    quantity: 1,
    normalizedQuantity: overrides.quantity ?? 1,
    manualDiscountRate: 0,
    taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 0 })],
    tracksLots: false,
    ...overrides,
  };
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  db = getDatabase();
  const tenant = db.select().from(tenants).get()!;
  tenantId = tenant.id;
  const admin = db.select().from(users).where(eq(users.tenantId, tenantId)).get()!;
  adminId = admin.id;
  const site = db.select().from(sites).where(eq(sites.tenantId, tenantId)).get()!;
  siteId = site.id;
  const unit = db.select().from(units).where(eq(units.tenantId, tenantId)).get()!;
  baseUnitId = unit.id;

  const settings = (tenant.settings ?? {}) as Record<string, unknown>;
  await db
    .update(tenants)
    .set({
      settings: {
        ...settings,
        timezone: 'America/Bogota',
        currency: 'COP',
        priceIncludesTax: true,
        modules: {
          ...((settings.modules as Record<string, unknown> | undefined) ?? {}),
          'dine-in': true,
          kds: true,
          'tip-split': true,
        },
      },
    })
    .where(eq(tenants.id, tenantId));

  const reg = await registerDeviceService(db, {
    tenantId,
    userId: adminId,
    kind: 'web',
    name: 'Restaurante Promos Test',
    authorityRole: 'authority_node',
    pairedSiteId: siteId,
  });
  fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId: adminId,
    email: admin.email,
    deviceId: reg.deviceId,
    siteId,
  });

  const now = new Date().toISOString();
  await db.insert(cashSessions).values({
    id: nanoid(),
    tenantId,
    siteId,
    cashierId: adminId,
    registerName: 'Caja Restaurante Promos',
    openingFloat: 0,
    openingCountDenominations: [],
    expectedBalance: 0,
    status: 'open',
    openedAt: now,
    createdAt: now,
    updatedAt: now,
  });
});

afterAll(async () => {
  await server.close();
});

describe('Promociones en mesas (rondas, horario por ronda, combinación por categoría y precuenta)', () => {
  it('agrupa rondas del mismo producto para 2x1, respeta equivalencia de unidad y refleja ahorro en precuenta', async () => {
    const beerId = await createProduct({ name: 'Cerveza Artesanal', price: 8000 });
    const promo = activatePromo({
      name: 'Cerveza 2x1',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: beerId,
    });

    const tableSingle = await createTable(`Mesa Una Ronda ${nanoid(4)}`);
    const openedSingle = await cashier().restaurantServices.openCheck({
      tableId: tableSingle,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: beerId,
          unitId: baseUnitId,
          quantity: 2,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });

    const tableTwoRounds = await createTable(`Mesa Dos Rondas ${nanoid(4)}`);
    const openedTwo = await cashier().restaurantServices.openCheck({
      tableId: tableTwoRounds,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: beerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });
    const stateTwo = await cashier().restaurantServices.getTableState({ tableId: tableTwoRounds });
    const checkTwo = stateTwo.checks[0]!;
    await cashier().restaurantServices.addRound({
      tableId: tableTwoRounds,
      checkId: checkTwo.id,
      expectedCheckVersion: checkTwo.version,
      items: [
        {
          productId: beerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });

    const precheckTwo = await cashier().restaurantServices.getPrecheck({
      tableId: tableTwoRounds,
      tipPercent: 10,
    });
    expect(precheckTwo.baseTotal).toBe(8000);
    expect(precheckTwo.promotionDiscountAmount).toBe(8000);
    expect(precheckTwo.suggestedTipAmount).toBe(800);
    expect(precheckTwo.totalWithTip).toBe(8800);
    expect(precheckTwo.items.every(item => item.promotionDiscountAmount === 4000)).toBe(true);
    expect(
      precheckTwo.escposDocument.lines.some(line =>
        line.text.includes('Ahorro por promociones (ya incluido):')
      )
    ).toBe(true);

    await cashier().sales.resume({ saleId: openedSingle.id });
    await cashier().sales.resume({ saleId: openedTwo.id });
    const quoteSingle = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedSingle.id,
    });
    const quoteTwo = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedTwo.id,
    });

    expect(quoteSingle.total).toBe(8000);
    expect(quoteTwo.total).toBe(8000);
    expect(quoteTwo.promotionDiscountAmount).toBe(8000);
    expect(quoteTwo.lines.map(line => line.lineTotal)).toEqual([4000, 4000]);

    // Un six-pack (equivalencia 6) y una botella suelta (equivalencia 1) no se agrupan como 2x1.
    const mixedUnitsQuote = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: new Date().toISOString(),
      timezone: 'America/Bogota',
      lines: [
        makePricingLine({
          lineKey: 'sixpack',
          productId: beerId,
          quantity: 1,
          normalizedQuantity: 6,
          unitPrice: 42000,
        }),
        makePricingLine({
          lineKey: 'single',
          productId: beerId,
          quantity: 1,
          normalizedQuantity: 1,
          unitPrice: 8000,
        }),
      ],
    });
    expect(mixedUnitsQuote.promotionDiscountAmount).toBe(0);
    expect(mixedUnitsQuote.total).toBe(50000);

    const completed = await cashier().sales.completeDraft({
      saleId: openedTwo.id,
      paymentMethod: 'cash',
      amountReceived: 8000,
      promotionFingerprint: quoteTwo.fingerprint,
    });
    expect(completed.total).toBe(8000);
    const completedItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedTwo.id))
      .orderBy(asc(saleItems.id))
      .all();
    expect(completedItems.map(item => item.total)).toEqual([4000, 4000]);

    await manager().sales.discardDraft({ saleId: openedSingle.id });
    pausePromo(promo);
  });

  it('aplica minQuantity entre rondas y líneas repetidas y conserva paridad fresco vs borrador con impuestos', async () => {
    const productId = await createProduct({ name: 'Empanada', price: 3000 });
    const minPromo = activatePromo({
      name: 'Empanadas 3+ 20%',
      ruleKind: 'percentage',
      discountPct: 20,
      minQuantity: 3,
      productId,
    });

    const freshQuote = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: new Date().toISOString(),
      timezone: 'America/Bogota',
      lines: [
        makePricingLine({ lineKey: 'a', productId, quantity: 1, unitPrice: 3000 }),
        makePricingLine({ lineKey: 'b', productId, quantity: 2, unitPrice: 3000 }),
      ],
    });
    expect(freshQuote.total).toBe(7200);
    expect(freshQuote.promotionDiscountAmount).toBe(1800);

    const tableId = await createTable(`Mesa MinQty ${nanoid(4)}`);
    const opened = await cashier().restaurantServices.openCheck({
      tableId,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 3000,
          discount: 0,
          taxRate: 0,
          courseKey: 'starter',
          modifiers: [],
        },
      ],
    });
    const st = await cashier().restaurantServices.getTableState({ tableId });
    await cashier().restaurantServices.addRound({
      tableId,
      checkId: st.checks[0]!.id,
      expectedCheckVersion: st.checks[0]!.version,
      items: [
        {
          productId,
          unitId: baseUnitId,
          quantity: 2,
          unitPrice: 3000,
          discount: 0,
          taxRate: 0,
          courseKey: 'starter',
          modifiers: [],
        },
      ],
    });
    await cashier().sales.resume({ saleId: opened.id });
    const draftQuote = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: opened.id,
    });
    expect(draftQuote.total).toBe(7200);
    expect(draftQuote.promotionDiscountAmount).toBe(1800);
    await manager().sales.discardDraft({ saleId: opened.id });
    pausePromo(minPromo);

    // Paridad fresco vs borrador para impuesto excluido ($9.99 + 19% IVA con 25% descuento = $8.91) y multimpuesto.
    const taxedProductId = await createProduct({ name: 'Importado', price: 9.99, taxRate: 19 });
    const taxPromo = activatePromo({
      name: '25% excl',
      ruleKind: 'percentage',
      discountPct: 25,
      productId: taxedProductId,
    });
    const exclTaxLine = makePricingLine({
      lineKey: 'excl',
      productId: taxedProductId,
      quantity: 1,
      unitPrice: 9.99,
      taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 19 })],
    });
    const freshExcl = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: false,
      nowIso: new Date().toISOString(),
      lines: [exclTaxLine],
    });
    const draftExcl = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: false,
      nowIso: new Date().toISOString(),
      lines: [
        {
          ...exclTaxLine,
          frozenDraftTotals: {
            lineBase: 9.99,
            lineTax: 1.9,
            lineTotal: 11.89,
            components: [
              {
                ...legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 19 }),
                taxableAmount: 9.99,
                taxAmount: 1.9,
              },
            ],
          },
        },
      ],
    });
    expect(freshExcl.total).toBe(8.91);
    expect(draftExcl.total).toBe(freshExcl.total);
    expect(draftExcl.taxAmount).toBe(freshExcl.taxAmount);

    const multiTaxLine = makePricingLine({
      lineKey: 'multi',
      productId: taxedProductId,
      quantity: 1,
      unitPrice: 10000,
      taxComponents: [
        { componentKey: 'iva19', vatRateId: null, taxKind: 'iva', taxRate: 19, position: 0 },
        { componentKey: 'inc8', vatRateId: null, taxKind: 'inc', taxRate: 8, position: 1 },
      ],
    });
    const freshMulti = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: new Date().toISOString(),
      lines: [multiTaxLine],
    });
    const draftMulti = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: new Date().toISOString(),
      lines: [
        {
          ...multiTaxLine,
          frozenDraftTotals: {
            lineBase: 7874.02,
            lineTax: 2125.98,
            lineTotal: 10000,
            components: [
              {
                componentKey: 'iva19',
                vatRateId: null,
                taxKind: 'iva',
                taxRate: 19,
                position: 0,
                taxableAmount: 7874.02,
                taxAmount: 1496.06,
              },
              {
                componentKey: 'inc8',
                vatRateId: null,
                taxKind: 'inc',
                taxRate: 8,
                position: 1,
                taxableAmount: 7874.02,
                taxAmount: 629.92,
              },
            ],
          },
        },
      ],
    });
    expect(draftMulti.total).toBe(freshMulti.total);
    expect(draftMulti.subtotal).toBe(freshMulti.subtotal);
    expect(draftMulti.taxAmount).toBe(freshMulti.taxAmount);
    pausePromo(taxPromo);
  });

  it('evalúa Happy Hour, rondas mixtas, ventanas absolutas y formatos sqliteNow/offset por hora de ronda', async () => {
    const dishId = await createProduct({ name: 'Costillas BBQ', price: 40000 });
    const hhPct = activatePromo({
      name: 'Happy Hour 50%',
      ruleKind: 'percentage',
      discountPct: 50,
      productId: dishId,
      scheduleStartTime: '17:00',
      scheduleEndTime: '19:00',
    });

    // Normalización de formatos sqliteNow y offset -05:00.
    expect(normalizeToUtcIso('2026-11-25 23:30:00')).toBe('2026-11-25T23:30:00.000Z');
    expect(normalizeToUtcIso('2026-11-25T18:30:00-05:00')).toBe('2026-11-25T23:30:00.000Z');

    // Pedida 18:30 Bogota (sqliteNow UTC), pagada 19:05 Bogota → descuento aplicado.
    const tableIn = await createTable(`Mesa HH In ${nanoid(4)}`);
    const openedIn = await cashier().restaurantServices.openCheck({
      tableId: tableIn,
      guestCount: 1,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 40000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const checkIn = db
      .select()
      .from(restaurantChecks)
      .where(eq(restaurantChecks.saleId, openedIn.id))
      .get()!;
    db.update(restaurantRounds)
      .set({ submittedAt: '2026-11-25 23:30:00' })
      .where(eq(restaurantRounds.checkId, checkIn.id))
      .run();

    const precheckInAfter = buildRestaurantPrecheck(db, {
      tenantId,
      callerSiteId: siteId,
      actorId: adminId,
      tableId: tableIn,
      tipPercent: 10,
      nowIso: '2026-11-26T00:05:00.000Z',
      businessDate: '2026-11-25',
      timezone: 'America/Bogota',
    });
    expect(precheckInAfter.baseTotal).toBe(20000);
    expect(precheckInAfter.suggestedTipAmount).toBe(2000);

    // Pedida 16:50 Bogota (offset -05:00), pagada 17:05 Bogota → precio pleno.
    const tableOut = await createTable(`Mesa HH Out ${nanoid(4)}`);
    const openedOut = await cashier().restaurantServices.openCheck({
      tableId: tableOut,
      guestCount: 1,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 40000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const checkOut = db
      .select()
      .from(restaurantChecks)
      .where(eq(restaurantChecks.saleId, openedOut.id))
      .get()!;
    db.update(restaurantRounds)
      .set({ submittedAt: '2026-11-25T16:50:00-05:00' })
      .where(eq(restaurantRounds.checkId, checkOut.id))
      .run();

    await cashier().sales.resume({ saleId: openedIn.id });
    const quoteIn = quotePersistedDraftPromotions(db, {
      tenantId,
      siteId,
      saleId: openedIn.id,
      customerId: null,
      nowIso: '2026-11-26T00:05:00.000Z',
      businessDate: '2026-11-25',
      timezone: 'America/Bogota',
    });
    expect(quoteIn.total).toBe(20000);

    await cashier().sales.resume({ saleId: openedOut.id });
    const quoteOut = quotePersistedDraftPromotions(db, {
      tenantId,
      siteId,
      saleId: openedOut.id,
      customerId: null,
      nowIso: '2026-11-25T22:05:00.000Z',
      businessDate: '2026-11-25',
      timezone: 'America/Bogota',
    });
    expect(quoteOut.total).toBe(40000);
    expect(quoteOut.promotionDiscountAmount).toBe(0);

    await manager().sales.discardDraft({ saleId: openedIn.id });
    await manager().sales.discardDraft({ saleId: openedOut.id });
    pausePromo(hhPct);

    // Rondas mixtas con 2x1 en Happy Hour 17:00-19:00.
    const drinkId = await createProduct({ name: 'Mojito', price: 18000 });
    const hh2x1 = activatePromo({
      name: 'Mojito 2x1 HH',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: drinkId,
      scheduleStartTime: '17:00',
      scheduleEndTime: '19:00',
    });
    const mixedOut = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: '2026-11-26T00:30:00.000Z',
      timezone: 'America/Bogota',
      lines: [
        makePricingLine({
          lineKey: 'r1',
          productId: drinkId,
          unitPrice: 18000,
          pricedAt: '2026-11-25T18:30:00-05:00',
        }),
        makePricingLine({
          lineKey: 'r2',
          productId: drinkId,
          unitPrice: 18000,
          pricedAt: '2026-11-25T19:15:00-05:00',
        }),
      ],
    });
    expect(mixedOut.promotionDiscountAmount).toBe(0);
    expect(mixedOut.total).toBe(36000);

    const bothInPaidLate = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: '2026-11-26T00:30:00.000Z',
      timezone: 'America/Bogota',
      lines: [
        makePricingLine({
          lineKey: 'r1',
          productId: drinkId,
          unitPrice: 18000,
          pricedAt: '2026-11-25T18:10:00-05:00',
        }),
        makePricingLine({
          lineKey: 'r2',
          productId: drinkId,
          unitPrice: 18000,
          pricedAt: '2026-11-25T18:40:00-05:00',
        }),
      ],
    });
    expect(bothInPaidLate.promotionDiscountAmount).toBe(18000);
    expect(bothInPaidLate.total).toBe(18000);
    pausePromo(hh2x1);

    // Ventana absoluta startsAt/endsAt obedece pricedAt; regla sin startsAt cubre pedidos abiertos.
    const snackId = await createProduct({ name: 'Nachos', price: 20000 });
    const windowed = activatePromo({
      name: 'Flash 20%',
      ruleKind: 'percentage',
      discountPct: 20,
      productId: snackId,
      startsAt: '2026-11-25T20:00:00.000Z',
      endsAt: '2026-11-25T22:00:00.000Z',
    });
    const absIn = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: '2026-11-25T23:00:00.000Z',
      lines: [
        makePricingLine({
          lineKey: 'in',
          productId: snackId,
          unitPrice: 20000,
          pricedAt: '2026-11-25T21:00:00.000Z',
        }),
      ],
    });
    expect(absIn.promotionDiscountAmount).toBe(4000);
    pausePromo(windowed);

    const undated = activatePromo({
      name: 'Siempre 10%',
      ruleKind: 'percentage',
      discountPct: 10,
      productId: snackId,
      startsAt: null,
      endsAt: null,
    });
    const undatedQuote = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: '2026-11-25T23:00:00.000Z',
      lines: [
        makePricingLine({
          lineKey: 'open',
          productId: snackId,
          unitPrice: 20000,
          pricedAt: '2026-11-25T15:00:00.000Z',
        }),
      ],
    });
    expect(undatedQuote.promotionDiscountAmount).toBe(2000);
    pausePromo(undated);
  });

  it('combina productos distintos de una categoría solo cuando combineCategoryProducts está activo y valida selección de punto fijo', async () => {
    const drinksCat = await createCategory(`Bebidas ${nanoid(4)}`);
    const beerId = await createProduct({ name: 'Cerveza', price: 8000, categoryId: drinksCat });
    const sodaId = await createProduct({ name: 'Gaseosa', price: 5000, categoryId: drinksCat });
    const juiceId = await createProduct({ name: 'Jugo', price: 6000, categoryId: drinksCat });
    const cocktailId = await createProduct({ name: 'Cóctel', price: 10000, categoryId: drinksCat });

    // Validación: rechaza combineCategoryProducts sin categoría en Zod y en servicio directo.
    await expect(
      manager().promotions.create({
        name: 'Inválida sin categoría',
        ruleKind: 'nxm',
        buyQuantity: 2,
        payQuantity: 1,
        minQuantity: 2,
        combineCategoryProducts: true,
      })
    ).rejects.toThrow();
    expect(() =>
      createPromotion(db, {
        tenantId,
        actorId: adminId,
        rule: baseRule({
          name: 'Inválida servicio',
          ruleKind: 'nxm',
          buyQuantity: 2,
          payQuantity: 1,
          minQuantity: 2,
          categoryId: null,
          combineCategoryProducts: true,
        }),
      })
    ).toThrow();
    const draftPromo = createPromotion(db, {
      tenantId,
      actorId: adminId,
      rule: baseRule({
        name: 'Borrador categoría',
        categoryId: drinksCat,
        combineCategoryProducts: true,
      }),
    });
    expect(() =>
      updatePromotion(db, {
        tenantId,
        actorId: adminId,
        id: draftPromo.id,
        version: draftPromo.version,
        rule: baseRule({
          name: 'Borrador inválido',
          categoryId: null,
          combineCategoryProducts: true,
        }),
      })
    ).toThrow();

    // combineCategoryProducts: false → Cerveza + Gaseosa NO disparan 2x1.
    const noCombine = activatePromo({
      name: 'Bebidas 2x1 sin combinar',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      categoryId: drinksCat,
      combineCategoryProducts: false,
    });
    const qNoCombine = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      lines: [
        makePricingLine({
          lineKey: 'b',
          productId: beerId,
          categoryId: drinksCat,
          unitPrice: 8000,
        }),
        makePricingLine({
          lineKey: 's',
          productId: sodaId,
          categoryId: drinksCat,
          unitPrice: 5000,
        }),
      ],
    });
    expect(qNoCombine.promotionDiscountAmount).toBe(0);
    expect(qNoCombine.total).toBe(13000);
    pausePromo(noCombine);

    // combineCategoryProducts: true → Cerveza ($8k) + Gaseosa ($5k) descuenta unidad más barata ($5k).
    const combine2x1 = activatePromo({
      name: 'Bebidas 2x1 combinable',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      categoryId: drinksCat,
      combineCategoryProducts: true,
    });
    const qCombine2x1 = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      lines: [
        makePricingLine({
          lineKey: 'b',
          productId: beerId,
          categoryId: drinksCat,
          unitPrice: 8000,
        }),
        makePricingLine({
          lineKey: 's',
          productId: sodaId,
          categoryId: drinksCat,
          unitPrice: 5000,
        }),
      ],
    });
    expect(qCombine2x1.promotionDiscountAmount).toBe(5000);
    expect(qCombine2x1.total).toBe(8000);
    expect(qCombine2x1.lines[0]!.promotionDiscountAmount).toBeGreaterThan(0);
    expect(qCombine2x1.lines[1]!.promotionDiscountAmount).toBeGreaterThan(0);
    pausePromo(combine2x1);

    // 3x2 con 4 artículos ($10k, $8k, $6k, $5k) descuenta $5k; con 6 artículos descuenta los 2 más baratos ($5k + $5k).
    const combine3x2 = activatePromo({
      name: 'Bebidas 3x2 combinable',
      ruleKind: 'nxm',
      buyQuantity: 3,
      payQuantity: 2,
      minQuantity: 3,
      categoryId: drinksCat,
      combineCategoryProducts: true,
    });
    const q4 = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      lines: [
        makePricingLine({
          lineKey: 'c',
          productId: cocktailId,
          categoryId: drinksCat,
          unitPrice: 10000,
        }),
        makePricingLine({
          lineKey: 'b',
          productId: beerId,
          categoryId: drinksCat,
          unitPrice: 8000,
        }),
        makePricingLine({
          lineKey: 'j',
          productId: juiceId,
          categoryId: drinksCat,
          unitPrice: 6000,
        }),
        makePricingLine({
          lineKey: 's',
          productId: sodaId,
          categoryId: drinksCat,
          unitPrice: 5000,
        }),
      ],
    });
    expect(q4.promotionDiscountAmount).toBe(5000);
    const q6 = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      lines: [
        makePricingLine({
          lineKey: 'c',
          productId: cocktailId,
          categoryId: drinksCat,
          quantity: 2,
          unitPrice: 10000,
        }),
        makePricingLine({
          lineKey: 'b',
          productId: beerId,
          categoryId: drinksCat,
          quantity: 1,
          unitPrice: 8000,
        }),
        makePricingLine({
          lineKey: 'j',
          productId: juiceId,
          categoryId: drinksCat,
          quantity: 1,
          unitPrice: 6000,
        }),
        makePricingLine({
          lineKey: 's',
          productId: sodaId,
          categoryId: drinksCat,
          quantity: 2,
          unitPrice: 5000,
        }),
      ],
    });
    expect(q6.promotionDiscountAmount).toBe(10000);
    pausePromo(combine3x2);

    // Porcentaje con minQuantity = 3 agrupa productos distintos solo cuando combineCategoryProducts es true.
    const pctCatCombine = activatePromo({
      name: '3+ bebidas 15%',
      ruleKind: 'percentage',
      discountPct: 15,
      minQuantity: 3,
      categoryId: drinksCat,
      combineCategoryProducts: true,
    });
    const qPct3 = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      lines: [
        makePricingLine({
          lineKey: 'b',
          productId: beerId,
          categoryId: drinksCat,
          unitPrice: 8000,
        }),
        makePricingLine({
          lineKey: 's',
          productId: sodaId,
          categoryId: drinksCat,
          unitPrice: 5000,
        }),
        makePricingLine({
          lineKey: 'j',
          productId: juiceId,
          categoryId: drinksCat,
          unitPrice: 6000,
        }),
      ],
    });
    expect(qPct3.promotionDiscountAmount).toBe(2850);
    pausePromo(pctCatCombine);

    // Punto fijo en un paso: {soda1 (18:30), soda2 (19:15), juice (19:15)} con A (prio 30 HH), B (prio 20 2x1 soda), C (prio 10 cat min 2).
    const ruleA = activatePromo({
      name: 'Regla A HH',
      ruleKind: 'percentage',
      discountPct: 50,
      categoryId: drinksCat,
      scheduleStartTime: '17:00',
      scheduleEndTime: '19:00',
      priority: 30,
      combinable: false,
    });
    const ruleB = activatePromo({
      name: 'Regla B 2x1 Soda',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: sodaId,
      priority: 20,
      combinable: false,
    });
    const ruleC = activatePromo({
      name: 'Regla C Cat min 2',
      ruleKind: 'percentage',
      discountPct: 20,
      minQuantity: 2,
      categoryId: drinksCat,
      combineCategoryProducts: true,
      priority: 10,
      combinable: false,
    });
    const fpQuote = quotePromotions(db, {
      tenantId,
      siteId,
      customerId: null,
      priceIncludesTax: true,
      nowIso: '2026-11-26T00:30:00.000Z',
      timezone: 'America/Bogota',
      lines: [
        makePricingLine({
          lineKey: 'soda1',
          productId: sodaId,
          categoryId: drinksCat,
          unitPrice: 5000,
          pricedAt: '2026-11-25T18:30:00-05:00',
        }),
        makePricingLine({
          lineKey: 'soda2',
          productId: sodaId,
          categoryId: drinksCat,
          unitPrice: 5000,
          pricedAt: '2026-11-25T19:15:00-05:00',
        }),
        makePricingLine({
          lineKey: 'water',
          productId: juiceId,
          categoryId: drinksCat,
          unitPrice: 6000,
          pricedAt: '2026-11-25T19:15:00-05:00',
        }),
      ],
    });
    expect(fpQuote.lines[0]!.promotions.map(p => p.promotionId)).toEqual([ruleA.id]);
    expect(fpQuote.lines[1]!.promotions.map(p => p.promotionId)).toEqual([ruleC.id]);
    expect(fpQuote.lines[2]!.promotions.map(p => p.promotionId)).toEqual([ruleC.id]);
    pausePromo(ruleA);
    pausePromo(ruleB);
    pausePromo(ruleC);
  });

  it('cubre precuenta multi-cliente, cuenta vacía y rechaza descuento de encabezado mayor al total', async () => {
    const cust1 = await createCustomer('Cliente VIP Uno');
    const cust2 = await createCustomer('Cliente VIP Dos');
    const dishId = await createProduct({ name: 'Filete', price: 30000 });
    const promo1 = activatePromo({
      name: 'VIP Uno 20%',
      ruleKind: 'percentage',
      discountPct: 20,
      productId: dishId,
      customerId: cust1,
    });
    const promo2 = activatePromo({
      name: 'VIP Dos 10%',
      ruleKind: 'percentage',
      discountPct: 10,
      productId: dishId,
      customerId: cust2,
    });

    const tableId = await createTable(`Mesa MultiCliente ${nanoid(4)}`);
    const opened = await cashier().restaurantServices.openCheck({
      tableId,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 30000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 30000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const items = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, opened.id))
      .orderBy(asc(saleItems.id))
      .all();
    const split = await manager().sales.splitDraft({
      sourceSaleId: opened.id,
      saleItemIds: [items[1]!.id],
      tableId,
    });
    db.update(sales).set({ customerId: cust1 }).where(eq(sales.id, opened.id)).run();
    db.update(sales).set({ customerId: cust2 }).where(eq(sales.id, split.created.id)).run();

    // Precuenta de toda la mesa aplica la promoción de cada cliente sin cruzarlas.
    const precheckAll = await cashier().restaurantServices.getPrecheck({
      tableId,
      tipPercent: 10,
    });
    expect(precheckAll.promotionDiscountAmount).toBe(9000);
    expect(precheckAll.baseTotal).toBe(51000);
    expect(precheckAll.suggestedTipAmount).toBe(5100);

    // Descuento de encabezado mayor que el subtotal promocionado → precuenta y cotización de cobro rechazan igual.
    db.update(sales).set({ discountAmount: 100000 }).where(eq(sales.id, opened.id)).run();
    await expect(
      cashier().restaurantServices.getPrecheck({
        tableId,
        tipPercent: 10,
      })
    ).rejects.toThrow(/Discounts exceed the quoted checkout total/i);
    db.update(sales).set({ discountAmount: 0 }).where(eq(sales.id, opened.id)).run();

    // Cuenta vacía en servicio abierto → precuenta válida en cero.
    const emptyTable = await createTable(`Mesa Vacia ${nanoid(4)}`);
    const emptySaleId = nanoid();
    const emptyServiceId = nanoid();
    const emptyCheckId = nanoid();
    const now = new Date().toISOString();
    const activeSession = db
      .select()
      .from(cashSessions)
      .where(eq(cashSessions.siteId, siteId))
      .get()!;
    db.insert(sales)
      .values({
        id: emptySaleId,
        tenantId,
        saleNumber: `vta-empty-${nanoid(6).toLowerCase()}`,
        subtotal: 0,
        taxAmount: 0,
        discountAmount: 0,
        total: 0,
        currencyCode: 'COP',
        paymentMethod: 'cash',
        paymentStatus: 'pending',
        status: 'draft',
        tableId: emptyTable,
        cashSessionId: activeSession.id,
        suspendedAt: now,
        createdBy: adminId,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(restaurantServices)
      .values({
        id: emptyServiceId,
        tenantId,
        siteId,
        tableId: emptyTable,
        status: 'open',
        openedBy: adminId,
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(restaurantChecks)
      .values({
        id: emptyCheckId,
        tenantId,
        serviceId: emptyServiceId,
        saleId: emptySaleId,
        status: 'open',
        openedBy: adminId,
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const emptyPrecheck = await cashier().restaurantServices.getPrecheck({
      tableId: emptyTable,
      tipPercent: 10,
    });
    expect(emptyPrecheck.baseTotal).toBe(0);
    expect(emptyPrecheck.promotionDiscountAmount).toBe(0);
    expect(emptyPrecheck.items).toHaveLength(0);

    await manager().sales.discardDraft({ saleId: opened.id });
    await manager().sales.discardDraft({ saleId: split.created.id });
    pausePromo(promo1);
    pausePromo(promo2);
  });

  it('conserva 2x1 al dividir cuentas, invarianza de orden de cobro (7 cuentas), splitEqual en 3 partes, reglas congeladas y reembolsos', async () => {
    // 1. splitDraft de 2 rondas de 1 cerveza entre 2 cuentas → $4,000 cada una.
    const beerId = await createProduct({ name: 'Cerveza Dividida', price: 8000 });
    const beer2x1 = activatePromo({
      name: 'Cerveza Dividida 2x1',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: beerId,
    });
    const tableSplit = await createTable(`Mesa Split 2x1 ${nanoid(4)}`);
    const openedSplit = await cashier().restaurantServices.openCheck({
      tableId: tableSplit,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: beerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });
    const stSplit = await cashier().restaurantServices.getTableState({ tableId: tableSplit });
    await cashier().restaurantServices.addRound({
      tableId: tableSplit,
      checkId: stSplit.checks[0]!.id,
      expectedCheckVersion: stSplit.checks[0]!.version,
      items: [
        {
          productId: beerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });
    const splitItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedSplit.id))
      .orderBy(asc(saleItems.id))
      .all();
    const splitRes = await manager().sales.splitDraft({
      sourceSaleId: openedSplit.id,
      saleItemIds: [splitItems[1]!.id],
      tableId: tableSplit,
    });

    const precheckSplitAll = await cashier().restaurantServices.getPrecheck({
      tableId: tableSplit,
      tipPercent: 10,
    });
    expect(precheckSplitAll.baseTotal).toBe(8000);

    await cashier().sales.resume({ saleId: openedSplit.id });
    const qSplit1 = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedSplit.id,
    });
    expect(qSplit1.total).toBe(4000);
    await cashier().sales.completeDraft({
      saleId: openedSplit.id,
      paymentMethod: 'cash',
      amountReceived: 4000,
      promotionFingerprint: qSplit1.fingerprint,
    });

    await cashier().sales.resume({ saleId: splitRes.created.id });
    const qSplit2 = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: splitRes.created.id,
    });
    expect(qSplit2.total).toBe(4000);
    await cashier().sales.completeDraft({
      saleId: splitRes.created.id,
      paymentMethod: 'cash',
      amountReceived: 4000,
      promotionFingerprint: qSplit2.fingerprint,
    });
    pausePromo(beer2x1);

    // 2. Invarianza de orden de cobro: 7 cuentas iguales con descuento fijo de $100 cobradas en desorden.
    const plateId = await createProduct({ name: 'Plato Fijo', price: 10000 });
    const fixed100 = activatePromo({
      name: 'Fijo 100 en 7',
      ruleKind: 'fixed_amount',
      discountAmount: 100,
      productId: plateId,
    });
    const table7 = await createTable(`Mesa 7 Fijo ${nanoid(4)}`);
    const opened7 = await cashier().restaurantServices.openCheck({
      tableId: table7,
      guestCount: 7,
      priceTier: 1,
      diners: [],
      items: Array.from({ length: 7 }, () => ({
        productId: plateId,
        unitId: baseUnitId,
        quantity: 1,
        unitPrice: 10000,
        discount: 0,
        taxRate: 0,
        courseKey: 'main' as const,
        modifiers: [],
      })),
    });
    const items7 = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, opened7.id))
      .orderBy(asc(saleItems.id))
      .all();
    const saleIds7 = [opened7.id];
    for (let i = 1; i < 7; i += 1) {
      const child = await manager().sales.splitDraft({
        sourceSaleId: opened7.id,
        saleItemIds: [items7[i]!.id],
        tableId: table7,
      });
      saleIds7.push(child.created.id);
    }
    // Cotizar las 7 cuentas inicialmente antes de cobrar cualquiera.
    const initialQuotes = new Map<string, { total: number; fingerprint: string }>();
    for (const sid of saleIds7) {
      await cashier().sales.resume({ saleId: sid });
      const q = await cashier().sales.quotePromotions({ mode: 'fromDraft', saleId: sid });
      initialQuotes.set(sid, { total: q.total, fingerprint: q.fingerprint });
    }
    // Cobrar en desorden (última primero, luego intercaladas) usando sus fingerprints iniciales: cero PROMOTION_QUOTE_STALE.
    const settleOrder = [6, 2, 0, 5, 1, 4, 3];
    let totalDiscount7 = 0;
    for (const idx of settleOrder) {
      const sid = saleIds7[idx]!;
      const init = initialQuotes.get(sid)!;
      const recheck = await cashier().sales.quotePromotions({ mode: 'fromDraft', saleId: sid });
      expect(recheck.fingerprint).toBe(init.fingerprint);
      expect(recheck.total).toBe(init.total);
      const done = await cashier().sales.completeDraft({
        saleId: sid,
        paymentMethod: 'cash',
        amountReceived: Math.ceil(init.total),
        promotionFingerprint: init.fingerprint,
      });
      // Medir descuento sobre subtotal + impuesto (2 decimales antes del redondeo pagable en COP).
      totalDiscount7 =
        Math.round((totalDiscount7 + (10000 - (done.subtotal + done.taxAmount))) * 100) / 100;
    }
    expect(totalDiscount7).toBe(100);
    pausePromo(fixed100);

    // 3. splitEqual en 3 partes: $900,000 con 50% y 2×$900,000 con 2×1 conservan pesos exactos y fingerprints invariantes.
    const luxuryId = await createProduct({ name: 'Langosta Especial', price: 900000 });
    const pct50 = activatePromo({
      name: 'Langosta 50%',
      ruleKind: 'percentage',
      discountPct: 50,
      productId: luxuryId,
    });
    const tableEqPct = await createTable(`Mesa Eq 3 Pct ${nanoid(4)}`);
    await cashier().restaurantServices.openCheck({
      tableId: tableEqPct,
      guestCount: 3,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: luxuryId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 900000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const stEqPct = await cashier().restaurantServices.getTableState({ tableId: tableEqPct });
    const eqPctSplit = await cashier().restaurantServices.splitEqual({
      tableId: tableEqPct,
      checkId: stEqPct.checks[0]!.id,
      expectedCheckVersion: stEqPct.checks[0]!.version,
      parts: 3,
    });
    const eqPctSaleIds = eqPctSplit.checks.map(c => c.saleId);
    const eqPctInit = new Map<string, { total: number; fingerprint: string }>();
    for (const sid of eqPctSaleIds) {
      await cashier().sales.resume({ saleId: sid });
      const q = await cashier().sales.quotePromotions({ mode: 'fromDraft', saleId: sid });
      expect(q.total).toBe(150000);
      eqPctInit.set(sid, { total: q.total, fingerprint: q.fingerprint });
    }
    for (const sid of eqPctSaleIds) {
      const init = eqPctInit.get(sid)!;
      const done = await cashier().sales.completeDraft({
        saleId: sid,
        paymentMethod: 'cash',
        amountReceived: 150000,
        promotionFingerprint: init.fingerprint,
      });
      expect(done.total).toBe(150000);
    }
    pausePromo(pct50);

    const nxmLuxury = activatePromo({
      name: 'Langosta 2x1',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: luxuryId,
    });
    const tableEqNxm = await createTable(`Mesa Eq 3 Nxm ${nanoid(4)}`);
    await cashier().restaurantServices.openCheck({
      tableId: tableEqNxm,
      guestCount: 3,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: luxuryId,
          unitId: baseUnitId,
          quantity: 2,
          unitPrice: 900000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const stEqNxm = await cashier().restaurantServices.getTableState({ tableId: tableEqNxm });
    const eqNxmSplit = await cashier().restaurantServices.splitEqual({
      tableId: tableEqNxm,
      checkId: stEqNxm.checks[0]!.id,
      expectedCheckVersion: stEqNxm.checks[0]!.version,
      parts: 3,
    });
    const eqNxmSaleIds = eqNxmSplit.checks.map(c => c.saleId);
    const eqNxmInit = new Map<string, { total: number; fingerprint: string }>();
    for (const sid of eqNxmSaleIds) {
      await cashier().sales.resume({ saleId: sid });
      const q = await cashier().sales.quotePromotions({ mode: 'fromDraft', saleId: sid });
      expect(q.total).toBe(300000);
      eqNxmInit.set(sid, { total: q.total, fingerprint: q.fingerprint });
    }
    for (const sid of [...eqNxmSaleIds].reverse()) {
      const init = eqNxmInit.get(sid)!;
      const done = await cashier().sales.completeDraft({
        saleId: sid,
        paymentMethod: 'cash',
        amountReceived: 300000,
        promotionFingerprint: init.fingerprint,
      });
      expect(done.total).toBe(300000);
    }
    pausePromo(nxmLuxury);

    // 4. Reglas congeladas en cuentas cobradas:
    // 4a. Cuenta A cobra bajo 50% exclusiva, se pausa esa regla → A NO alimenta el 2x1 de Cuenta B.
    const drinkFrozenId = await createProduct({ name: 'Trago Congelado', price: 10000 });
    const excl50 = activatePromo({
      name: 'Exclusiva 50%',
      ruleKind: 'percentage',
      discountPct: 50,
      productId: drinkFrozenId,
      priority: 50,
      combinable: false,
    });
    const pool2x1 = activatePromo({
      name: 'Trago 2x1',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: drinkFrozenId,
      priority: 10,
      combinable: true,
    });
    const tableFrozen = await createTable(`Mesa Frozen ${nanoid(4)}`);
    const openedFrozen = await cashier().restaurantServices.openCheck({
      tableId: tableFrozen,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: drinkFrozenId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
        {
          productId: drinkFrozenId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });
    const frozenItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedFrozen.id))
      .orderBy(asc(saleItems.id))
      .all();
    const splitFrozen = await manager().sales.splitDraft({
      sourceSaleId: openedFrozen.id,
      saleItemIds: [frozenItems[1]!.id],
      tableId: tableFrozen,
    });
    await cashier().sales.resume({ saleId: openedFrozen.id });
    const qFrozenA = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedFrozen.id,
    });
    expect(qFrozenA.total).toBe(5000);
    await cashier().sales.completeDraft({
      saleId: openedFrozen.id,
      paymentMethod: 'cash',
      amountReceived: 5000,
      promotionFingerprint: qFrozenA.fingerprint,
    });
    pausePromo(excl50);

    await cashier().sales.resume({ saleId: splitFrozen.created.id });
    const qFrozenB = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: splitFrozen.created.id,
    });
    expect(qFrozenB.total).toBe(10000);
    expect(qFrozenB.promotionDiscountAmount).toBe(0);
    await manager().sales.discardDraft({ saleId: splitFrozen.created.id });
    pausePromo(pool2x1);

    // 4b. Cuenta A cobra sola a precio pleno, luego Cuenta B agrega 2a cerveza → A NO subsidia retroactivamente a B.
    const retroBeerId = await createProduct({ name: 'Cerveza Retro', price: 8000 });
    const retro2x1 = activatePromo({
      name: 'Retro 2x1 combinable',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: retroBeerId,
      combinable: true,
    });
    const tableRetro = await createTable(`Mesa Retro ${nanoid(4)}`);
    const openedRetro = await cashier().restaurantServices.openCheck({
      tableId: tableRetro,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: retroBeerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
        {
          productId: plateId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const retroItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedRetro.id))
      .orderBy(asc(saleItems.id))
      .all();
    const plateItemId = retroItems.find(item => item.productId === plateId)!.id;
    const splitRetro = await manager().sales.splitDraft({
      sourceSaleId: openedRetro.id,
      saleItemIds: [plateItemId],
      tableId: tableRetro,
    });
    // Cobrar Cuenta A con 1 sola cerveza a precio pleno ($8,000, sin promo).
    await cashier().sales.resume({ saleId: openedRetro.id });
    const qRetroA = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedRetro.id,
    });
    expect(qRetroA.total).toBe(8000);
    await cashier().sales.completeDraft({
      saleId: openedRetro.id,
      paymentMethod: 'cash',
      amountReceived: 8000,
      promotionFingerprint: qRetroA.fingerprint,
    });
    // Cuenta B pide una cerveza después.
    const stRetro = await cashier().restaurantServices.getTableState({ tableId: tableRetro });
    const openCheckRetroB = stRetro.checks.find(c => c.saleId === splitRetro.created.id)!;
    await cashier().restaurantServices.addRound({
      tableId: tableRetro,
      checkId: openCheckRetroB.id,
      expectedCheckVersion: openCheckRetroB.version,
      items: [
        {
          productId: retroBeerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });
    await cashier().sales.resume({ saleId: splitRetro.created.id });
    const qRetroB = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: splitRetro.created.id,
    });
    expect(qRetroB.promotionDiscountAmount).toBe(0);
    expect(qRetroB.total).toBe(18000);
    await manager().sales.discardDraft({ saleId: splitRetro.created.id });
    pausePromo(retro2x1);

    // 4c. Cuenta A cobra su parte de $5,000 fixed_amount y Cuenta B agrega ronda tardía → tope total sigue en $5,000.
    const lateDishId = await createProduct({ name: 'Plato Tardio', price: 10000 });
    const fixed5k = activatePromo({
      name: 'Fijo 5k',
      ruleKind: 'fixed_amount',
      discountAmount: 5000,
      productId: lateDishId,
    });
    const tableLate = await createTable(`Mesa Late ${nanoid(4)}`);
    const openedLate = await cashier().restaurantServices.openCheck({
      tableId: tableLate,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: lateDishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
        {
          productId: lateDishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const lateItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedLate.id))
      .orderBy(asc(saleItems.id))
      .all();
    const splitLate = await manager().sales.splitDraft({
      sourceSaleId: openedLate.id,
      saleItemIds: [lateItems[1]!.id],
      tableId: tableLate,
    });
    await cashier().sales.resume({ saleId: openedLate.id });
    const qLateA = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedLate.id,
    });
    expect(qLateA.promotionDiscountAmount).toBe(2500);
    await cashier().sales.completeDraft({
      saleId: openedLate.id,
      paymentMethod: 'cash',
      amountReceived: 7500,
      promotionFingerprint: qLateA.fingerprint,
    });
    const stLate = await cashier().restaurantServices.getTableState({ tableId: tableLate });
    const openCheckLateB = stLate.checks.find(c => c.saleId === splitLate.created.id)!;
    await cashier().restaurantServices.addRound({
      tableId: tableLate,
      checkId: openCheckLateB.id,
      expectedCheckVersion: openCheckLateB.version,
      items: [
        {
          productId: lateDishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    await cashier().sales.resume({ saleId: splitLate.created.id });
    const qLateB = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: splitLate.created.id,
    });
    expect(qLateB.promotionDiscountAmount).toBe(2500);
    expect(qLateB.total).toBe(17500);
    await manager().sales.discardDraft({ saleId: splitLate.created.id });
    pausePromo(fixed5k);

    // 5. Cuenta hermana reembolsada por completo (returnState = 'refunded') deja de alimentar el 2x1 de la cuenta abierta.
    const refBeerId = await createProduct({ name: 'Cerveza Reembolso', price: 8000 });
    const ref2x1 = activatePromo({
      name: 'Reembolso 2x1',
      ruleKind: 'nxm',
      buyQuantity: 2,
      payQuantity: 1,
      minQuantity: 2,
      productId: refBeerId,
    });
    const tableRef = await createTable(`Mesa Ref ${nanoid(4)}`);
    const openedRef = await cashier().restaurantServices.openCheck({
      tableId: tableRef,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: refBeerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
        {
          productId: refBeerId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 8000,
          discount: 0,
          taxRate: 0,
          courseKey: 'drink',
          modifiers: [],
        },
      ],
    });
    const refItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedRef.id))
      .orderBy(asc(saleItems.id))
      .all();
    const splitRef = await manager().sales.splitDraft({
      sourceSaleId: openedRef.id,
      saleItemIds: [refItems[1]!.id],
      tableId: tableRef,
    });
    await cashier().sales.resume({ saleId: openedRef.id });
    const qRefA = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedRef.id,
    });
    expect(qRefA.total).toBe(4000);
    await cashier().sales.completeDraft({
      saleId: openedRef.id,
      paymentMethod: 'cash',
      amountReceived: 4000,
      promotionFingerprint: qRefA.fingerprint,
    });
    db.update(sales).set({ returnState: 'refunded' }).where(eq(sales.id, openedRef.id)).run();
    await cashier().sales.resume({ saleId: splitRef.created.id });
    const qRefB = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: splitRef.created.id,
    });
    expect(qRefB.total).toBe(8000);
    expect(qRefB.promotionDiscountAmount).toBe(0);
    await manager().sales.discardDraft({ saleId: splitRef.created.id });
    pausePromo(ref2x1);

    // 6. Aislamiento de cliente: promoción por cliente en Cuenta 1 no se filtra a Cuenta 2.
    const vipCust = await createCustomer('Cliente Exclusivo Split');
    const isoDishId = await createProduct({ name: 'Plato Cliente', price: 20000 });
    const custPromo = activatePromo({
      name: 'Solo VIP 30%',
      ruleKind: 'percentage',
      discountPct: 30,
      productId: isoDishId,
      customerId: vipCust,
    });
    const tableIso = await createTable(`Mesa Iso ${nanoid(4)}`);
    const openedIso = await cashier().restaurantServices.openCheck({
      tableId: tableIso,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: isoDishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 20000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
        {
          productId: isoDishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 20000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    const isoItems = db
      .select()
      .from(saleItems)
      .where(eq(saleItems.saleId, openedIso.id))
      .orderBy(asc(saleItems.id))
      .all();
    const splitIso = await manager().sales.splitDraft({
      sourceSaleId: openedIso.id,
      saleItemIds: [isoItems[1]!.id],
      tableId: tableIso,
    });
    db.update(sales).set({ customerId: vipCust }).where(eq(sales.id, openedIso.id)).run();
    await cashier().sales.resume({ saleId: openedIso.id });
    await cashier().sales.resume({ saleId: splitIso.created.id });
    const qIso1 = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: openedIso.id,
    });
    const qIso2 = await cashier().sales.quotePromotions({
      mode: 'fromDraft',
      saleId: splitIso.created.id,
    });
    expect(qIso1.total).toBe(14000);
    expect(qIso2.total).toBe(20000);
    await manager().sales.discardDraft({ saleId: openedIso.id });
    await manager().sales.discardDraft({ saleId: splitIso.created.id });
    pausePromo(custPromo);
  });

  it('mantiene paridad fiscal exacta en venta directa, borrador y snapshots con tasas fraccionarias (3x2 y monto fijo)', async () => {
    const tenantBefore = db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!;
    const prevSettings = (tenantBefore.settings ?? {}) as Record<string, unknown>;
    const now = new Date().toISOString();
    const resId = nanoid();
    const prevLocale = db
      .select()
      .from(tenantLocaleSettings)
      .where(eq(tenantLocaleSettings.tenantId, tenantId))
      .get();
    if (!prevLocale) {
      db.insert(tenantLocaleSettings).values({ tenantId, countryCode: 'CO', updatedAt: now }).run();
    }
    db.insert(fiscalNumberingResolutions)
      .values({
        id: resId,
        tenantId,
        siteId,
        kind: 'DEE',
        resolutionNumber: '18760000999',
        prefix: 'PRFX',
        fromNumber: 1,
        toNumber: 10000,
        currentNumber: 0,
        technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
        validFrom: new Date(Date.parse(now) - 86_400_000).toISOString(),
        validUntil: new Date(Date.parse(now) + 365 * 86_400_000).toISOString(),
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.update(tenants)
      .set({
        settings: {
          ...prevSettings,
          fiscal_dian_enabled: true,
          fiscal: {
            co: { nit: '900373115-3', softwareId: 'sw-test', softwarePin: '12301' },
          },
        },
      })
      .where(eq(tenants.id, tenantId))
      .run();

    const prod3x2 = await createProduct({ name: 'Empanada 3x2', price: 10000, taxRate: 0 });
    const promo3x2 = activatePromo({
      name: '3x2 Exacto Fiscal',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 3,
      payQuantity: 2,
      productId: prod3x2,
    });
    const prodFixed = await createProduct({ name: 'Combo 700', price: 700, taxRate: 0 });
    const promoFixed = activatePromo({
      name: 'Fijo 100 en 700',
      ruleKind: 'fixed_amount',
      discountPct: 0,
      discountAmount: 100,
      productId: prodFixed,
    });
    const prodExcl = await createProduct({ name: 'Plato Excluido 3x2', price: 10000, taxRate: 19 });
    const promoExcl = activatePromo({
      name: '3x2 Excluido IVA',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 3,
      payQuantity: 2,
      productId: prodExcl,
    });

    try {
      // 1. Venta directa 3x2 (3 x 10.000 -> tasa efectiva 33.333333%, guardada como 33.33).
      const freshQuote = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          {
            productId: prod3x2,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 10000,
            discount: 0,
          },
        ],
      });
      const freshSale = await cashier().sales.create({
        items: [
          {
            productId: prod3x2,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 10000,
            discount: 0,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: freshQuote.total,
        promotionFingerprint: freshQuote.fingerprint,
      });

      const freshItem = db
        .select()
        .from(saleItems)
        .where(eq(saleItems.saleId, freshSale.id))
        .get()!;
      expect(freshItem.discount).toBe(33.33);

      const freshIntent = db
        .select()
        .from(fiscalEmissionIntents)
        .where(eq(fiscalEmissionIntents.saleId, freshSale.id))
        .get()!;
      const freshPayload = freshIntent.payload as {
        lines: Array<{ discountAmount: number; lineTotal: number }>;
      };
      expect(freshPayload.lines[0]?.discountAmount).toBe(10000);

      const freshResolved = await resolveLines(db, tenantId, freshSale.id);
      expect(freshResolved[0]?.discountAmount).toBe(10000);

      const xml = buildColombiaUbl21DraftXml(
        {
          tenantId,
          source: 'sale',
          sourceId: freshSale.id,
          kind: 'DEE',
          environment: '2',
          issuerNit: '900373115',
          issuerName: 'Restaurante Fiscal',
          issueDate: '2026-11-26',
          issueTime: '12:00:00-05:00',
          currencyCode: 'COP',
          localeCode: 'es-CO',
          resolution: {
            id: resId,
            resolutionNumber: '18760000999',
            prefix: 'PRFX',
            consecutive: 1,
            documentNumber: 'PRFX1',
            technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
          },
          buyer: {
            taxId: '222222222222',
            taxIdTypeCode: '13',
            name: 'Consumidor Final',
            email: null,
            address: null,
            city: null,
            department: null,
            country: 'CO',
          },
          paymentMethod: 'cash',
          subtotal: 20000,
          ivaAmount: 0,
          incAmount: 0,
          icaAmount: 0,
          discountAmount: 0,
          totalAmount: 20000,
          lines: toAdapterLines(freshResolved),
        },
        '0'.repeat(96)
      );
      expect(xml).toContain('<cbc:PriceAmount currencyID="COP">10000.00</cbc:PriceAmount>');

      // 2. Borrador completado con 3x2: intent y snapshots.ts deben coincidir en 10000.00.
      const table3x2 = await createTable(`Mesa 3x2 Fiscal ${nanoid(4)}`);
      const draft3x2 = await cashier().restaurantServices.openCheck({
        tableId: table3x2,
        guestCount: 2,
        priceTier: 1,
        diners: [],
        items: [
          {
            productId: prod3x2,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 10000,
            discount: 0,
            taxRate: 0,
            courseKey: 'main',
            modifiers: [],
          },
        ],
      });
      await cashier().sales.resume({ saleId: draft3x2.id });
      const draftQuote = await cashier().sales.quotePromotions({
        mode: 'fromDraft',
        saleId: draft3x2.id,
      });
      await cashier().sales.completeDraft({
        saleId: draft3x2.id,
        paymentMethod: 'cash',
        amountReceived: draftQuote.total,
        promotionFingerprint: draftQuote.fingerprint,
      });
      const draftItem = db.select().from(saleItems).where(eq(saleItems.saleId, draft3x2.id)).get()!;
      expect(draftItem.discount).toBe(33.33);
      const draftIntent = db
        .select()
        .from(fiscalEmissionIntents)
        .where(eq(fiscalEmissionIntents.saleId, draft3x2.id))
        .get()!;
      const draftPayload = draftIntent.payload as {
        lines: Array<{ discountAmount: number }>;
      };
      expect(draftPayload.lines[0]?.discountAmount).toBe(10000);
      const draftResolved = await resolveLines(db, tenantId, draft3x2.id);
      expect(draftResolved[0]?.discountAmount).toBe(10000);

      // 3. Monto fijo 100 sobre 700 (14.285714% -> guardado 14.29): exacto 100.00 en intent y snapshots.
      const fixedQuote = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          {
            productId: prodFixed,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 700,
            discount: 0,
          },
        ],
      });
      const fixedSale = await cashier().sales.create({
        items: [
          {
            productId: prodFixed,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 700,
            discount: 0,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: fixedQuote.total,
        promotionFingerprint: fixedQuote.fingerprint,
      });
      const fixedItem = db
        .select()
        .from(saleItems)
        .where(eq(saleItems.saleId, fixedSale.id))
        .get()!;
      expect(fixedItem.discount).toBe(14.29);
      const fixedIntent = db
        .select()
        .from(fiscalEmissionIntents)
        .where(eq(fiscalEmissionIntents.saleId, fixedSale.id))
        .get()!;
      expect(
        (fixedIntent.payload as { lines: Array<{ discountAmount: number }> }).lines[0]
          ?.discountAmount
      ).toBe(100);
      expect((await resolveLines(db, tenantId, fixedSale.id))[0]?.discountAmount).toBe(100);

      // 4. priceIncludesTax: false con 19% IVA y 3x2 -> discountAmount pre-impuesto exacto 10000.00.
      db.update(tenants)
        .set({
          settings: {
            ...prevSettings,
            pricing: { priceIncludesTax: false },
            fiscal_dian_enabled: true,
            fiscal: {
              co: { nit: '900373115-3', softwareId: 'sw-test', softwarePin: '12301' },
            },
          },
        })
        .where(eq(tenants.id, tenantId))
        .run();
      const exclQuote = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          {
            productId: prodExcl,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 10000,
            discount: 0,
          },
        ],
      });
      const exclSale = await cashier().sales.create({
        items: [
          {
            productId: prodExcl,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 10000,
            discount: 0,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: exclQuote.total,
        promotionFingerprint: exclQuote.fingerprint,
      });
      const exclIntent = db
        .select()
        .from(fiscalEmissionIntents)
        .where(eq(fiscalEmissionIntents.saleId, exclSale.id))
        .get()!;
      expect(
        (exclIntent.payload as { lines: Array<{ discountAmount: number }> }).lines[0]
          ?.discountAmount
      ).toBe(10000);
      const exclResolved = await resolveLines(db, tenantId, exclSale.id);
      expect(exclResolved[0]?.discountAmount).toBe(10000);
    } finally {
      pausePromo(promo3x2);
      pausePromo(promoFixed);
      pausePromo(promoExcl);
      db.update(tenants).set({ settings: prevSettings }).where(eq(tenants.id, tenantId)).run();
      if (!prevLocale) {
        db.delete(tenantLocaleSettings).where(eq(tenantLocaleSettings.tenantId, tenantId)).run();
      }
      db.update(fiscalNumberingResolutions)
        .set({ isActive: false })
        .where(eq(fiscalNumberingResolutions.id, resId))
        .run();
    }
  });

  it('excluye líneas cortesía o con base pagable en cero de pools NxM y minQuantity', async () => {
    const beerId = await createProduct({ name: 'Cerveza Cortesia', price: 10000 });
    const promo2x1 = activatePromo({
      name: '2x1 Sin Cortesia',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 2,
      payQuantity: 1,
      productId: beerId,
    });

    try {
      // 2 cervezas pagas + 1 cortesía (100% descuento manual): la cortesía no ocupa el cupo gratis.
      const qManual100 = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: true,
        lines: [
          makePricingLine({ lineKey: 'paid:1', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({ lineKey: 'paid:2', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({
            lineKey: 'comp:1',
            productId: beerId,
            unitPrice: 10000,
            quantity: 1,
            manualDiscountRate: 100,
          }),
        ],
      });
      expect(qManual100.promotionDiscountAmount).toBe(10000);
      expect(qManual100.total).toBe(10000);

      // 2 cervezas pagas + 1 cortesía con precio unitario 0: mismo resultado exacto.
      const qUnitZero = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: true,
        lines: [
          makePricingLine({ lineKey: 'paid:1', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({ lineKey: 'paid:2', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({ lineKey: 'comp:0', productId: beerId, unitPrice: 0, quantity: 1 }),
        ],
      });
      expect(qUnitZero.promotionDiscountAmount).toBe(10000);
      expect(qUnitZero.total).toBe(10000);
    } finally {
      pausePromo(promo2x1);
    }

    const promoMinQty = activatePromo({
      name: '20% Desde 2 Unidades',
      ruleKind: 'percentage',
      discountPct: 20,
      minQuantity: 2,
      productId: beerId,
    });
    try {
      // 1 paga + 1 cortesía (100% manual) NO alcanza minQuantity = 2.
      const qMin = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: true,
        lines: [
          makePricingLine({ lineKey: 'paid:1', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({
            lineKey: 'comp:1',
            productId: beerId,
            unitPrice: 10000,
            quantity: 1,
            manualDiscountRate: 100,
          }),
        ],
      });
      expect(qMin.promotionDiscountAmount).toBe(0);
      expect(qMin.total).toBe(10000);
    } finally {
      pausePromo(promoMinQty);
    }
  });

  it('conserva centavos e invarianza de orden en NxM con precios mixtos e impuesto excluido', async () => {
    const catId = await createCategory(`Cat Excluido ${nanoid(4)}`);
    const p1 = await createProduct({
      name: 'Item 11.11',
      price: 11.11,
      categoryId: catId,
      taxRate: 19,
    });
    const p2 = await createProduct({
      name: 'Item 14.29',
      price: 14.29,
      categoryId: catId,
      taxRate: 19,
    });
    const p3 = await createProduct({
      name: 'Item 23.81',
      price: 23.81,
      categoryId: catId,
      taxRate: 8,
    });
    const p4 = await createProduct({
      name: 'Item 10.01',
      price: 10.01,
      categoryId: catId,
      taxRate: 0,
    });
    const p5 = await createProduct({
      name: 'Item 14.28',
      price: 14.28,
      categoryId: catId,
      taxRate: 8,
    });

    const promoCat2x1 = activatePromo({
      name: 'Categoria 2x1 Excluido',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 2,
      payQuantity: 1,
      categoryId: catId,
      combineCategoryProducts: true,
    });

    try {
      // Caso A: 11.11 (19% IVA), 14.29 (19% IVA), 23.81 (8% INC) -> cuota mesa completa = liquidación secuencial.
      const lineDefs = [
        makePricingLine({
          lineKey: 'l1',
          productId: p1,
          categoryId: catId,
          unitPrice: 11.11,
          quantity: 1,
          taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 19 })],
        }),
        makePricingLine({
          lineKey: 'l2',
          productId: p2,
          categoryId: catId,
          unitPrice: 14.29,
          quantity: 1,
          taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 19 })],
        }),
        makePricingLine({
          lineKey: 'l3',
          productId: p3,
          categoryId: catId,
          unitPrice: 23.81,
          quantity: 1,
          taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'inc', taxRate: 8 })],
        }),
      ];

      const whole = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: false,
        lines: lineDefs,
      });
      expect(whole.promotionDiscountAmount).toBe(13.22);
      expect(whole.total).toBe(42.72);

      // Liquidar línea 2 primero y recalcular el resto: las líneas abiertas conservan su total exacto.
      const settledLine2 = whole.lines[1]!;
      const initialOpen0 = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: false,
        lines: [
          { ...lineDefs[0]!, includeInOutput: true },
          { ...lineDefs[1]!, includeInOutput: false },
          { ...lineDefs[2]!, includeInOutput: false },
        ],
      });
      const afterSettle2Open0 = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: false,
        lines: [
          { ...lineDefs[0]!, includeInOutput: true },
          {
            ...lineDefs[1]!,
            settled: true,
            includeInOutput: false,
            settledPrePromoTotal: 17.01,
            settledPromotions: settledLine2.promotions.map(p => ({
              promotionId: p.promotionId,
              discountAmount: p.discountAmount,
              combinable: p.combinable,
            })),
          },
          { ...lineDefs[2]!, includeInOutput: false },
        ],
      });
      expect(afterSettle2Open0.total).toBe(initialOpen0.total);
      expect(afterSettle2Open0.fingerprint).toBe(initialOpen0.fingerprint);

      const afterSettle2AllOpen = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: false,
        lines: [
          { ...lineDefs[0]!, includeInOutput: true },
          {
            ...lineDefs[1]!,
            settled: true,
            includeInOutput: false,
            settledPrePromoTotal: 17.01,
            settledPromotions: settledLine2.promotions.map(p => ({
              promotionId: p.promotionId,
              discountAmount: p.discountAmount,
              combinable: p.combinable,
            })),
          },
          { ...lineDefs[2]!, includeInOutput: true },
        ],
      });
      expect(Number((settledLine2.lineTotal + afterSettle2AllOpen.total).toFixed(2))).toBe(
        whole.total
      );

      // Caso B: 10.01 (0%), 11.11 (19% IVA), 14.28 (8% INC) -> descuento exacto igual a unidad más barata (10.01).
      const caseB = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: false,
        lines: [
          makePricingLine({
            lineKey: 'b1',
            productId: p4,
            categoryId: catId,
            unitPrice: 10.01,
            quantity: 1,
            taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 0 })],
          }),
          makePricingLine({
            lineKey: 'b2',
            productId: p1,
            categoryId: catId,
            unitPrice: 11.11,
            quantity: 1,
            taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 19 })],
          }),
          makePricingLine({
            lineKey: 'b3',
            productId: p5,
            categoryId: catId,
            unitPrice: 14.28,
            quantity: 1,
            taxComponents: [legacyComponent({ vatRateId: null, taxKind: 'inc', taxRate: 8 })],
          }),
        ],
      });
      expect(caseB.promotionDiscountAmount).toBe(10.01);
    } finally {
      pausePromo(promoCat2x1);
    }
  });

  it('mantiene paridad entre precuenta y completeDraft cuando el descuento de encabezado supera el total promocionado', async () => {
    const dishId = await createProduct({ name: 'Plato Header Discount', price: 10000 });
    const tableId = await createTable(`Mesa Header ${nanoid(4)}`);
    const opened = await cashier().restaurantServices.openCheck({
      tableId,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    db.update(sales).set({ discountAmount: 8000 }).where(eq(sales.id, opened.id)).run();
    const promo50 = activatePromo({
      name: '50% Plato Header',
      ruleKind: 'percentage',
      discountPct: 50,
      productId: dishId,
    });

    try {
      expect(() =>
        buildRestaurantPrecheck(db, {
          tenantId,
          callerSiteId: siteId,
          actorId: adminId,
          tableId,
        })
      ).toThrow(/Discounts exceed the quoted checkout total/i);

      await cashier().sales.resume({ saleId: opened.id });
      expect(() =>
        quotePersistedDraftPromotions(db, {
          tenantId,
          siteId,
          saleId: opened.id,
          customerId: null,
          nowIso: new Date().toISOString(),
        })
      ).toThrow(/Discounts exceed the quoted checkout total/i);

      // Si el descuento de encabezado cabe dentro del total promocionado, ambos coinciden exactamente.
      db.update(sales).set({ discountAmount: 2000 }).where(eq(sales.id, opened.id)).run();
      const precheckOk = buildRestaurantPrecheck(db, {
        tenantId,
        callerSiteId: siteId,
        actorId: adminId,
        tableId,
      });
      const quoteOk = quotePersistedDraftPromotions(db, {
        tenantId,
        siteId,
        saleId: opened.id,
        customerId: null,
        nowIso: new Date().toISOString(),
      });
      expect(precheckOk.baseTotal).toBe(3000);
      expect(quoteOk.total).toBe(3000);
    } finally {
      pausePromo(promo50);
      await manager().sales.discardDraft({ saleId: opened.id });
    }
  });

  it('bloquea fuga de promociones de otra sede en borradores de restaurante sin cashSessionId', async () => {
    const company = db.select().from(companies).where(eq(companies.tenantId, tenantId)).get()!;
    const siteBId = nanoid();
    const now = new Date().toISOString();
    db.insert(sites)
      .values({
        id: siteBId,
        tenantId,
        companyId: company.id,
        name: `Sede B ${nanoid(4)}`,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    const dishId = await createProduct({ name: 'Plato Sede A', price: 10000 });
    const promoSiteB = activatePromo({
      name: 'Solo Sede B 50%',
      ruleKind: 'percentage',
      discountPct: 50,
      siteId: siteBId,
      productId: dishId,
    });
    const tableA = await createTable(`Mesa Sede A ${nanoid(4)}`);
    const openedA = await cashier().restaurantServices.openCheck({
      tableId: tableA,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });
    // Simula un borrador de mesa reanudado sin cashSessionId asignado todavía.
    db.update(sales)
      .set({ cashSessionId: null, suspendedAt: null })
      .where(eq(sales.id, openedA.id))
      .run();

    try {
      expect(() =>
        quotePersistedDraftPromotions(db, {
          tenantId,
          siteId: siteBId,
          saleId: openedA.id,
          customerId: null,
          nowIso: now,
        })
      ).toThrow(/Complete the draft at the site where its inventory was reserved/i);
    } finally {
      pausePromo(promoSiteB);
      await manager().sales.discardDraft({ saleId: openedA.id });
    }
  });

  it('expone promotionId único en cada promoción de la precuenta cuando dos reglas combinables comparten nombre', async () => {
    const dishId = await createProduct({ name: 'Plato Doble Promo', price: 10000 });
    const sharedName = `Promo Especial ${nanoid(4)}`;
    const promo1 = activatePromo({
      name: sharedName,
      ruleKind: 'percentage',
      discountPct: 10,
      priority: 20,
      combinable: true,
      productId: dishId,
    });
    const promo2 = activatePromo({
      name: sharedName,
      ruleKind: 'percentage',
      discountPct: 5,
      priority: 10,
      combinable: true,
      productId: dishId,
    });
    const tableId = await createTable(`Mesa Clave Unica ${nanoid(4)}`);
    const opened = await cashier().restaurantServices.openCheck({
      tableId,
      guestCount: 2,
      priceTier: 1,
      diners: [],
      items: [
        {
          productId: dishId,
          unitId: baseUnitId,
          quantity: 1,
          unitPrice: 10000,
          discount: 0,
          taxRate: 0,
          courseKey: 'main',
          modifiers: [],
        },
      ],
    });

    try {
      const precheck = buildRestaurantPrecheck(db, {
        tenantId,
        callerSiteId: siteId,
        actorId: adminId,
        tableId,
      });
      const itemPromos = precheck.items[0]!.promotions;
      expect(itemPromos).toHaveLength(2);
      expect(itemPromos.map(p => p.name)).toEqual([sharedName, sharedName]);
      expect(new Set(itemPromos.map(p => p.promotionId)).size).toBe(2);
      expect(itemPromos.map(p => p.promotionId)).toEqual([promo1.id, promo2.id]);
    } finally {
      pausePromo(promo1);
      pausePromo(promo2);
      await manager().sales.discardDraft({ saleId: opened.id });
    }
  });

  it('mantiene paridad exacta del descuento en notas crédito de devolución total y parcial con tasas fraccionarias (3x2)', async () => {
    const prod3x2 = await createProduct({ name: 'Devolucion 3x2', price: 10000, taxRate: 0 });
    const promo3x2 = activatePromo({
      name: '3x2 Devolucion Exacta',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 3,
      payQuantity: 2,
      productId: prod3x2,
    });

    try {
      // 1. Devolución total: 3x 10,000 con 3x2 (discount = 33.33, total = 20,000) debe emitir 10,000.00 en la NC.
      const fullQuote = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
        ],
      });
      const fullSale = await cashier().sales.create({
        items: [
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
        ],
        paymentMethod: 'cash',
        amountReceived: fullQuote.total,
        promotionFingerprint: fullQuote.fingerprint,
      });
      expect((await resolveLines(db, tenantId, fullSale.id))[0]?.discountAmount).toBe(10000);

      const fullRet = await manager().sales.returnSale({
        id: fullSale.id,
        reason: 'Devolución total 3x2',
      });
      const fullRetId = fullRet.returnId!;
      const fullRetRow = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, fullRetId))
        .get()!;
      expect(fullRetRow.discountAmount).toBe(10000);

      const fullRetSnap = await resolveFiscalDocumentSnapshot(db, {
        tenantId,
        source: 'return',
        sourceId: fullRetId,
        saleId: fullSale.id,
        sale: { subtotal: 20000, taxAmount: 0, discountAmount: 0, total: 20000 },
      });
      expect(fullRetSnap.lines[0]?.discountAmount).toBe(10000);
      const ncXml = buildColombiaUbl21DraftXml(
        {
          tenantId,
          source: 'return',
          sourceId: fullRetId,
          kind: 'NC',
          environment: '2',
          issuerNit: '900373115',
          issuerName: 'Empresa Prueba',
          issueDate: '2026-12-26',
          issueTime: '12:00:00-05:00',
          currencyCode: 'COP',
          localeCode: 'es-CO',
          resolution: {
            id: 'res-nc-test',
            resolutionNumber: '18760000001',
            prefix: 'NC',
            consecutive: 1,
            documentNumber: 'NC1',
            technicalKey: null,
          },
          buyer: {
            taxId: '222222222222',
            taxIdTypeCode: '13',
            name: 'Consumidor Final',
            email: null,
            address: null,
            city: null,
            department: null,
            country: 'CO',
          },
          paymentMethod: 'cash',
          subtotal: 20000,
          ivaAmount: 0,
          incAmount: 0,
          icaAmount: 0,
          discountAmount: 0,
          totalAmount: 20000,
          lines: toAdapterLines(fullRetSnap.lines),
        },
        '0'.repeat(96)
      );
      expect(ncXml).toContain('<cbc:Amount currencyID="COP">10000.00</cbc:Amount>');
      expect(ncXml).toContain('<cbc:PriceAmount currencyID="COP">10000.00</cbc:PriceAmount>');

      // 2. Devoluciones parciales (1 + 2 unidades): las cuotas deben sumar exactamente 10,000.00.
      const partialQuote = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
        ],
      });
      const partialSale = await cashier().sales.create({
        items: [
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
        ],
        paymentMethod: 'cash',
        amountReceived: partialQuote.total,
        promotionFingerprint: partialQuote.fingerprint,
      });
      const partialItem = db
        .select()
        .from(saleItems)
        .where(eq(saleItems.saleId, partialSale.id))
        .get()!;
      const part1 = await manager().sales.returnSale({
        id: partialSale.id,
        items: [{ saleItemId: partialItem.id, quantity: 1 }],
        reason: 'Devolución parcial 1',
      });
      const part2 = await manager().sales.returnSale({
        id: partialSale.id,
        items: [{ saleItemId: partialItem.id, quantity: 2 }],
        reason: 'Devolución parcial 2',
      });
      const disc1 = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, part1.returnId!))
        .get()!.discountAmount;
      const disc2 = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, part2.returnId!))
        .get()!.discountAmount;
      expect(disc1).toBe(3333.33);
      expect(disc2).toBe(6666.67);
    } finally {
      pausePromo(promo3x2);
    }
  });

  it('preserva inmutabilidad fiscal histórica al alternar priceIncludesTax en reintentos, anulaciones y devoluciones', async () => {
    const prevSettings =
      (db.select({ settings: tenants.settings }).from(tenants).where(eq(tenants.id, tenantId)).get()
        ?.settings as Record<string, unknown> | null) ?? {};

    const prodPct = await createProduct({ name: 'IVA Promo 10', price: 10000, taxRate: 19 });
    const prod3x2 = await createProduct({ name: 'IVA Promo 3x2', price: 10000, taxRate: 19 });
    const prodManual = await createProduct({ name: 'IVA Sin Promo', price: 10000, taxRate: 19 });

    const promo10 = activatePromo({
      name: '10% Inmutabilidad',
      ruleKind: 'percentage',
      discountPct: 10,
      productId: prodPct,
    });
    const promo3x2 = activatePromo({
      name: '3x2 Inmutabilidad',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 3,
      payQuantity: 2,
      productId: prod3x2,
    });

    const setPriceIncludesTax = (value: boolean) => {
      db.update(tenants)
        .set({ settings: { ...prevSettings, pricing: { priceIncludesTax: value } } })
        .where(eq(tenants.id, tenantId))
        .run();
    };

    try {
      // --- A. Venta con priceIncludesTax: false, luego flip a true ---
      setPriceIncludesTax(false);

      // A1. Solo línea promocionada: 1x 10,000 con 19% IVA y 10% promo -> discountAmount = 1,000.00.
      const qExclOnly = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 0 },
        ],
      });
      const sExclOnly = await cashier().sales.create({
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 0 },
        ],
        paymentMethod: 'cash',
        amountReceived: qExclOnly.total,
        promotionFingerprint: qExclOnly.fingerprint,
      });

      // A2. Promocionada con descuento manual previo (prePromoTotal < gross), 3x2 fraccionaria y línea sin promo.
      const qExclMixed = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 30 },
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
          {
            productId: prodManual,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 10000,
            discount: 15,
          },
        ],
      });
      const sExclMixed = await manager().sales.create({
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 30 },
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
          {
            productId: prodManual,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 10000,
            discount: 15,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: qExclMixed.total,
        promotionFingerprint: qExclMixed.fingerprint,
      });

      // A3. Solo línea con manual 30% + promo 10% (sin línea unpromoted acompañante ni total > gross).
      const qExclComboOnly = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 30 },
        ],
      });
      const sExclComboOnly = await manager().sales.create({
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 30 },
        ],
        paymentMethod: 'cash',
        amountReceived: qExclComboOnly.total,
        promotionFingerprint: qExclComboOnly.fingerprint,
      });

      // Flip de false -> true DESPUÉS de completadas las ventas.
      setPriceIncludesTax(true);

      expect((await resolveLines(db, tenantId, sExclOnly.id))[0]?.discountAmount).toBe(1000);
      const retExclOnly = await manager().sales.returnSale({
        id: sExclOnly.id,
        reason: 'Flip false->true',
      });
      const retExclOnlyItem = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, retExclOnly.returnId!))
        .get()!;
      expect(retExclOnlyItem.discountAmount).toBe(1000);

      expect((await resolveLines(db, tenantId, sExclComboOnly.id))[0]?.discountAmount).toBe(3700);
      const retExclCombo = await manager().sales.returnSale({
        id: sExclComboOnly.id,
        reason: 'Flip false->true manual+promo',
      });
      expect(
        db
          .select()
          .from(saleReturnItems)
          .where(eq(saleReturnItems.saleReturnId, retExclCombo.returnId!))
          .get()!.discountAmount
      ).toBe(3700);

      const resolvedExclMixed = await resolveLines(db, tenantId, sExclMixed.id);
      expect(resolvedExclMixed.find(l => l.productId === prodPct)?.discountAmount).toBe(3700);
      expect(resolvedExclMixed.find(l => l.productId === prod3x2)?.discountAmount).toBe(10000);
      expect(resolvedExclMixed.find(l => l.productId === prodManual)?.discountAmount).toBe(1500);

      const retExclMixed = await manager().sales.returnSale({
        id: sExclMixed.id,
        reason: 'Flip false->true mixta',
      });
      const retExclMixedRows = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, retExclMixed.returnId!))
        .all();
      expect(retExclMixedRows.find(r => r.productId === prodPct)?.discountAmount).toBe(3700);
      expect(retExclMixedRows.find(r => r.productId === prod3x2)?.discountAmount).toBe(10000);
      expect(retExclMixedRows.find(r => r.productId === prodManual)?.discountAmount).toBe(1500);

      // --- B. Venta con priceIncludesTax: true, luego flip a false ---
      setPriceIncludesTax(true);

      const qIncl = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 0 },
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
        ],
      });
      const sIncl = await cashier().sales.create({
        items: [
          { productId: prodPct, unitId: baseUnitId, quantity: 1, unitPrice: 10000, discount: 0 },
          { productId: prod3x2, unitId: baseUnitId, quantity: 3, unitPrice: 10000, discount: 0 },
        ],
        paymentMethod: 'cash',
        amountReceived: qIncl.total,
        promotionFingerprint: qIncl.fingerprint,
      });

      const sInclUnpromo = await manager().sales.create({
        items: [
          {
            productId: prodManual,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 10000,
            discount: 15,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: 8500,
      });

      // Flip de true -> false DESPUÉS de completadas las ventas.
      setPriceIncludesTax(false);

      const resolvedIncl = await resolveLines(db, tenantId, sIncl.id);
      expect(resolvedIncl.find(l => l.productId === prodPct)?.discountAmount).toBe(1000);
      expect(resolvedIncl.find(l => l.productId === prod3x2)?.discountAmount).toBe(10000);

      const retIncl = await manager().sales.returnSale({
        id: sIncl.id,
        reason: 'Flip true->false',
      });
      const retInclRows = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, retIncl.returnId!))
        .all();
      expect(retInclRows.find(r => r.productId === prodPct)?.discountAmount).toBe(1000);
      expect(retInclRows.find(r => r.productId === prod3x2)?.discountAmount).toBe(10000);

      expect((await resolveLines(db, tenantId, sInclUnpromo.id))[0]?.discountAmount).toBe(1500);
      const retInclUnpromo = await manager().sales.returnSale({
        id: sInclUnpromo.id,
        reason: 'Flip true->false sin promo',
      });
      expect(
        db
          .select()
          .from(saleReturnItems)
          .where(eq(saleReturnItems.saleReturnId, retInclUnpromo.returnId!))
          .get()!.discountAmount
      ).toBe(1500);
    } finally {
      pausePromo(promo10);
      pausePromo(promo3x2);
      db.update(tenants).set({ settings: prevSettings }).where(eq(tenants.id, tenantId)).run();
    }
  });

  it('excluye líneas con total cero por redondeo de medio centavo en splitLineTax de pools NxM y minQuantity', async () => {
    const beerId = await createProduct({ name: 'Cerveza Medio Centavo', price: 10000 });
    const promo2x1 = activatePromo({
      name: '2x1 Medio Centavo',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 2,
      payQuantity: 1,
      productId: beerId,
    });

    try {
      // Línea fresca 0.01 con 50% descuento manual => splitLineTax produce lineTotal = 0.00.
      const qNxm = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: true,
        lines: [
          makePricingLine({ lineKey: 'paid:1', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({ lineKey: 'paid:2', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({
            lineKey: 'zero-half-cent',
            productId: beerId,
            unitPrice: 0.01,
            quantity: 1,
            manualDiscountRate: 50,
          }),
        ],
      });
      expect(qNxm.promotionDiscountAmount).toBe(10000);
      expect(qNxm.total).toBe(10000);
    } finally {
      pausePromo(promo2x1);
    }

    const promoMinQty = activatePromo({
      name: '20% Min 2 Medio Centavo',
      ruleKind: 'percentage',
      discountPct: 20,
      minQuantity: 2,
      productId: beerId,
    });
    try {
      const qMin = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: true,
        lines: [
          makePricingLine({ lineKey: 'paid:1', productId: beerId, unitPrice: 10000, quantity: 1 }),
          makePricingLine({
            lineKey: 'zero-half-cent',
            productId: beerId,
            unitPrice: 0.01,
            quantity: 1,
            manualDiscountRate: 50,
          }),
        ],
      });
      expect(qMin.promotionDiscountAmount).toBe(0);
      expect(qMin.total).toBe(10000);
    } finally {
      pausePromo(promoMinQty);
    }
  });

  it('mantiene componentes de impuesto no negativos al escalar líneas promocionadas con remanente negativo', async () => {
    const prodId = await createProduct({ name: 'Triple Impuesto 0.5', price: 10.01, taxRate: 1.5 });
    const now = new Date().toISOString();
    const rateIds = [nanoid(), nanoid(), nanoid()];
    for (let i = 0; i < rateIds.length; i += 1) {
      db.insert(vatRates)
        .values({
          id: rateIds[i]!,
          tenantId,
          name: `Tasa 0.5% #${i + 1}`,
          rate: 0.5,
          kind: 'iva',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      db.insert(productTaxComponents)
        .values({
          id: nanoid(),
          tenantId,
          productId: prodId,
          componentKey: `vat:${rateIds[i]!}`,
          vatRateId: rateIds[i]!,
          taxKind: 'iva',
          taxRate: 0.5,
          position: i,
          createdAt: now,
          updatedAt: now,
        })
        .run();
    }

    const promoFixed = activatePromo({
      name: 'Monto Fijo Remanente Negativo',
      ruleKind: 'fixed_amount',
      discountPct: 0,
      discountAmount: 9,
      productId: prodId,
    });

    try {
      const components = rateIds.map((vatRateId, position) => ({
        componentKey: `vat:${vatRateId}`,
        vatRateId,
        taxKind: 'iva' as const,
        taxRate: 0.5,
        position,
      }));
      // 10.01 - 9.00 = 1.01 -> lineBase = 1.00, lineTax = 0.01; 3 componentes a 0.5% redondean a 0.01 c/u (remanente -0.02).
      const quote = quotePromotions(db, {
        tenantId,
        siteId,
        customerId: null,
        priceIncludesTax: true,
        lines: [
          makePricingLine({
            lineKey: 'triple-tax',
            productId: prodId,
            unitPrice: 10.01,
            quantity: 1,
            taxComponents: components,
          }),
        ],
      });
      const quotedLine = quote.lines[0]!;
      expect(quotedLine.lineTotal).toBe(1.01);
      expect(quotedLine.lineBase).toBe(1.0);
      expect(quotedLine.lineTax).toBe(0.01);
      expect(quotedLine.taxComponents.every(c => c.taxAmount >= 0)).toBe(true);
      expect(
        Number(quotedLine.taxComponents.reduce((sum, c) => sum + c.taxAmount, 0).toFixed(2))
      ).toBe(0.01);

      // Persistencia real en sale_item_tax_components (debe respetar chk_sale_item_tax_components_tax_nonneg).
      const rpcQuote = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prodId, unitId: baseUnitId, quantity: 1, unitPrice: 10.01, discount: 0 },
        ],
      });
      const createdSale = await cashier().sales.create({
        items: [
          { productId: prodId, unitId: baseUnitId, quantity: 1, unitPrice: 10.01, discount: 0 },
        ],
        paymentMethod: 'cash',
        amountReceived: Math.ceil(rpcQuote.total),
        promotionFingerprint: rpcQuote.fingerprint,
      });
      const itemRow = db
        .select()
        .from(saleItems)
        .where(eq(saleItems.saleId, createdSale.id))
        .get()!;
      const persistedComponents = db
        .select()
        .from(saleItemTaxComponents)
        .where(eq(saleItemTaxComponents.saleItemId, itemRow.id))
        .all();
      expect(persistedComponents).toHaveLength(3);
      expect(persistedComponents.every(c => c.taxAmount >= 0)).toBe(true);
      expect(Number(persistedComponents.reduce((sum, c) => sum + c.taxAmount, 0).toFixed(2))).toBe(
        0.01
      );
    } finally {
      pausePromo(promoFixed);
    }
  });

  it('evita TAX_COMPONENTS_INVALID en 3x0.5% IVA para base 1.01, promo 90% sobre 10.10 y NxM 3x1 sobre 3x1.01', async () => {
    const createTripleTaxProduct = async (name: string, price: number) => {
      const prodId = await createProduct({ name, price, taxRate: 1.5 });
      const now = new Date().toISOString();
      for (let i = 0; i < 3; i += 1) {
        const rateId = nanoid();
        db.insert(vatRates)
          .values({
            id: rateId,
            tenantId,
            name: `IVA 0.5% ${name} #${i + 1}`,
            rate: 0.5,
            kind: 'iva',
            isActive: true,
            createdAt: now,
            updatedAt: now,
          })
          .run();
        db.insert(productTaxComponents)
          .values({
            id: nanoid(),
            tenantId,
            productId: prodId,
            componentKey: `vat:${rateId}`,
            vatRateId: rateId,
            taxKind: 'iva',
            taxRate: 0.5,
            position: i,
            createdAt: now,
            updatedAt: now,
          })
          .run();
      }
      return prodId;
    };

    const prod1010 = await createTripleTaxProduct('Triple 10.10', 10.1);
    const prod101 = await createTripleTaxProduct('Triple 1.01', 1.01);
    const prodNxm = await createTripleTaxProduct('Triple NxM 1.01', 1.01);

    const promo90 = activatePromo({
      name: 'Descuento 90% Triple 0.5',
      ruleKind: 'percentage',
      discountPct: 90,
      productId: prod1010,
    });
    const promo3x1 = activatePromo({
      name: '3x1 Triple 0.5',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 3,
      payQuantity: 1,
      minQuantity: 3,
      productId: prodNxm,
    });

    try {
      // 1) 10.10 con 90% de descuento por promoción.
      const q90 = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prod1010, unitId: baseUnitId, quantity: 1, unitPrice: 10.1, discount: 0 },
        ],
      });
      expect(q90.lines[0]!.lineTotal).toBe(1.01);
      expect(q90.lines[0]!.lineTax).toBe(0.01);
      expect(q90.lines[0]!.taxComponents.every(c => c.taxAmount >= 0)).toBe(true);
      expect(
        Number(q90.lines[0]!.taxComponents.reduce((s, c) => s + c.taxAmount, 0).toFixed(2))
      ).toBe(0.01);

      const sale90 = await cashier().sales.create({
        items: [
          { productId: prod1010, unitId: baseUnitId, quantity: 1, unitPrice: 10.1, discount: 0 },
        ],
        paymentMethod: 'cash',
        amountReceived: Math.ceil(q90.total),
        promotionFingerprint: q90.fingerprint,
      });
      const item90 = db.select().from(saleItems).where(eq(saleItems.saleId, sale90.id)).get()!;
      const comps90 = db
        .select()
        .from(saleItemTaxComponents)
        .where(eq(saleItemTaxComponents.saleItemId, item90.id))
        .all();
      expect(comps90.every(c => c.taxAmount >= 0)).toBe(true);
      expect(Number(comps90.reduce((s, c) => s + c.taxAmount, 0).toFixed(2))).toBe(0.01);

      // 2) Línea base 1.01 sin promoción.
      const qBase = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prod101, unitId: baseUnitId, quantity: 1, unitPrice: 1.01, discount: 0 },
        ],
      });
      expect(qBase.lines[0]!.lineTotal).toBe(1.01);
      expect(qBase.lines[0]!.lineTax).toBe(0.01);
      expect(qBase.lines[0]!.taxComponents.every(c => c.taxAmount >= 0)).toBe(true);
      expect(
        Number(qBase.lines[0]!.taxComponents.reduce((s, c) => s + c.taxAmount, 0).toFixed(2))
      ).toBe(0.01);

      // 3) 3x1.01 con promoción NxM 3x1 en una sola línea.
      const q3x1 = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          { productId: prodNxm, unitId: baseUnitId, quantity: 3, unitPrice: 1.01, discount: 0 },
        ],
      });
      expect(q3x1.lines[0]!.lineTotal).toBe(1.01);
      expect(q3x1.lines[0]!.lineTax).toBe(0.01);
      expect(q3x1.lines[0]!.taxComponents.every(c => c.taxAmount >= 0)).toBe(true);
      expect(
        Number(q3x1.lines[0]!.taxComponents.reduce((s, c) => s + c.taxAmount, 0).toFixed(2))
      ).toBe(0.01);
    } finally {
      pausePromo(promo90);
      pausePromo(promo3x1);
    }
  });

  it('congela price_includes_tax en sales para preservar paridad fiscal en splitEqual COP, descuentos altos y respaldo legado', async () => {
    const prevSettings = db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantId))
      .get()?.settings;
    const setPriceIncludesTax = (value: boolean) => {
      const parsed =
        prevSettings && typeof prevSettings === 'object'
          ? (prevSettings as Record<string, unknown>)
          : {};
      db.update(tenants)
        .set({
          settings: {
            ...parsed,
            pricing: {
              ...(parsed.pricing && typeof parsed.pricing === 'object'
                ? (parsed.pricing as Record<string, unknown>)
                : {}),
              priceIncludesTax: value,
            },
          },
        })
        .where(eq(tenants.id, tenantId))
        .run();
    };

    const prodSplit = await createProduct({ name: 'Plato Split COP', price: 10000, taxRate: 19 });
    const prodHighInc1 = await createProduct({
      name: 'Alto Descuento Inc 1',
      price: 10000,
      taxRate: 19,
    });
    const prodHighInc2 = await createProduct({
      name: 'Alto Descuento Inc 2',
      price: 100000,
      taxRate: 19,
    });
    const prodHighExc = await createProduct({
      name: 'Alto Descuento Exc',
      price: 50000,
      taxRate: 5,
    });

    const promoSplit10 = activatePromo({
      name: 'Split COP 10%',
      ruleKind: 'percentage',
      discountPct: 10,
      productId: prodSplit,
    });
    const promoFixedInc = activatePromo({
      name: 'Fijo 9995.50',
      ruleKind: 'fixed_amount',
      discountPct: 0,
      discountAmount: 9995.5,
      productId: prodHighInc1,
    });
    const promo3x2Inc = activatePromo({
      name: '3x2 Alto Manual',
      ruleKind: 'nxm',
      discountPct: 0,
      buyQuantity: 3,
      payQuantity: 2,
      minQuantity: 3,
      productId: prodHighInc2,
    });
    const promoFixedExc = activatePromo({
      name: 'Fijo Exc 47200',
      ruleKind: 'fixed_amount',
      discountPct: 0,
      discountAmount: 47200,
      productId: prodHighExc,
    });

    try {
      // 1) splitEqual de 3 vías en COP (10,000 COP, IVA 19%, 10% promo, priceIncludesTax=true):
      //    Cuenta 1 tiene qty=0.333334, gross=3333.34, prePromoTotal=3334.00 > gross.
      setPriceIncludesTax(true);
      const tableSplitCop = await createTable(`Mesa Split COP ${nanoid(4)}`);
      const openedSplit = await cashier().restaurantServices.openCheck({
        tableId: tableSplitCop,
        guestCount: 3,
        priceTier: 1,
        diners: [],
        items: [
          {
            productId: prodSplit,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 10000,
            discount: 0,
            taxRate: 19,
            courseKey: 'main',
            modifiers: [],
          },
        ],
      });
      const stCop = await cashier().restaurantServices.getTableState({ tableId: tableSplitCop });
      const splitCop = await manager().restaurantServices.splitEqual({
        tableId: tableSplitCop,
        checkId: stCop.checks[0]!.id,
        expectedCheckVersion: stCop.checks[0]!.version,
        parts: 3,
      });
      const childSaleIds = splitCop.checks
        .map(check => check.saleId)
        .filter(id => id !== openedSplit.id);
      for (const childId of childSaleIds) {
        const childRow = db
          .select({ priceIncludesTax: sales.priceIncludesTax })
          .from(sales)
          .where(eq(sales.id, childId))
          .get();
        expect(childRow?.priceIncludesTax).toBe(true);
      }

      await cashier().sales.resume({ saleId: openedSplit.id });
      const qSplit1 = await cashier().sales.quotePromotions({
        mode: 'fromDraft',
        saleId: openedSplit.id,
      });
      await cashier().sales.completeDraft({
        saleId: openedSplit.id,
        paymentMethod: 'cash',
        amountReceived: Math.ceil(qSplit1.total),
        promotionFingerprint: qSplit1.fingerprint,
      });
      expect(
        db
          .select({ priceIncludesTax: sales.priceIncludesTax })
          .from(sales)
          .where(eq(sales.id, openedSplit.id))
          .get()?.priceIncludesTax
      ).toBe(true);

      // Voltear configuración después del cobro no debe alterar el descuento fiscal.
      setPriceIncludesTax(false);
      const resolvedSplit1 = await resolveLines(db, tenantId, openedSplit.id);
      expect(resolvedSplit1[0]!.discountAmount).toBe(332.74);

      const retSplit1 = await manager().sales.returnSale({
        id: openedSplit.id,
        reason: 'Devolución splitEqual COP tras cambio de priceIncludesTax',
      });
      const retSplit1Row = db
        .select()
        .from(saleReturnItems)
        .where(eq(saleReturnItems.saleReturnId, retSplit1.returnId!))
        .get()!;
      expect(retSplit1Row.discountAmount).toBe(332.74);

      for (const childId of childSaleIds) {
        await manager().sales.discardDraft({ saleId: childId });
      }

      // 2) Descuentos altos en modo inclusive (true -> no debe derivar como false).
      setPriceIncludesTax(true);
      const qHighInc1 = await cashier().sales.quotePromotions({
        mode: 'fresh',
        items: [
          {
            productId: prodHighInc1,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 10000,
            discount: 0,
          },
        ],
      });
      const sHighInc1 = await cashier().sales.create({
        items: [
          {
            productId: prodHighInc1,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 10000,
            discount: 0,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: Math.ceil(qHighInc1.total),
        promotionFingerprint: qHighInc1.fingerprint,
      });

      const qHighInc2 = await manager().sales.quotePromotions({
        mode: 'fresh',
        items: [
          {
            productId: prodHighInc2,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 100000,
            discount: 99.95,
          },
        ],
      });
      const sHighInc2 = await manager().sales.create({
        items: [
          {
            productId: prodHighInc2,
            unitId: baseUnitId,
            quantity: 3,
            unitPrice: 100000,
            discount: 99.95,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: Math.ceil(qHighInc2.total),
        promotionFingerprint: qHighInc2.fingerprint,
      });

      // 3) Descuento alto en modo exclusive (false -> no debe derivar como true).
      setPriceIncludesTax(false);
      const qHighExc = await manager().sales.quotePromotions({
        mode: 'fresh',
        items: [
          {
            productId: prodHighExc,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 50000,
            discount: 10,
          },
        ],
      });
      const sHighExc = await manager().sales.create({
        items: [
          {
            productId: prodHighExc,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 50000,
            discount: 10,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: Math.ceil(qHighExc.total),
        promotionFingerprint: qHighExc.fingerprint,
      });

      // Verificar modo inclusive con configuración actual en false.
      expect((await resolveLines(db, tenantId, sHighInc1.id))[0]!.discountAmount).toBe(9995.5);
      const retHighInc1 = await manager().sales.returnSale({
        id: sHighInc1.id,
        reason: 'Alto descuento inclusive fijo',
      });
      expect(
        db
          .select()
          .from(saleReturnItems)
          .where(eq(saleReturnItems.saleReturnId, retHighInc1.returnId!))
          .get()!.discountAmount
      ).toBe(9995.5);

      expect((await resolveLines(db, tenantId, sHighInc2.id))[0]!.discountAmount).toBe(299900);
      const retHighInc2 = await manager().sales.returnSale({
        id: sHighInc2.id,
        reason: 'Alto descuento inclusive manual + 3x2',
      });
      expect(
        db
          .select()
          .from(saleReturnItems)
          .where(eq(saleReturnItems.saleReturnId, retHighInc2.returnId!))
          .get()!.discountAmount
      ).toBe(299900);

      // Voltear configuración a true y verificar venta exclusive.
      setPriceIncludesTax(true);
      expect(
        db
          .select({ priceIncludesTax: sales.priceIncludesTax })
          .from(sales)
          .where(eq(sales.id, sHighExc.id))
          .get()?.priceIncludesTax
      ).toBe(false);
      expect((await resolveLines(db, tenantId, sHighExc.id))[0]!.discountAmount).toBe(49952.38);
      const retHighExc = await manager().sales.returnSale({
        id: sHighExc.id,
        reason: 'Alto descuento exclusive manual + fijo',
      });
      expect(
        db
          .select()
          .from(saleReturnItems)
          .where(eq(saleReturnItems.saleReturnId, retHighExc.returnId!))
          .get()!.discountAmount
      ).toBe(49952.38);

      // 4) Respaldo legado (pre-0128 NULL): 145 * 99.9% sin promo con 5% IVA exclusive
      //    debe inferir false con el mismo orden de redondeo que splitLineTax.
      expect(
        inferHistoricalPriceIncludesTax([
          {
            unitPrice: 145,
            quantity: 1,
            discountPercent: 99.9,
            lineTotal: 0.15,
            taxAmount: 0.01,
            hasPromotions: false,
          },
        ])
      ).toBe(false);

      // Simular fila legada pre-0128 (price_includes_tax = NULL) en resolveLines y returnSale.
      setPriceIncludesTax(false);
      const prodLegacy = await createProduct({ name: 'Legado Pre-0128', price: 145, taxRate: 5 });
      const sLegacy = await manager().sales.create({
        items: [
          {
            productId: prodLegacy,
            unitId: baseUnitId,
            quantity: 1,
            unitPrice: 145,
            discount: 99.9,
          },
        ],
        paymentMethod: 'cash',
        amountReceived: 1,
      });
      db.update(sales).set({ priceIncludesTax: null }).where(eq(sales.id, sLegacy.id)).run();
      setPriceIncludesTax(true);
      expect((await resolveLines(db, tenantId, sLegacy.id))[0]!.discountAmount).toBe(144.85);
      const retLegacy = await manager().sales.returnSale({
        id: sLegacy.id,
        reason: 'Respaldo legado pre-0128',
      });
      expect(
        db
          .select()
          .from(saleReturnItems)
          .where(eq(saleReturnItems.saleReturnId, retLegacy.returnId!))
          .get()!.discountAmount
      ).toBe(144.85);
    } finally {
      pausePromo(promoSplit10);
      pausePromo(promoFixedInc);
      pausePromo(promo3x2Inc);
      pausePromo(promoFixedExc);
      db.update(tenants).set({ settings: prevSettings }).where(eq(tenants.id, tenantId)).run();
    }
  });
});
