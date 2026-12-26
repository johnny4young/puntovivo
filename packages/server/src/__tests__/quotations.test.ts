import { randomUUID } from 'node:crypto';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import {
  makeEnvelopeHeadersProxy,
  makeFreshContextFactory,
} from './utils/criticalCommandFixture.js';
import {
  auditLogs,
  cashMovements,
  cashSessions,
  categories,
  companies,
  customers,
  idempotencyKeys,
  inventoryBalances,
  inventoryMovements,
  operationEvents,
  providers,
  products,
  quotationItemTaxComponents,
  quotationItems,
  quotationSaleLinks,
  quotations,
  saleItemTaxComponents,
  saleItems,
  salePayments,
  sales,
  sequentials,
  sites,
  syncOutbox,
  tenants,
  unitXProduct,
  units,
  users,
  vatRates,
} from '../db/schema.js';
import { ServerErrorWithCode } from '../lib/errorCodes.js';
import { getProductStockTotal } from '../services/inventory-balances.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { __withExpectedTestLogs } from '../logging/logger.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let primarySiteId: string;
let categoryId: string;
let providerId: string;
let vatRateId: string;
let incVatRateId: string;
let baseUnitId: string;
let activeCustomerId: string;
let inactiveCustomerId: string;
let testDeviceId: string;

function createTestContext(): Context {
  const db = getDatabase();
  return {
    req: {
      server: server.app,
      headers: makeEnvelopeHeadersProxy({
        getDeviceId: () => testDeviceId,
        getSiteId: () => primarySiteId,
      }),
      user: {
        userId,
        email: 'admin@localhost',
        role: 'admin',
        tenantId,
      },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: {
      id: userId,
      email: 'admin@localhost',
      role: 'admin',
      tenantId,
    },
    tenantId,
    siteId: primarySiteId,
  };
}

function expectErrorCode(error: unknown, errorCode: string) {
  expect(error).toBeInstanceOf(TRPCError);
  const cause = (error as TRPCError).cause;
  expect(cause).toBeInstanceOf(ServerErrorWithCode);
  expect((cause as ServerErrorWithCode).errorCode).toBe(errorCode);
}

describe('Quotations tRPC Router', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();

    const seededUser = await db
      .select()
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!seededUser) throw new Error('Expected seeded admin user');
    tenantId = seededUser.tenantId;
    userId = seededUser.id;

    const mainSite = await db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!mainSite) throw new Error('Expected seeded main site');
    primarySiteId = mainSite.id;

    const seededVatRate = await db
      .select()
      .from(vatRates)
      .where(and(eq(vatRates.tenantId, tenantId), eq(vatRates.name, 'IVA 19%')))
      .get();
    if (!seededVatRate) throw new Error('Expected seeded VAT rate');
    vatRateId = seededVatRate.id;
    const seededIncRate = await db
      .select()
      .from(vatRates)
      .where(and(eq(vatRates.tenantId, tenantId), eq(vatRates.name, 'INC 8%')))
      .get();
    if (!seededIncRate) throw new Error('Expected seeded INC rate');
    incVatRateId = seededIncRate.id;

    const baseUnit = (await db.select().from(units).where(eq(units.tenantId, tenantId)).all()).find(
      unit => unit.abbreviation === 'UND'
    );
    if (!baseUnit) throw new Error('Expected seeded base unit');
    baseUnitId = baseUnit.id;

    categoryId = nanoid();
    providerId = nanoid();
    activeCustomerId = nanoid();
    inactiveCustomerId = nanoid();
    const now = new Date().toISOString();
    await db.insert(categories).values({
      id: categoryId,
      tenantId,
      name: 'Quotation Tests',
      description: null,
      parentId: null,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(providers).values({
      id: providerId,
      tenantId,
      name: 'Quotation Supplier',
      taxId: null,
      phone: null,
      email: null,
      address: null,
      cityId: null,
      contactName: null,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(customers).values([
      {
        id: activeCustomerId,
        tenantId,
        name: 'Active Quote Customer',
        email: null,
        phone: null,
        address: null,
        city: null,
        state: null,
        postalCode: null,
        country: null,
        taxId: null,
        notes: null,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      },
      {
        id: inactiveCustomerId,
        tenantId,
        name: 'Inactive Quote Customer',
        email: null,
        phone: null,
        address: null,
        city: null,
        state: null,
        postalCode: null,
        country: null,
        taxId: null,
        notes: null,
        isActive: false,
        createdAt: now,
        updatedAt: now,
      },
    ]);

    const registration = await registerDeviceService(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'quotations.test',
    });
    testDeviceId = registration.deviceId;
    await appRouter.createCaller(createTestContext()).cashSessions.open({
      registerName: 'Quotation conversion register',
      openingFloat: 0,
      denominations: [],
    });
  });

  afterAll(async () => {
    await server.close();
  });

  function createProduct(overrides: {
    name: string;
    sku: string;
    barcode: string;
    price?: number;
    /**
     * Pass `'iva19'` to attach the seeded IVA 19% rate; defaults to no VAT
     * so totals math is easy to assert in cases that don't care about tax.
     */
    vatProfile?: 'none' | 'iva19' | 'inc8';
  }) {
    const caller = appRouter.createCaller(createTestContext());
    const profile = overrides.vatProfile ?? 'none';
    return caller.products.create({
      name: overrides.name,
      sku: overrides.sku,
      description: null,
      categoryId,
      providerId,
      vatRateId: profile === 'iva19' ? vatRateId : profile === 'inc8' ? incVatRateId : null,
      locationId: null,
      barcode: overrides.barcode,
      imageUrl: null,
      cost: 5,
      initialCost: 4,
      price: overrides.price ?? 100,
      price2: 110,
      price3: 120,
      marginPercent1: 0,
      marginPercent2: 0,
      marginPercent3: 0,
      marginAmount1: 0,
      marginAmount2: 0,
      marginAmount3: 0,
      taxRate: 0,
      stock: 50,
      minStock: 0,
      isActive: true,
      unitAssignments: [{ unitId: baseUnitId, equivalence: 1, price: 100, isBase: true }],
    });
  }

  describe('create', () => {
    it('creates a draft quotation with computed totals and the next sequential number', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const cable = await createProduct({
        name: 'Quote Cable',
        sku: 'Q-CABLE',
        barcode: 'Q-10001',
        price: 100,
        taxRate: 0,
      });

      const result = await caller.quotations.create({
        customerId: activeCustomerId,
        priceTier: 2,
        items: [{ productId: cable.id, quantity: 2, unitPrice: 100, discount: 10, taxRate: 0 }],
        notes: 'Initial quote',
      });

      expect(result.status).toBe('draft');
      expect(result.quotationNumber).toMatch(/^COT-\d{6}$/);
      // 2 * 100 * (1 - 10/100) = 180
      expect(result.total).toBeCloseTo(180);

      const detail = await caller.quotations.getById({ id: result.id });
      expect(detail.subtotal).toBeCloseTo(180);
      expect(detail.taxAmount).toBeCloseTo(0);
      expect(detail.discountAmount).toBeCloseTo(20);
      expect(detail.total).toBeCloseTo(180);
      expect(detail.items).toHaveLength(1);
      expect(detail.items[0]?.total).toBeCloseTo(180);
      expect(detail.customerId).toBe(activeCustomerId);
      expect(detail.customerName).toBe('Active Quote Customer');
      expect(detail.priceTier).toBe(2);
      expect(detail.items[0]).toMatchObject({
        unitId: baseUnitId,
        unitEquivalence: 1,
        unitAbbreviation: 'UND',
        availableStock: 50,
      });
      const listed = await caller.quotations.list();
      expect(listed.items.find(item => item.id === result.id)?.priceTier).toBe(2);
    });

    it('refuses to snapshot a base unit that has been deactivated', async () => {
      // Sale resolution rejects an inactive unit with SALE_UNIT_INVALID. A
      // quotation snapshotted against one is therefore born unconvertible:
      // creation succeeds, and every later attempt to turn it into a sale
      // fails. Creation must fail instead, while the unit is still on screen.
      const db = getDatabase();
      const retiredUnitId = nanoid();
      const now = new Date().toISOString();
      await db.insert(units).values({
        id: retiredUnitId,
        tenantId,
        name: 'Retired Box',
        abbreviation: 'RBX',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      });

      const caller = appRouter.createCaller(createTestContext());
      const product = await createProduct({
        name: `Retired Unit Product ${nanoid(6)}`,
        sku: `Q-RETIRED-${nanoid(6)}`,
        barcode: `Q-RETIRED-${nanoid(6)}`,
      });
      // Re-point the product's authoritative base unit at the unit that is
      // about to be retired, so no other base assignment can stand in.
      await db
        .update(unitXProduct)
        .set({ unitId: retiredUnitId })
        .where(and(eq(unitXProduct.productId, product.id), eq(unitXProduct.isBase, true)))
        .run();

      const item = { productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 };
      // Still active: the quotation is legitimate.
      const created = await caller.quotations.create({ items: [item] });
      expect(created.status).toBe('draft');

      await db
        .update(units)
        .set({ isActive: false })
        .where(and(eq(units.id, retiredUnitId), eq(units.tenantId, tenantId)))
        .run();

      await expect(caller.quotations.create({ items: [item] })).rejects.toMatchObject({
        cause: { errorCode: 'QUOTATION_BASE_UNIT_MISSING' },
      });
    });

    it('allocates distinct quotation numbers for concurrent creates', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const product = await createProduct({
        name: `Concurrent Quote ${nanoid(6)}`,
        sku: `Q-CONCURRENT-${nanoid(6)}`,
        barcode: `Q-CONCURRENT-${nanoid(6)}`,
      });
      const input = {
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      };

      const created = await Promise.all([
        caller.quotations.create(input),
        caller.quotations.create(input),
      ]);

      expect(new Set(created.map(quotation => quotation.quotationNumber))).toHaveLength(2);
      expect(created.every(quotation => /^COT-\d{6}$/.test(quotation.quotationNumber))).toBe(true);
    });

    it('extracts tax from a gross unit price using the per-line tax rate', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const widget = await createProduct({
        name: 'Quote Widget',
        sku: 'Q-WIDGET',
        barcode: 'Q-10002',
        price: 119,
        vatProfile: 'iva19',
      });

      const result = await caller.quotations.create({
        items: [{ productId: widget.id, quantity: 1, unitPrice: 119, discount: 0, taxRate: 19 }],
      });

      const detail = await caller.quotations.getById({ id: result.id });
      // Gross = 119 → base = 100, tax = 19.
      expect(detail.subtotal).toBeCloseTo(100, 5);
      expect(detail.taxAmount).toBeCloseTo(19, 5);
      expect(detail.total).toBeCloseTo(119, 5);
      expect(detail.items[0]?.taxKind).toBe('iva');
    });

    it('freezes IVA and INC components together on a Colombian quotation line', async () => {
      const db = getDatabase();
      const caller = appRouter.createCaller(createTestContext());
      const product = await caller.products.create({
        name: 'Mixed quote product',
        sku: `Q-MIX-${nanoid(6)}`,
        price: 127,
        stock: 1,
        taxComponents: [{ vatRateId }, { vatRateId: incVatRateId }],
      });
      const result = await caller.quotations.create({
        items: [
          {
            productId: product.id,
            quantity: 1,
            unitPrice: 127,
            discount: 0,
            taxRate: 0,
            taxComponents: [{ vatRateId }, { vatRateId: incVatRateId }],
          },
        ],
      });
      const detail = await caller.quotations.getById({ id: result.id });
      expect(detail).toMatchObject({ subtotal: 100, taxAmount: 27, total: 127 });
      expect(detail.items[0]!.taxComponents).toEqual([
        expect.objectContaining({ taxKind: 'iva', taxRate: 19, taxAmount: 19 }),
        expect.objectContaining({ taxKind: 'inc', taxRate: 8, taxAmount: 8 }),
      ]);
      expect(
        await db
          .select()
          .from(quotationItemTaxComponents)
          .where(eq(quotationItemTaxComponents.quotationItemId, detail.items[0]!.id))
      ).toHaveLength(2);

      await expect(
        caller.quotations.create({
          items: [
            {
              productId: product.id,
              quantity: 1,
              unitPrice: 127,
              discount: 0,
              taxRate: 0,
              taxComponents: [{ vatRateId: incVatRateId }, { vatRateId }],
            },
          ],
        })
      ).rejects.toMatchObject({ cause: { errorCode: 'TAX_COMPONENTS_INVALID' } });
    });

    it('falls back to the product VAT when the per-line tax rate is zero', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const widget = await createProduct({
        name: 'Quote Widget VAT-Fallback',
        sku: 'Q-VATFB',
        barcode: 'Q-10003',
        price: 119,
        vatProfile: 'iva19',
      });

      const result = await caller.quotations.create({
        items: [{ productId: widget.id, quantity: 1, unitPrice: 119, discount: 0, taxRate: 0 }],
      });

      const detail = await caller.quotations.getById({ id: result.id });
      expect(detail.taxAmount).toBeCloseTo(19, 5);
      expect(detail.items[0]?.taxRate).toBeCloseTo(19, 5);
    });

    it('freezes INC on the quotation and rejects an IVA-only numeric override', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const db = getDatabase();
      const meal = await createProduct({
        name: 'Quote INC Meal',
        sku: 'Q-INC',
        barcode: 'Q-INC-10001',
        price: 108,
        vatProfile: 'inc8',
      });

      await expect(
        caller.quotations.create({
          items: [{ productId: meal.id, quantity: 1, unitPrice: 119, discount: 0, taxRate: 19 }],
        })
      ).rejects.toSatisfy(error => {
        expectErrorCode(error, 'TAX_RATE_KIND_INVALID');
        return true;
      });

      const result = await caller.quotations.create({
        items: [{ productId: meal.id, quantity: 1, unitPrice: 108, discount: 0, taxRate: 8 }],
      });
      await db.update(products).set({ taxKind: 'iva' }).where(eq(products.id, meal.id)).run();

      const detail = await caller.quotations.getById({ id: result.id });
      expect(detail.items[0]).toMatchObject({ taxKind: 'inc', taxRate: 8, taxAmount: 8 });
    });

    it('rejects a quotation with no line items at the zod layer', async () => {
      const caller = appRouter.createCaller(createTestContext());
      try {
        await caller.quotations.create({ items: [] });
        throw new Error('Expected create to fail');
      } catch (error) {
        // Zod rejects before reaching the service — this surfaces as a
        // TRPCError with `BAD_REQUEST` but no domain ServerErrorWithCode cause.
        expect(error).toBeInstanceOf(TRPCError);
        expect((error as TRPCError).code).toBe('BAD_REQUEST');
      }
    });

    it('rejects a non-positive quantity at the service layer', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const bolt = await createProduct({
        name: 'Quote Bolt Negative',
        sku: 'Q-NEG',
        barcode: 'Q-10004',
      });
      try {
        await caller.quotations.create({
          items: [{ productId: bolt.id, quantity: 0, unitPrice: 10, discount: 0, taxRate: 0 }],
        });
        throw new Error('Expected create to fail');
      } catch (error) {
        // Zod's `.positive()` catches this first.
        expect(error).toBeInstanceOf(TRPCError);
        expect((error as TRPCError).code).toBe('BAD_REQUEST');
      }
    });

    it('rejects an unknown product', async () => {
      const caller = appRouter.createCaller(createTestContext());
      try {
        await caller.quotations.create({
          items: [
            {
              productId: 'unknown-product-id',
              quantity: 1,
              unitPrice: 100,
              discount: 0,
              taxRate: 0,
            },
          ],
        });
        throw new Error('Expected create to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_PRODUCT_NOT_FOUND');
      }
    });

    it('rejects an inactive customer', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const cable = await createProduct({
        name: 'Quote Cable Inactive Cust',
        sku: 'Q-CABL-INACT',
        barcode: 'Q-10005',
      });
      try {
        await caller.quotations.create({
          customerId: inactiveCustomerId,
          items: [{ productId: cable.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
        });
        throw new Error('Expected create to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_CUSTOMER_NOT_FOUND');
      }
    });

    it('rejects an unknown / inactive site', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const cable = await createProduct({
        name: 'Quote Cable Bad Site',
        sku: 'Q-BADSITE',
        barcode: 'Q-10010',
      });
      try {
        await caller.quotations.create({
          siteId: 'no-such-site-id',
          items: [{ productId: cable.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
        });
        throw new Error('Expected create to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_SITE_NOT_FOUND');
      }
    });

    it('does NOT touch inventory_balances or the derived product stock', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const db = getDatabase();
      const screw = await createProduct({
        name: 'Quote Inventory Probe',
        sku: 'Q-INV',
        barcode: 'Q-10006',
        price: 50,
      });

      const stockBefore = getProductStockTotal(db, tenantId, screw.id);

      await caller.quotations.create({
        items: [{ productId: screw.id, quantity: 5, unitPrice: 50, discount: 0, taxRate: 0 }],
      });

      const stockAfter = getProductStockTotal(db, tenantId, screw.id);

      expect(stockAfter).toBe(stockBefore);
    });
  });

  describe('updateStatus', () => {
    async function createDraft() {
      const caller = appRouter.createCaller(createTestContext());
      const product = await createProduct({
        name: `Quote Lifecycle ${nanoid(6)}`,
        sku: `Q-LIFE-${nanoid(6)}`,
        barcode: `Q-LIFE-${nanoid(6)}`,
      });
      return caller.quotations.create({
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      });
    }

    it('transitions draft → sent → accepted, persisting actor + timestamp', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const draft = await createDraft();

      const sent = await caller.quotations.updateStatus({ id: draft.id, status: 'sent' });
      expect(sent.status).toBe('sent');
      expect(sent.statusChangedAt).toBeTruthy();

      const accepted = await caller.quotations.updateStatus({
        id: draft.id,
        status: 'accepted',
      });
      expect(accepted.status).toBe('accepted');

      const detail = await caller.quotations.getById({ id: draft.id });
      expect(detail.status).toBe('accepted');
      expect(detail.statusChangedBy).toBe(userId);
      expect(detail.statusChangedByName).toBe('Administrator');
    });

    it('rejects an invalid transition (rejected → accepted) with the typed error code', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const draft = await createDraft();
      await caller.quotations.updateStatus({ id: draft.id, status: 'rejected' });

      try {
        await caller.quotations.updateStatus({ id: draft.id, status: 'accepted' });
        throw new Error('Expected updateStatus to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_INVALID_STATUS_TRANSITION');
      }
    });

    it('allows accepted → expired as a terminal close', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const draft = await createDraft();
      await caller.quotations.updateStatus({ id: draft.id, status: 'sent' });
      await caller.quotations.updateStatus({ id: draft.id, status: 'accepted' });

      const expired = await caller.quotations.updateStatus({
        id: draft.id,
        status: 'expired',
      });
      expect(expired.status).toBe('expired');

      // Terminal: no further transitions allowed.
      try {
        await caller.quotations.updateStatus({ id: draft.id, status: 'accepted' });
        throw new Error('Expected updateStatus to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_INVALID_STATUS_TRANSITION');
      }
    });

    it('rejects converted as a generic status mutation', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const draft = await createDraft();
      await expect(
        caller.quotations.updateStatus({ id: draft.id, status: 'converted' } as never)
      ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
    });

    it('rejects updating status on an unknown quotation', async () => {
      const caller = appRouter.createCaller(createTestContext());
      try {
        await caller.quotations.updateStatus({ id: 'no-such-quote', status: 'sent' });
        throw new Error('Expected updateStatus to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_NOT_FOUND');
      }
    });

    it('isolates updateStatus to the caller tenant (cross-tenant guard)', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const draft = await createDraft();
      const db = getDatabase();

      // Simulate a caller from another tenant attempting to flip the status.
      // The service runs the SELECT with a tenant guard and then applies the
      // UPDATE with the same tenant guard — a mismatching tenant must hit
      // the `QUOTATION_NOT_FOUND` branch and leave the row untouched.
      const foreignCtx: Context = {
        ...createTestContext(),
        tenantId: 'foreign-tenant',
        user: {
          id: userId,
          email: 'admin@localhost',
          role: 'admin',
          tenantId: 'foreign-tenant',
        },
      };
      const foreignCaller = appRouter.createCaller(foreignCtx);

      try {
        await foreignCaller.quotations.updateStatus({ id: draft.id, status: 'sent' });
        throw new Error('Expected updateStatus to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_NOT_FOUND');
      }

      const row = await db
        .select({ status: quotations.status })
        .from(quotations)
        .where(eq(quotations.id, draft.id))
        .get();
      expect(row?.status).toBe('draft');
    });
  });

  describe('atomic conversion to sale', () => {
    async function createAcceptedQuote(options?: {
      validUntil?: string;
      vatProfile?: 'none' | 'iva19';
    }) {
      const caller = appRouter.createCaller(createTestContext());
      const vatProfile = options?.vatProfile ?? 'none';
      const product = await createProduct({
        name: `Quote Conversion ${nanoid(6)}`,
        sku: `Q-CONVERT-${nanoid(6)}`,
        barcode: `Q-CONVERT-${nanoid(6)}`,
        price: vatProfile === 'iva19' ? 119 : 100,
        vatProfile,
      });
      const quote = await caller.quotations.create({
        customerId: activeCustomerId,
        priceTier: 1,
        validUntil: options?.validUntil,
        items: [
          {
            productId: product.id,
            quantity: 1,
            unitPrice: vatProfile === 'iva19' ? 119 : 100,
            discount: 0,
            taxRate: 0,
          },
        ],
      });
      await caller.quotations.updateStatus({ id: quote.id, status: 'sent' });
      await caller.quotations.updateStatus({ id: quote.id, status: 'accepted' });
      const detail = await caller.quotations.getById({ id: quote.id });
      return { caller, product, quote, detail };
    }

    function saleInput(detail: Awaited<ReturnType<typeof createAcceptedQuote>>['detail']) {
      const item = detail.items[0]!;
      if (!item.unitId) throw new Error('Expected authoritative quotation unit');
      return {
        sourceQuotationId: detail.id,
        customerId: detail.customerId ?? undefined,
        priceTier: detail.priceTier,
        items: [
          {
            productId: item.productId,
            unitId: item.unitId,
            quantity: item.quantity,
            unitPrice: item.unitPrice,
            discount: item.discount,
            sourceQuotationItemId: item.id,
          },
        ],
        paymentMethod: 'cash' as const,
        paymentStatus: 'paid' as const,
        status: 'completed' as const,
        amountReceived: detail.total,
        discountAmount: 0,
      };
    }

    it('creates one authoritative sale, freezes the link and decrements stock once', async () => {
      const db = getDatabase();
      const { caller, product, quote, detail } = await createAcceptedQuote({ vatProfile: 'iva19' });
      const stockBefore = getProductStockTotal(db, tenantId, product.id);

      const sale = await caller.sales.create(saleInput(detail));

      expect(getProductStockTotal(db, tenantId, product.id)).toBe(stockBefore - 1);
      const converted = await caller.quotations.getById({ id: quote.id });
      expect(converted).toMatchObject({
        status: 'converted',
        convertedSaleId: sale.id,
        convertedSaleNumber: sale.saleNumber,
      });
      expect(converted.convertedAt).toBeTruthy();
      expect(
        await db
          .select()
          .from(quotationSaleLinks)
          .where(eq(quotationSaleLinks.quotationId, quote.id))
      ).toHaveLength(1);
    });

    it('allows only one register to convert the same accepted quotation', async () => {
      const db = getDatabase();
      const { caller, quote, detail } = await createAcceptedQuote();
      const input = saleInput(detail);

      const attempts = await Promise.allSettled([
        caller.sales.create(input),
        caller.sales.create(input),
      ]);

      expect(attempts.filter(result => result.status === 'fulfilled')).toHaveLength(1);
      expect(attempts.filter(result => result.status === 'rejected')).toHaveLength(1);
      const rejected = attempts.find(result => result.status === 'rejected');
      expect((rejected as PromiseRejectedResult).reason).toMatchObject({
        cause: { errorCode: 'QUOTATION_ALREADY_CONVERTED' },
      });
      expect(
        await db
          .select()
          .from(quotationSaleLinks)
          .where(eq(quotationSaleLinks.quotationId, quote.id))
      ).toHaveLength(1);
    });

    it('compares quotation validity as an instant when the stored ISO value has an offset', async () => {
      const future = new Date(Date.now() + 60 * 60 * 1000);
      const validUntilWithOffset = `${new Date(future.getTime() - 5 * 60 * 60 * 1000)
        .toISOString()
        .slice(0, -1)}-05:00`;
      const { caller, detail } = await createAcceptedQuote({
        validUntil: validUntilWithOffset,
      });

      await expect(caller.sales.create(saleInput(detail))).resolves.toMatchObject({
        id: expect.any(String),
      });
    });

    it('rolls back the sale and leaves the quotation accepted when checkout drifts', async () => {
      const db = getDatabase();
      const { caller, quote, detail } = await createAcceptedQuote();
      const before = await db.select({ id: sales.id }).from(sales).all();

      await expect(
        caller.sales.create({
          ...saleInput(detail),
          discountAmount: 1,
          amountReceived: detail.total - 1,
        })
      ).rejects.toMatchObject({ cause: { errorCode: 'QUOTATION_CONVERSION_MISMATCH' } });

      const after = await db.select({ id: sales.id }).from(sales).all();
      expect(after).toHaveLength(before.length);
      expect((await caller.quotations.getById({ id: quote.id })).status).toBe('accepted');
      expect(
        await db
          .select()
          .from(quotationSaleLinks)
          .where(eq(quotationSaleLinks.quotationId, quote.id))
      ).toHaveLength(0);
    });

    it('rolls back a late conversion-link failure and retries the same checkout exactly once', async () => {
      const db = getDatabase();
      const { product, quote, detail } = await createAcceptedQuote();
      const input = saleInput(detail);
      const commandEnvelope = {
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      };
      const fresh = makeFreshContextFactory({
        db,
        serverApp: server.app,
        tenantId,
        userId,
        email: 'admin@localhost',
        siteId: primarySiteId,
        deviceId: testDeviceId,
      });
      const checkout = () =>
        appRouter.createCaller(fresh({ envelope: commandEnvelope })).sales.create(input);
      const journal = () => ({
        key: db
          .select({ status: idempotencyKeys.status })
          .from(idempotencyKeys)
          .where(eq(idempotencyKeys.idempotencyKey, commandEnvelope.idempotencyKey))
          .get()?.status,
        event: db
          .select({ status: operationEvents.status })
          .from(operationEvents)
          .where(eq(operationEvents.operationId, commandEnvelope.operationId))
          .get()?.status,
      });
      const snapshot = () => ({
        sales: db.select().from(sales).all(),
        items: db.select().from(saleItems).all(),
        taxComponents: db.select().from(saleItemTaxComponents).all(),
        payments: db.select().from(salePayments).all(),
        cash: db.select().from(cashMovements).all(),
        cashSession: db
          .select()
          .from(cashSessions)
          .where(
            and(
              eq(cashSessions.tenantId, tenantId),
              eq(cashSessions.siteId, primarySiteId),
              eq(cashSessions.status, 'open')
            )
          )
          .get(),
        product: db.select().from(products).where(eq(products.id, product.id)).get(),
        stockTotal: getProductStockTotal(db, tenantId, product.id),
        stock: db
          .select()
          .from(inventoryBalances)
          .where(eq(inventoryBalances.productId, product.id))
          .all(),
        inventory: db
          .select()
          .from(inventoryMovements)
          .where(eq(inventoryMovements.productId, product.id))
          .all(),
        quotation: db.select().from(quotations).where(eq(quotations.id, quote.id)).get(),
        links: db
          .select()
          .from(quotationSaleLinks)
          .where(eq(quotationSaleLinks.quotationId, quote.id))
          .all(),
        sequential: db
          .select()
          .from(sequentials)
          .where(
            and(
              eq(sequentials.tenantId, tenantId),
              eq(sequentials.siteId, primarySiteId),
              eq(sequentials.documentType, 'sale')
            )
          )
          .get(),
        sync: db
          .select()
          .from(syncOutbox)
          .where(eq(syncOutbox.idempotencyKey, commandEnvelope.idempotencyKey))
          .all(),
        audit: db
          .select()
          .from(auditLogs)
          .where(and(eq(auditLogs.resourceId, quote.id), eq(auditLogs.action, 'quotation.convert')))
          .all(),
      });
      const before = snapshot();
      expect(before.quotation?.status).toBe('accepted');
      expect(before.cashSession).toBeDefined();
      expect(before.sequential).toBeDefined();
      // The link is written after the sale, stock, cash and quotation status,
      // so this exercises a storage failure after financial writes began.
      const sqlite = (db as unknown as { $client: { exec(sql: string): void } }).$client;
      sqlite.exec(`
        CREATE TEMP TRIGGER fail_quotation_conversion_link
        BEFORE INSERT ON quotation_sale_links
        WHEN NEW.quotation_id = '${quote.id}'
        BEGIN
          SELECT RAISE(ABORT, 'forced quotation conversion link failure');
        END;
      `);
      try {
        await expect(
          __withExpectedTestLogs(
            [
              { level: 'error', module: 'trpc-tracing', message: 'trpc procedure error' },
              { level: 'error', module: 'observability', message: 'captured exception' },
            ],
            checkout
          )
        ).rejects.toThrow(/forced quotation conversion link failure/);
      } finally {
        sqlite.exec('DROP TRIGGER fail_quotation_conversion_link');
      }
      expect(snapshot()).toEqual(before);
      expect(journal()).toEqual({ key: 'failed', event: 'failed' });

      const first = await checkout();
      const committed = snapshot();
      expect(first.total).toBe(detail.total);
      expect(committed.sales).toHaveLength(before.sales.length + 1);
      expect(committed.items).toHaveLength(before.items.length + 1);
      expect(committed.payments).toHaveLength(before.payments.length + 1);
      expect(committed.stockTotal).toBe(before.stockTotal - 1);
      expect(committed.inventory).toHaveLength(before.inventory.length + 1);
      expect(committed.cash).toHaveLength(before.cash.length + 1);
      expect(committed.cash.find(row => row.referenceId === first.id)).toMatchObject({
        type: 'sale',
        amount: detail.total,
      });
      expect(committed.cashSession?.expectedBalance).toBe(
        before.cashSession!.expectedBalance + detail.total
      );
      expect(committed.sequential?.currentValue).toBe(before.sequential!.currentValue + 1);
      expect(committed.quotation?.status).toBe('converted');
      expect(committed.links).toMatchObject([{ saleId: first.id }]);
      expect(committed.audit).toHaveLength(1);
      expect(committed.sync).toMatchObject([
        { entityType: 'sales', entityId: first.id, operation: 'create' },
      ]);
      expect(
        db
          .select({ status: idempotencyKeys.status, resultRef: idempotencyKeys.resultRef })
          .from(idempotencyKeys)
          .where(eq(idempotencyKeys.idempotencyKey, commandEnvelope.idempotencyKey))
          .get()
      ).toEqual({ status: 'succeeded', resultRef: first });

      expect(journal()).toEqual({ key: 'succeeded', event: 'succeeded' });

      expect(await checkout()).toEqual(first);
      expect(snapshot()).toEqual(committed);
      expect(journal()).toEqual({ key: 'succeeded', event: 'succeeded' });
    });

    it('fails closed for expired and historically ambiguous unit snapshots', async () => {
      const expired = await createAcceptedQuote({
        validUntil: new Date(Date.now() - 60_000).toISOString(),
      });
      await expect(expired.caller.sales.create(saleInput(expired.detail))).rejects.toMatchObject({
        cause: { errorCode: 'QUOTATION_EXPIRED' },
      });
      expect((await expired.caller.quotations.getById({ id: expired.quote.id })).status).toBe(
        'accepted'
      );

      const historical = await createAcceptedQuote();
      await getDatabase()
        .update(quotationItems)
        .set({ unitId: null, unitEquivalence: null })
        .where(eq(quotationItems.quotationId, historical.quote.id))
        .run();
      await expect(
        historical.caller.sales.create(saleInput(historical.detail))
      ).rejects.toMatchObject({ cause: { errorCode: 'QUOTATION_UNIT_SNAPSHOT_MISSING' } });
      expect((await historical.caller.quotations.getById({ id: historical.quote.id })).status).toBe(
        'accepted'
      );
    });
  });

  describe('delete', () => {
    it('deletes a draft quotation and its line items via cascade', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const db = getDatabase();
      const product = await createProduct({
        name: `Quote Delete ${nanoid(6)}`,
        sku: `Q-DEL-${nanoid(6)}`,
        barcode: `Q-DEL-${nanoid(6)}`,
      });
      const draft = await caller.quotations.create({
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      });

      await caller.quotations.delete({ id: draft.id });

      const remaining = await db.select().from(quotations).where(eq(quotations.id, draft.id)).all();
      expect(remaining).toHaveLength(0);

      const remainingItems = await db
        .select()
        .from(quotationItems)
        .where(eq(quotationItems.quotationId, draft.id))
        .all();
      expect(remainingItems).toHaveLength(0);
    });

    it('refuses to delete a non-draft quotation', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const product = await createProduct({
        name: `Quote Sealed ${nanoid(6)}`,
        sku: `Q-SEAL-${nanoid(6)}`,
        barcode: `Q-SEAL-${nanoid(6)}`,
      });
      const draft = await caller.quotations.create({
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      });
      await caller.quotations.updateStatus({ id: draft.id, status: 'sent' });

      try {
        await caller.quotations.delete({ id: draft.id });
        throw new Error('Expected delete to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_DELETE_NOT_DRAFT');
      }
    });

    it('isolates delete to the caller tenant (cross-tenant guard)', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const db = getDatabase();
      const product = await createProduct({
        name: `Quote XT Delete ${nanoid(6)}`,
        sku: `Q-XTDEL-${nanoid(6)}`,
        barcode: `Q-XTDEL-${nanoid(6)}`,
      });
      const draft = await caller.quotations.create({
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      });

      const foreignCtx: Context = {
        ...createTestContext(),
        tenantId: 'foreign-tenant',
        user: {
          id: userId,
          email: 'admin@localhost',
          role: 'admin',
          tenantId: 'foreign-tenant',
        },
      };
      const foreignCaller = appRouter.createCaller(foreignCtx);

      try {
        await foreignCaller.quotations.delete({ id: draft.id });
        throw new Error('Expected delete to fail');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_NOT_FOUND');
      }

      // The row must still be there after the foreign attempt.
      const remaining = await db
        .select({ id: quotations.id })
        .from(quotations)
        .where(eq(quotations.id, draft.id))
        .get();
      expect(remaining?.id).toBe(draft.id);
    });
  });

  describe('list', () => {
    it('returns recent quotations with item counts and customer names', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const product = await createProduct({
        name: `Quote List Probe ${nanoid(6)}`,
        sku: `Q-LIST-${nanoid(6)}`,
        barcode: `Q-LIST-${nanoid(6)}`,
      });
      const created = await caller.quotations.create({
        customerId: activeCustomerId,
        items: [
          { productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 },
          { productId: product.id, quantity: 2, unitPrice: 50, discount: 0, taxRate: 0 },
        ],
      });

      const list = await caller.quotations.list();
      const entry = list.items.find(item => item.id === created.id);
      expect(entry?.customerName).toBe('Active Quote Customer');
      expect(entry?.itemCount).toBe(2);
      expect(entry?.status).toBe('draft');
      expect(entry?.siteName).toBeTruthy();
    });

    it('filters by status when requested', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const product = await createProduct({
        name: `Quote Filter ${nanoid(6)}`,
        sku: `Q-FILT-${nanoid(6)}`,
        barcode: `Q-FILT-${nanoid(6)}`,
      });
      const created = await caller.quotations.create({
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      });
      await caller.quotations.updateStatus({ id: created.id, status: 'sent' });

      const sentList = await caller.quotations.list({ status: 'sent' });
      expect(sentList.items.every(item => item.status === 'sent')).toBe(true);
      expect(sentList.items.some(item => item.id === created.id)).toBe(true);

      const draftList = await caller.quotations.list({ status: 'draft' });
      expect(draftList.items.every(item => item.status === 'draft')).toBe(true);
      expect(draftList.items.some(item => item.id === created.id)).toBe(false);
    });
  });

  describe('getById', () => {
    it('rejects a quotation that does not belong to the tenant', async () => {
      const caller = appRouter.createCaller(createTestContext());
      try {
        await caller.quotations.getById({ id: 'does-not-exist' });
        throw new Error('Expected getById to throw');
      } catch (error) {
        expectErrorCode(error, 'QUOTATION_NOT_FOUND');
      }
    });

    it('devuelve los datos fiscales y de contacto de la empresa del tenant y los anula si la sede apunta a otro tenant', async () => {
      const db = getDatabase();
      const caller = appRouter.createCaller(createTestContext());
      const site = db.select().from(sites).where(eq(sites.id, primarySiteId)).get();
      if (!site) throw new Error('Expected primary site');

      const originalCompany = db
        .select()
        .from(companies)
        .where(and(eq(companies.id, site.companyId), eq(companies.tenantId, tenantId)))
        .get();
      if (!originalCompany) throw new Error('Expected tenant company');

      const product = await createProduct({
        name: `Quote Company ${nanoid(6)}`,
        sku: `Q-COMP-${nanoid(6)}`,
        barcode: `Q-COMP-${nanoid(6)}`,
      });
      const created = await caller.quotations.create({
        items: [{ productId: product.id, quantity: 1, unitPrice: 100, discount: 0, taxRate: 0 }],
      });

      const otherTenantId = nanoid();
      const otherCompanyId = nanoid();
      const now = new Date().toISOString();

      try {
        db.update(companies)
          .set({
            name: 'Ferretería Andina S.A.S.',
            taxId: '901.234.567-8',
            address: 'Cra 15 # 93-47',
            phone: '+57 601 555 0199',
            email: 'ventas@andina.co',
          })
          .where(and(eq(companies.id, site.companyId), eq(companies.tenantId, tenantId)))
          .run();

        const detail = await caller.quotations.getById({ id: created.id });
        expect(detail.companyName).toBe('Ferretería Andina S.A.S.');
        expect(detail.companyTaxId).toBe('901.234.567-8');
        expect(detail.companyAddress).toBe('Cra 15 # 93-47');
        expect(detail.companyPhone).toBe('+57 601 555 0199');
        expect(detail.companyEmail).toBe('ventas@andina.co');

        db.insert(tenants)
          .values({
            id: otherTenantId,
            name: 'Other Tenant',
            slug: `other-tenant-${nanoid(6)}`,
            createdAt: now,
            updatedAt: now,
          })
          .run();
        db.insert(companies)
          .values({
            id: otherCompanyId,
            tenantId: otherTenantId,
            name: 'Empresa Secreta Otro Tenant',
            taxId: '999.999.999-9',
            address: 'Calle Privada 1',
            phone: '+57 300 000 0000',
            email: 'privado@otro.co',
            createdAt: now,
            updatedAt: now,
          })
          .run();
        db.update(sites)
          .set({ companyId: otherCompanyId })
          .where(and(eq(sites.id, primarySiteId), eq(sites.tenantId, tenantId)))
          .run();

        const isolated = await caller.quotations.getById({ id: created.id });
        expect(isolated.id).toBe(created.id);
        expect(isolated.companyName).toBeNull();
        expect(isolated.companyTaxId).toBeNull();
        expect(isolated.companyAddress).toBeNull();
        expect(isolated.companyPhone).toBeNull();
        expect(isolated.companyEmail).toBeNull();
      } finally {
        db.update(sites)
          .set({ companyId: originalCompany.id })
          .where(and(eq(sites.id, primarySiteId), eq(sites.tenantId, tenantId)))
          .run();
        db.update(companies)
          .set({
            name: originalCompany.name,
            taxId: originalCompany.taxId,
            address: originalCompany.address,
            phone: originalCompany.phone,
            email: originalCompany.email,
          })
          .where(and(eq(companies.id, originalCompany.id), eq(companies.tenantId, tenantId)))
          .run();
        db.delete(companies).where(eq(companies.id, otherCompanyId)).run();
        db.delete(tenants).where(eq(tenants.id, otherTenantId)).run();
      }
    });
  });
});
