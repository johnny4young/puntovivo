/**
 * Collections tRPC Router Tests
 *
 * Tests categories, products, customers, sales, and inventory procedures
 * via appRouter.createCaller() for type-safe testing.
 *
 * @module __tests__/collections.test
 */

import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { makeEnvelopeHeadersProxy } from './utils/criticalCommandFixture.js';
import {
  auditLogs,
  categories,
  clientTypes,
  commercialActivities,
  companies,
  customerLedgerEntries,
  customers,
  deliveryOrders,
  identificationTypes,
  paymentOutbox,
  personTypes,
  products,
  promotions,
  quotationItems,
  quotationItemTaxComponents,
  quotations,
  regimeTypes,
  saleItems,
  saleItemPromotions,
  saleItemTaxComponents,
  saleExchanges,
  salePayments,
  saleReturnItems,
  saleReturnItemTaxComponents,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
  sequentials,
  sites,
  syncConflicts,
  syncOutbox,
  tenants,
  storeCreditAccounts,
  storeCreditMovements,
  users,
} from '../db/schema.js';
import { hash } from 'argon2';
import { nanoid } from 'nanoid';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';

let server: PuntovivoServer;
let testTenantId: string;
let adminUserId: string;
let cashierUserId: string;
let seededCategoryId: string;
let defaultSiteId: string;
let testDeviceId: string | null = null;
const testDbPath = ':memory:';
const CUSTOMER_CATALOG_SEED = {
  identificationTypes: [
    { code: 'CC', name: 'Cedula de Ciudadania' },
    { code: 'NIT', name: 'NIT' },
  ],
  personTypes: [{ code: 'natural', name: 'Natural Person' }],
  regimeTypes: [
    { code: 'simplified', name: 'Simplified Regime' },
    { code: 'common', name: 'Common Regime' },
  ],
  clientTypes: [
    { code: 'retail', name: 'Retail Customer' },
    { code: 'wholesale', name: 'Wholesale Customer' },
  ],
  commercialActivities: [{ code: '4711', name: 'Retail Trade in General Stores' }],
} as const;

/**
 * Build a tRPC context for use with createCaller.
 * For protected tenant procedures, pass user payload.
 */
function createTestContext(userPayload?: {
  id: string;
  email: string;
  role: string;
  tenantId: string;
}): Context {
  const db = getDatabase();

  const mockReq = {
    server: server.app,
    headers:
      userPayload && defaultSiteId
        ? makeEnvelopeHeadersProxy({
            getDeviceId: () => testDeviceId,
            getSiteId: () => defaultSiteId,
          })
        : {},
    user: userPayload
      ? {
          userId: userPayload.id,
          email: userPayload.email,
          role: userPayload.role,
          tenantId: userPayload.tenantId,
        }
      : null,
    jwtVerify: async () => {
      if (!userPayload) throw new Error('No token');
    },
  } as unknown as Context['req'];

  const mockRes = {} as unknown as Context['res'];

  return {
    req: mockReq,
    res: mockRes,
    db,
    user: userPayload
      ? {
          id: userPayload.id,
          email: userPayload.email,
          role: userPayload.role,
          tenantId: userPayload.tenantId,
        }
      : null,
    tenantId: userPayload?.tenantId ?? null,
    siteId: userPayload?.tenantId ? defaultSiteId : null,
  };
}

describe('Collections tRPC Routers', () => {
  beforeAll(async () => {
    server = await createServer({
      dbPath: testDbPath,
      verbose: false,
    });

    const db = getDatabase();

    // Create test tenant
    testTenantId = nanoid();
    await db.insert(tenants).values({
      id: testTenantId,
      name: 'Collections Test Tenant',
      slug: `collections-test-${nanoid(6)}`,
      settings: {},
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    const companyId = nanoid();
    defaultSiteId = nanoid();

    await db.insert(companies).values({
      id: companyId,
      tenantId: testTenantId,
      name: 'Collections Test Company',
      taxId: '900000001-0',
      address: 'Test address',
      phone: '1111111111',
      email: 'company@collections-test.com',
      logoUrl: null,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    await db.insert(sites).values({
      id: defaultSiteId,
      tenantId: testTenantId,
      companyId,
      name: 'Main Site',
      address: 'Main site address',
      phone: '1111111111',
      isActive: true,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    await db.insert(sequentials).values({
      id: nanoid(),
      tenantId: testTenantId,
      siteId: defaultSiteId,
      documentType: 'sale',
      prefix: 'VTA-',
      currentValue: 0,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    // Create admin user
    adminUserId = nanoid();
    const adminHash = await hash('AdminPass123!');
    await db.insert(users).values({
      id: adminUserId,
      tenantId: testTenantId,
      email: 'admin@collections-test.com',
      passwordHash: adminHash,
      name: 'Admin User',
      role: 'admin',
      isActive: true,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    // Create cashier user
    cashierUserId = nanoid();
    const cashierHash = await hash('CashierPass123!');
    await db.insert(users).values({
      id: cashierUserId,
      tenantId: testTenantId,
      email: 'cashier@collections-test.com',
      passwordHash: cashierHash,
      name: 'Cashier User',
      role: 'cashier',
      isActive: true,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    // register one device for the synthetic tenant; reused
    // by every critical procedure exercised in this suite (sales,
    // cash sessions, inventory adjustments).
    const registration = await registerDeviceService(db, {
      tenantId: testTenantId,
      userId: adminUserId,
      kind: 'web',
      name: 'collections.test',
    });
    testDeviceId = registration.deviceId;

    // Pre-seed one category for list/getById tests
    seededCategoryId = nanoid();
    await db.insert(categories).values({
      id: seededCategoryId,
      tenantId: testTenantId,
      name: 'Seeded Category',
      description: 'Pre-seeded for tests',
      parentId: null,
      createdAt: new Date().toISOString(),
      updatedAt: new Date().toISOString(),
    });

    for (const item of CUSTOMER_CATALOG_SEED.identificationTypes) {
      await db.insert(identificationTypes).values({
        id: nanoid(),
        tenantId: testTenantId,
        code: item.code,
        name: item.name,
        description: null,
        isActive: true,
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      });
    }

    for (const item of CUSTOMER_CATALOG_SEED.personTypes) {
      await db.insert(personTypes).values({
        id: nanoid(),
        tenantId: testTenantId,
        code: item.code,
        name: item.name,
        description: null,
        isActive: true,
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      });
    }

    for (const item of CUSTOMER_CATALOG_SEED.regimeTypes) {
      await db.insert(regimeTypes).values({
        id: nanoid(),
        tenantId: testTenantId,
        code: item.code,
        name: item.name,
        description: null,
        isActive: true,
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      });
    }

    for (const item of CUSTOMER_CATALOG_SEED.clientTypes) {
      await db.insert(clientTypes).values({
        id: nanoid(),
        tenantId: testTenantId,
        code: item.code,
        name: item.name,
        description: null,
        isActive: true,
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      });
    }

    for (const item of CUSTOMER_CATALOG_SEED.commercialActivities) {
      await db.insert(commercialActivities).values({
        id: nanoid(),
        tenantId: testTenantId,
        code: item.code,
        name: item.name,
        description: null,
        isActive: true,
        createdAt: new Date().toISOString(),
        updatedAt: new Date().toISOString(),
      });
    }

    await appRouter
      .createCaller(
        createTestContext({
          id: adminUserId,
          email: 'admin@collections-test.com',
          role: 'admin',
          tenantId: testTenantId,
        })
      )
      .cashSessions.open({
        registerName: 'Admin register',
        openingFloat: 100,
        denominations: [{ value: 50, count: 2 }],
      });

    await appRouter
      .createCaller(
        createTestContext({
          id: cashierUserId,
          email: 'cashier@collections-test.com',
          role: 'cashier',
          tenantId: testTenantId,
        })
      )
      .cashSessions.open({
        registerName: 'Cashier register',
        openingFloat: 50,
        denominations: [{ value: 50, count: 1 }],
      });
  });

  afterAll(async () => {
    if (server) {
      await server.close();
    }
  });

  // ============================================================================
  // CATEGORIES
  // ============================================================================

  describe('categories', () => {
    const adminCtx = () =>
      createTestContext({
        id: adminUserId,
        email: 'admin@collections-test.com',
        role: 'admin',
        tenantId: testTenantId,
      });
    const cashierCtx = () =>
      createTestContext({
        id: cashierUserId,
        email: 'cashier@collections-test.com',
        role: 'cashier',
        tenantId: testTenantId,
      });

    describe('categories.list', () => {
      it('returns a paginated list that includes the pre-seeded category', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.categories.list({ page: 1, perPage: 50 });

        expect(result.items).toBeDefined();
        expect(Array.isArray(result.items)).toBe(true);
        expect(result.page).toBe(1);
        expect(result.perPage).toBe(50);
        expect(result.totalItems).toBeGreaterThanOrEqual(1);

        const seeded = result.items.find(c => c.id === seededCategoryId);
        expect(seeded).toBeDefined();
        expect(seeded!.name).toBe('Seeded Category');
      });
    });

    describe('categories.getById', () => {
      it('returns the seeded category by ID', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.categories.getById({ id: seededCategoryId });

        expect(result.id).toBe(seededCategoryId);
        expect(result.name).toBe('Seeded Category');
        expect(result.tenantId).toBe(testTenantId);
      });

      it('throws NOT_FOUND for an unknown ID', async () => {
        const caller = appRouter.createCaller(adminCtx());

        try {
          await caller.categories.getById({ id: 'nonexistent-cat-id' });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('NOT_FOUND');
        }
      });
    });

    describe('categories.create', () => {
      it('creates a category and returns correct fields with tenantId', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.categories.create({
          name: 'Created Category',
          description: 'Created in test',
        });

        expect(result.id).toBeDefined();
        expect(result.name).toBe('Created Category');
        expect(result.description).toBe('Created in test');
        expect(result.tenantId).toBe(testTenantId);
        expect(result.parentId).toBeNull();
      });

      it('rejects unknown parent categories', async () => {
        const caller = appRouter.createCaller(adminCtx());

        await expect(
          caller.categories.create({
            name: 'Child',
            parentId: 'missing-parent-id',
          })
        ).rejects.toMatchObject({
          code: 'NOT_FOUND',
        });
      });
    });

    describe('categories.update', () => {
      it('updates the name of an existing category', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.categories.create({ name: 'Before Update' });
        const updated = await caller.categories.update({
          id: created.id,
          version: created.version,
          name: 'After Update',
        });

        expect(updated.id).toBe(created.id);
        expect(updated.name).toBe('After Update');
      });

      it('rejects self-referential category parents', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.categories.create({ name: 'Self Parent' });

        await expect(
          caller.categories.update({
            id: created.id,
            version: created.version,
            parentId: created.id,
          })
        ).rejects.toMatchObject({
          code: 'BAD_REQUEST',
        });
      });

      it('rejects cyclic hierarchies', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const root = await caller.categories.create({ name: 'Root Category' });
        const child = await caller.categories.create({
          name: 'Child Category',
          parentId: root.id,
        });

        await expect(
          caller.categories.update({
            id: root.id,
            version: root.version,
            parentId: child.id,
          })
        ).rejects.toMatchObject({
          code: 'BAD_REQUEST',
        });
      });

      it('throws NOT_FOUND when updating a missing category', async () => {
        const caller = appRouter.createCaller(adminCtx());

        try {
          await caller.categories.update({ id: 'nonexistent-id', version: 0, name: 'X' });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('NOT_FOUND');
        }
      });
    });

    describe('categories.delete', () => {
      it('admin can delete a category', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.categories.create({ name: 'To Delete' });
        const result = await caller.categories.delete({ id: created.id });

        expect(result.success).toBe(true);
        expect(result.id).toBe(created.id);
      });

      it('rejects deleting a category with child categories', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const parent = await caller.categories.create({ name: 'Parent Category' });
        await caller.categories.create({
          name: 'Nested Category',
          parentId: parent.id,
        });

        await expect(caller.categories.delete({ id: parent.id })).rejects.toMatchObject({
          code: 'BAD_REQUEST',
        });
      });

      it('cashier gets FORBIDDEN when attempting to delete', async () => {
        const adminCaller = appRouter.createCaller(adminCtx());
        const cashierCaller = appRouter.createCaller(cashierCtx());
        const created = await adminCaller.categories.create({ name: 'Cashier Cannot Delete' });

        try {
          await cashierCaller.categories.delete({ id: created.id });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('FORBIDDEN');
        }
      });
    });

    describe('categories.tree', () => {
      it('returns a flat list of all categories for the tenant', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.categories.tree();

        expect(result.items).toBeDefined();
        expect(Array.isArray(result.items)).toBe(true);
        expect(result.items.length).toBeGreaterThanOrEqual(1);

        const seeded = result.items.find(c => c.id === seededCategoryId);
        expect(seeded).toBeDefined();
      });
    });
  });

  // ============================================================================
  // PRODUCTS
  // ============================================================================

  describe('products', () => {
    const adminCtx = () =>
      createTestContext({
        id: adminUserId,
        email: 'admin@collections-test.com',
        role: 'admin',
        tenantId: testTenantId,
      });
    const cashierCtx = () =>
      createTestContext({
        id: cashierUserId,
        email: 'cashier@collections-test.com',
        role: 'cashier',
        tenantId: testTenantId,
      });

    describe('products.list', () => {
      it('returns a paginated list', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.products.list({ page: 1, perPage: 10 });

        expect(result.items).toBeDefined();
        expect(Array.isArray(result.items)).toBe(true);
        expect(result.page).toBe(1);
        expect(result.perPage).toBe(10);
        expect(result.totalItems).toBeGreaterThanOrEqual(0);
      });

      it('supports a search filter that narrows results', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const sku = `SEARCH-SKU-${nanoid(6)}`;
        await caller.products.create({
          name: 'Unique Searchable Widget',
          sku,
          price: 9.99,
          stock: 5,
        });

        const found = await caller.products.list({
          page: 1,
          perPage: 50,
          search: 'Unique Searchable Widget',
        });
        expect(found.items.length).toBeGreaterThanOrEqual(1);
        expect(found.items.some(p => p.sku === sku)).toBe(true);

        const notFound = await caller.products.list({
          page: 1,
          perPage: 50,
          search: 'zxqwerty999nosuchproduct',
        });
        expect(notFound.items).toHaveLength(0);
      });
    });

    describe('products.getById', () => {
      it('returns a product by ID', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.products.create({
          name: 'Fetchable Product',
          sku: `FETCH-${nanoid(6)}`,
          price: 19.99,
          stock: 10,
        });

        const result = await caller.products.getById({ id: created.id });
        expect(result.id).toBe(created.id);
        expect(result.name).toBe('Fetchable Product');
      });

      it('throws NOT_FOUND for a missing product', async () => {
        const caller = appRouter.createCaller(adminCtx());

        try {
          await caller.products.getById({ id: 'nonexistent-prod-id' });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('NOT_FOUND');
        }
      });
    });

    describe('products.create', () => {
      it('creates a product with SKU, price, stock, and correct tenantId', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const sku = `CREATE-SKU-${nanoid(6)}`;
        const result = await caller.products.create({
          name: 'Brand New Product',
          sku,
          price: 49.99,
          cost: 25.0,
          stock: 100,
          minStock: 10,
        });

        expect(result.id).toBeDefined();
        expect(result.name).toBe('Brand New Product');
        expect(result.sku).toBe(sku);
        expect(result.price).toBe(49.99);
        expect(result.stock).toBe(100);
        expect(result.tenantId).toBe(testTenantId);
      });
    });

    describe('products.update', () => {
      it('updates the price of an existing product', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.products.create({
          name: 'Price Update Product',
          sku: `PRICE-SKU-${nanoid(6)}`,
          price: 10.0,
          stock: 5,
        });

        const updated = await caller.products.update({
          id: created.id,
          version: created.version,
          price: 29.99,
        });
        expect(updated.id).toBe(created.id);
        expect(updated.price).toBe(29.99);
      });

      it('throws NOT_FOUND when updating a missing product', async () => {
        const caller = appRouter.createCaller(adminCtx());

        try {
          await caller.products.update({ id: 'nonexistent-id', version: 0, price: 1.0 });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('NOT_FOUND');
        }
      });
    });

    describe('products.delete', () => {
      it('admin can delete a product', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.products.create({
          name: 'Deletable Product',
          sku: `DEL-SKU-${nanoid(6)}`,
          price: 5.0,
          stock: 1,
        });

        const result = await caller.products.delete({ id: created.id });
        expect(result.success).toBe(true);
        expect(result.id).toBe(created.id);
      });

      it('cashier gets FORBIDDEN when attempting to delete', async () => {
        const adminCaller = appRouter.createCaller(adminCtx());
        const cashierCaller = appRouter.createCaller(cashierCtx());
        const created = await adminCaller.products.create({
          name: 'Cashier Cannot Delete Product',
          sku: `CASHIER-DEL-${nanoid(6)}`,
          price: 5.0,
          stock: 1,
        });

        try {
          await cashierCaller.products.delete({ id: created.id });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('FORBIDDEN');
        }
      });
    });

    describe('products.search', () => {
      it('finds a product by partial name', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const uniqueName = `Zephyr Widget ${nanoid(6)}`;
        const sku = `SRCH-${nanoid(6)}`;
        await caller.products.create({ name: uniqueName, sku, price: 1.0, stock: 1 });

        const result = await caller.products.search({ q: 'Zephyr Widget' });
        expect(result.items.length).toBeGreaterThanOrEqual(1);
        expect(result.items.some(p => p.sku === sku)).toBe(true);
      });
    });
  });

  // ============================================================================
  // CUSTOMERS
  // ============================================================================

  describe('customers', () => {
    const adminCtx = () =>
      createTestContext({
        id: adminUserId,
        email: 'admin@collections-test.com',
        role: 'admin',
        tenantId: testTenantId,
      });
    const cashierCtx = () =>
      createTestContext({
        id: cashierUserId,
        email: 'cashier@collections-test.com',
        role: 'cashier',
        tenantId: testTenantId,
      });
    const managerCtx = () =>
      createTestContext({
        id: cashierUserId,
        email: 'manager@collections-test.com',
        role: 'manager',
        tenantId: testTenantId,
      });

    describe('customers.list', () => {
      it('returns a paginated list', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.customers.list({ page: 1, perPage: 10 });

        expect(result.items).toBeDefined();
        expect(Array.isArray(result.items)).toBe(true);
        expect(result.page).toBe(1);
        expect(result.perPage).toBe(10);
        expect(result.totalItems).toBeGreaterThanOrEqual(0);
      });
    });

    describe('customers.getById', () => {
      it('returns a customer by ID', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.customers.create({ name: 'Fetchable Customer' });

        const result = await caller.customers.getById({ id: created.id });
        expect(result.id).toBe(created.id);
        expect(result.name).toBe('Fetchable Customer');
        expect(result.tenantId).toBe(testTenantId);
      });

      it('throws NOT_FOUND for a missing customer', async () => {
        const caller = appRouter.createCaller(adminCtx());

        try {
          await caller.customers.getById({ id: 'nonexistent-cust-id' });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('NOT_FOUND');
        }
      });
    });

    describe('customers.create', () => {
      it('creates a customer and returns correct fields', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.customers.create({
          name: 'Jane Smith',
          email: 'jane@example.com',
          phone: '555-0100',
          identificationTypeId: 'CC',
          personTypeId: 'natural',
          regimeTypeId: 'simplified',
          clientTypeId: 'retail',
        });

        expect(result.id).toBeDefined();
        expect(result.name).toBe('Jane Smith');
        expect(result.email).toBe('jane@example.com');
        expect(result.phone).toBe('555-0100');
        expect(result.identificationTypeId).toBe('CC');
        expect(result.personTypeId).toBe('natural');
        expect(result.regimeTypeId).toBe('simplified');
        expect(result.clientTypeId).toBe('retail');
        expect(result.tenantId).toBe(testTenantId);
      });
    });

    describe('customers.update', () => {
      it('updates the name and enhancement fields of an existing customer', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.customers.create({ name: 'Old Name' });
        const updated = await caller.customers.update({
          id: created.id,
          version: created.version,
          name: 'New Name',
          identificationTypeId: 'NIT',
          clientTypeId: 'wholesale',
        });

        expect(updated.id).toBe(created.id);
        expect(updated.name).toBe('New Name');
        expect(updated.identificationTypeId).toBe('NIT');
        expect(updated.clientTypeId).toBe('wholesale');
      });
    });

    describe('customers.delete', () => {
      it('admin can delete a customer', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const created = await caller.customers.create({ name: 'To Be Deleted Customer' });
        const result = await caller.customers.delete({ id: created.id });

        expect(result.success).toBe(true);
        expect(result.id).toBe(created.id);
      });

      it('cashier gets FORBIDDEN when attempting to delete', async () => {
        const adminCaller = appRouter.createCaller(adminCtx());
        const cashierCaller = appRouter.createCaller(cashierCtx());
        const created = await adminCaller.customers.create({
          name: 'Cashier Cannot Delete Customer',
        });

        try {
          await cashierCaller.customers.delete({ id: created.id });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('FORBIDDEN');
        }
      });
    });

    describe('customers.exportPersonalData', () => {
      it('exports an exact allowlist of linked records and audits the disclosure without PII', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const db = getDatabase();
        const suffix = nanoid(6);
        const created = await caller.customers.create({
          name: `Privacy Subject ${suffix}`,
          email: `privacy-${suffix}@example.com`,
          phone: '+57 300 555 0101',
          address: 'Calle 10 #20-30',
          taxId: `NIT-${suffix}`,
          notes: 'Prefers email receipts',
          creditLimit: 100,
        });
        const customer = await caller.customers.update({
          id: created.id,
          version: created.version,
          creditLimit: 150,
        });

        const productId = `privacy-product-${suffix}`;
        const saleId = `privacy-sale-${suffix}`;
        const paymentId = `privacy-payment-${suffix}`;
        const quotationId = `privacy-quotation-${suffix}`;
        await db.insert(products).values({
          id: productId,
          tenantId: testTenantId,
          name: 'Private purchase item',
          sku: `PRIV-${suffix}`,
        });
        await db.insert(sales).values({
          id: saleId,
          tenantId: testTenantId,
          saleNumber: `PRIV-SALE-${suffix}`,
          customerId: customer.id,
          customerNameSnapshot: customer.name,
          receiptIdentitySnapshotVersion: 1,
          customerTaxIdSnapshot: customer.taxId,
          status: 'draft',
          notes: 'Customer requested a gift receipt',
          createdBy: adminUserId,
        });
        await db.insert(saleItems).values({
          id: `privacy-item-${suffix}`,
          saleId,
          productId,
          quantity: 2,
          unitPrice: 20,
          total: 40,
          notes: 'Blue wrapping',
        });
        await db.insert(saleItemTaxComponents).values({
          id: `privacy-sale-tax-${suffix}`,
          tenantId: testTenantId,
          saleItemId: `privacy-item-${suffix}`,
          componentKey: 'legacy:iva:19.000000',
          taxKind: 'iva',
          taxRate: 19,
          taxableAmount: 33.61,
          taxAmount: 6.39,
          position: 0,
        });
        await db.insert(salePayments).values({
          id: paymentId,
          tenantId: testTenantId,
          saleId,
          method: 'card',
          amount: 40,
          reference: `AUTH-${suffix}`,
        });
        await db.insert(paymentOutbox).values({
          id: `privacy-provider-${suffix}`,
          tenantId: testTenantId,
          salePaymentId: paymentId,
          railId: 'wompi',
          kind: 'charge',
          status: 'approved',
          amount: 40,
          currencyCode: 'COP',
          reference: `AUTH-${suffix}`,
          providerTransactionId: `provider-tx-${suffix}`,
          payload: { secretProviderField: 'must-never-export' },
          lastError: { internalFailure: 'must-never-export' },
          claimToken: 'must-never-export',
        });
        await db.insert(saleReturns).values({
          id: `privacy-return-${suffix}`,
          tenantId: testTenantId,
          saleId,
          destination: 'store_credit',
          subtotal: 4.2,
          taxAmount: 0.8,
          refundAmount: 5,
          reason: 'Partial return',
          createdBy: adminUserId,
        });
        await db.insert(saleReturnItems).values({
          id: `privacy-return-item-${suffix}`,
          tenantId: testTenantId,
          saleReturnId: `privacy-return-${suffix}`,
          saleItemId: `privacy-item-${suffix}`,
          productId,
          productNameSnapshot: 'Private purchase item',
          productSkuSnapshot: `PRIVATE-${suffix}`,
          quantity: 0.25,
          baseQuantity: 0.25,
          unitPrice: 20,
          unitEquivalence: 1,
          taxKind: 'iva',
          taxRate: 19,
          subtotal: 4.2,
          taxAmount: 0.8,
          total: 5,
          costAmount: 0,
        });
        await db.insert(saleReturnItemTaxComponents).values({
          id: `privacy-return-tax-${suffix}`,
          tenantId: testTenantId,
          saleReturnItemId: `privacy-return-item-${suffix}`,
          componentKey: 'legacy:iva:19.000000',
          taxKind: 'iva',
          taxRate: 19,
          taxableAmount: 4.2,
          taxAmount: 0.8,
          position: 0,
        });
        await db.insert(saleReturnPaymentAllocations).values({
          id: `privacy-return-payment-${suffix}`,
          tenantId: testTenantId,
          saleReturnId: `privacy-return-${suffix}`,
          salePaymentId: paymentId,
          originalMethod: 'card',
          destination: 'store_credit',
          amount: 5,
          externalReference: 'STORE-CREDIT-ISSUE',
        });
        await db.insert(storeCreditAccounts).values({
          id: `privacy-store-account-${suffix}`,
          tenantId: testTenantId,
          customerId: customer.id,
          currencyCode: 'COP',
          balance: 5,
        });
        await db.insert(storeCreditMovements).values({
          id: `privacy-store-movement-${suffix}`,
          tenantId: testTenantId,
          accountId: `privacy-store-account-${suffix}`,
          customerId: customer.id,
          saleReturnId: `privacy-return-${suffix}`,
          kind: 'issue',
          amount: 5,
          balanceAfter: 5,
          currencyCode: 'COP',
          note: 'Customer elected store credit',
          createdBy: adminUserId,
        });
        await db.insert(sales).values({
          id: `privacy-replacement-${suffix}`,
          tenantId: testTenantId,
          saleNumber: `PRIV-EXCHANGE-${suffix}`,
          customerId: customer.id,
          status: 'draft',
          createdBy: adminUserId,
        });
        await db.insert(saleExchanges).values({
          id: `privacy-exchange-${suffix}`,
          tenantId: testTenantId,
          saleReturnId: `privacy-return-${suffix}`,
          replacementSaleId: `privacy-replacement-${suffix}`,
          createdBy: adminUserId,
        });
        await db.insert(quotations).values({
          id: quotationId,
          tenantId: testTenantId,
          siteId: defaultSiteId,
          quotationNumber: `PRIV-QUOTE-${suffix}`,
          customerId: customer.id,
          notes: 'Requested by phone',
          createdBy: adminUserId,
        });
        await db.insert(quotationItems).values({
          id: `privacy-quote-item-${suffix}`,
          quotationId,
          productId,
          quantity: 1,
          unitPrice: 20,
          total: 20,
        });
        await db.insert(quotationItemTaxComponents).values({
          id: `privacy-quote-tax-${suffix}`,
          tenantId: testTenantId,
          quotationItemId: `privacy-quote-item-${suffix}`,
          componentKey: 'legacy:iva:19.000000',
          taxKind: 'iva',
          taxRate: 19,
          taxableAmount: 16.81,
          taxAmount: 3.19,
          position: 0,
        });
        await db.insert(customerLedgerEntries).values({
          id: `privacy-ledger-${suffix}`,
          tenantId: testTenantId,
          customerId: customer.id,
          kind: 'sale',
          amount: 40,
          referenceSaleId: saleId,
          note: 'Credit purchase',
          createdBy: adminUserId,
        });
        await db.insert(deliveryOrders).values({
          id: `privacy-delivery-${suffix}`,
          tenantId: testTenantId,
          siteId: defaultSiteId,
          customerId: customer.id,
          customerName: customer.name,
          customerPhone: customer.phone,
          address: customer.address!,
          addressNotes: 'Ring apartment 2B',
          totalAmount: 40,
          itemsSnapshot: '[{"name":"Private purchase item","quantity":2}]',
          saleId,
        });

        const document = await caller.customers.exportPersonalData({ id: customer.id });

        expect(document.schema).toBe('puntovivo.customer-personal-data');
        expect(document.schemaVersion).toBe(5);
        expect(document.subject).toMatchObject({
          id: customer.id,
          name: customer.name,
          email: customer.email,
          creditLimit: 150,
        });
        expect(document.records.sales).toHaveLength(2);
        expect(document.records.sales.find(record => record.id === saleId)).toMatchObject({
          customerNameSnapshot: customer.name,
          customerTaxIdSnapshot: customer.taxId,
        });
        expect(document.records.saleItems[0]).toMatchObject({
          saleId,
          productName: 'Private purchase item',
          notes: 'Blue wrapping',
        });
        expect(document.records.saleItemPromotions).toEqual([]);
        expect(document.records.saleItemTaxComponents).toEqual([
          expect.objectContaining({
            saleItemId: `privacy-item-${suffix}`,
            taxKind: 'iva',
            taxAmount: 6.39,
          }),
        ]);
        expect(document.records.salePayments[0]).toMatchObject({
          id: paymentId,
          reference: `AUTH-${suffix}`,
        });
        expect(document.records.paymentProviderTransactions).toEqual([
          expect.objectContaining({
            salePaymentId: paymentId,
            railId: 'wompi',
            providerTransactionId: `provider-tx-${suffix}`,
          }),
        ]);
        expect(document.records.saleReturns).toEqual([
          expect.objectContaining({ destination: 'store_credit', refundAmount: 5 }),
        ]);
        expect(document.records.saleReturnItems).toEqual([
          expect.objectContaining({ quantity: 0.25, total: 5 }),
        ]);
        expect(document.records.saleReturnItemTaxComponents).toEqual([
          expect.objectContaining({ taxKind: 'iva', taxAmount: 0.8 }),
        ]);
        expect(document.records.saleReturnPaymentAllocations).toEqual([
          expect.objectContaining({ destination: 'store_credit', amount: 5 }),
        ]);
        expect(document.records.saleExchanges).toEqual([
          expect.objectContaining({ replacementSaleId: `privacy-replacement-${suffix}` }),
        ]);
        expect(document.records.storeCreditAccounts).toEqual([
          expect.objectContaining({ balance: 5, currencyCode: 'COP' }),
        ]);
        expect(document.records.storeCreditMovements).toEqual([
          expect.objectContaining({ kind: 'issue', amount: 5, balanceAfter: 5 }),
        ]);
        expect(document.records.loyaltyAccounts).toEqual([]);
        expect(document.records.loyaltyMovements).toEqual([]);
        expect(document.records.quotations).toHaveLength(1);
        expect(document.records.quotationItems).toHaveLength(1);
        expect(document.records.quotationItemTaxComponents).toEqual([
          expect.objectContaining({
            quotationItemId: `privacy-quote-item-${suffix}`,
            taxKind: 'iva',
            taxAmount: 3.19,
          }),
        ]);
        expect(document.records.ledgerEntries).toHaveLength(1);
        expect(document.records.deliveryOrders).toHaveLength(1);
        expect(document.records.fiscalDocuments).toEqual([]);
        expect(document.records.pharmacyPrescriptionEvidence).toEqual([]);
        expect(document.records.pharmacyDispensations).toEqual([]);
        expect(document.records.customerAuditEvents[0]).toMatchObject({
          action: 'customer.credit_limit.update',
          details: {
            creditLimitBefore: 100,
            creditLimitAfter: 150,
            customerNameAtEvent: customer.name,
            customerEmailAtEvent: customer.email,
          },
        });

        const serialized = JSON.stringify(document);
        expect(serialized).not.toContain('tenantId');
        expect(serialized).not.toContain('syncStatus');
        expect(serialized).not.toContain('providerResponse');
        expect(serialized).not.toContain('must-never-export');
        expect(serialized).not.toContain('claimToken');
        expect(serialized).not.toContain('lastError');
        expect(serialized).not.toContain('passwordHash');
        expect(serialized).not.toContain('admin@collections-test.com');

        const audit = await db
          .select()
          .from(auditLogs)
          .where(
            and(
              eq(auditLogs.tenantId, testTenantId),
              eq(auditLogs.action, 'customer.personal_data.export'),
              eq(auditLogs.resourceId, customer.id)
            )
          )
          .get();
        expect(audit?.actorId).toBe(adminUserId);
        expect(audit?.before).toBeNull();
        expect(audit?.after).toBeNull();
        expect(audit?.metadata).toMatchObject({ schemaVersion: 5 });
        expect(JSON.stringify(audit?.metadata)).not.toContain(customer.name);
        expect(JSON.stringify(audit?.metadata)).not.toContain(customer.email);
      });

      it('rejects managers and cashiers before any customer data is read', async () => {
        const adminCaller = appRouter.createCaller(adminCtx());
        const customer = await adminCaller.customers.create({ name: 'Admin-only export' });

        await expect(
          appRouter.createCaller(managerCtx()).customers.exportPersonalData({ id: customer.id })
        ).rejects.toMatchObject({ code: 'FORBIDDEN' });
        await expect(
          appRouter.createCaller(cashierCtx()).customers.exportPersonalData({ id: customer.id })
        ).rejects.toMatchObject({ code: 'FORBIDDEN' });
      });
    });

    describe('customers personal-data disposition', () => {
      it('hard-deletes an unlinked profile only after an exact, versioned confirmation', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const db = getDatabase();
        const customer = await caller.customers.create({
          name: `Unlinked Privacy ${nanoid(6)}`,
          email: `unlinked-${nanoid(6)}@example.com`,
        });

        const preview = await caller.customers.previewPersonalDataDisposition({ id: customer.id });
        expect(preview).toMatchObject({
          disposition: 'delete',
          totalLinkedRecords: 0,
          customer: { id: customer.id, version: customer.version },
        });

        await expect(
          caller.customers.disposePersonalData({
            id: customer.id,
            version: preview.customer.version,
            confirmation: 'wrong name',
          })
        ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
        expect(
          await db.select().from(customers).where(eq(customers.id, customer.id)).get()
        ).toBeTruthy();

        const transactionSpy = vi.spyOn(db, 'transaction');
        try {
          await expect(
            caller.customers.disposePersonalData({
              id: customer.id,
              version: preview.customer.version,
              confirmation: preview.customer.name,
            })
          ).resolves.toEqual({ success: true, id: customer.id, disposition: 'deleted' });
          expect(transactionSpy).toHaveBeenCalledWith(expect.any(Function), {
            behavior: 'immediate',
          });
        } finally {
          transactionSpy.mockRestore();
        }

        expect(
          await db.select().from(customers).where(eq(customers.id, customer.id)).get()
        ).toBeUndefined();
        const audit = await db
          .select()
          .from(auditLogs)
          .where(
            and(
              eq(auditLogs.tenantId, testTenantId),
              eq(auditLogs.resourceId, customer.id),
              eq(auditLogs.action, 'customer.personal_data.delete')
            )
          )
          .get();
        expect(audit?.metadata).toEqual({
          disposition: 'deleted',
          linkedRecordCounts: {
            sales: 0,
            quotations: 0,
            ledgerEntries: 0,
            deliveryOrders: 0,
            fiscalDocuments: 0,
            pharmacyPrescriptionEvidence: 0,
            pharmacyDispensations: 0,
          },
        });

        const syncRows = await db
          .select()
          .from(syncOutbox)
          .where(
            and(
              eq(syncOutbox.tenantId, testTenantId),
              eq(syncOutbox.entityType, 'customers'),
              eq(syncOutbox.entityId, customer.id)
            )
          )
          .all();
        expect(syncRows).toHaveLength(1);
        expect(syncRows[0]).toMatchObject({ operation: 'delete', payload: { id: customer.id } });
        expect(JSON.stringify(syncRows)).not.toContain(customer.email);
      });

      it('anonymizes a linked profile, preserves transaction evidence, and scrubs queued PII', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const db = getDatabase();
        const suffix = nanoid(6);
        const created = await caller.customers.create({
          name: `Linked Privacy ${suffix}`,
          email: `linked-${suffix}@example.com`,
          phone: '+57 300 555 0999',
          address: 'Calle privada 123',
          city: 'Bogotá privada',
          state: 'Cundinamarca privada',
          postalCode: '110111',
          country: 'Colombia privada',
          taxId: `PII-${suffix}`,
          identificationTypeId: 'CC',
          personTypeId: 'natural',
          regimeTypeId: 'simplified',
          clientTypeId: 'retail',
          commercialActivityId: '4711',
          notes: 'Sensitive customer note',
          creditLimit: 50,
        });
        const customer = await caller.customers.update({
          id: created.id,
          version: created.version,
          creditLimit: 75,
        });
        const saleId = `privacy-disposition-sale-${suffix}`;
        await db.insert(sales).values({
          id: saleId,
          tenantId: testTenantId,
          saleNumber: `PRIV-DISP-${suffix}`,
          customerId: customer.id,
          customerNameSnapshot: customer.name,
          receiptIdentitySnapshotVersion: 1,
          customerTaxIdSnapshot: customer.taxId,
          status: 'draft',
          createdBy: adminUserId,
        });

        const preview = await caller.customers.previewPersonalDataDisposition({ id: customer.id });
        expect(preview).toMatchObject({
          disposition: 'anonymize',
          totalLinkedRecords: 1,
          retentionReason: 'linked_records',
          linkedRecordCounts: { sales: 1 },
        });
        await expect(caller.customers.delete({ id: customer.id })).rejects.toMatchObject({
          code: 'CONFLICT',
        });

        await expect(
          caller.customers.disposePersonalData({
            id: customer.id,
            version: preview.customer.version,
            confirmation: preview.customer.name,
          })
        ).resolves.toEqual({ success: true, id: customer.id, disposition: 'anonymized' });

        const anonymized = await db
          .select()
          .from(customers)
          .where(and(eq(customers.tenantId, testTenantId), eq(customers.id, customer.id)))
          .get();
        expect(anonymized).toMatchObject({
          name: '—',
          email: null,
          phone: null,
          address: null,
          city: null,
          state: null,
          postalCode: null,
          country: null,
          taxId: null,
          identificationTypeId: null,
          personTypeId: null,
          regimeTypeId: null,
          clientTypeId: null,
          commercialActivityId: null,
          notes: null,
          creditLimit: 0,
          creditLimitCurrencyCode: null,
          isActive: false,
          privacyStatus: 'anonymized',
          version: customer.version + 1,
          syncStatus: 'pending',
        });
        expect(anonymized?.privacyDisposedAt).toEqual(expect.any(String));
        expect(await db.select().from(sales).where(eq(sales.id, saleId)).get()).toMatchObject({
          customerId: customer.id,
          customerNameSnapshot: customer.name,
          customerTaxIdSnapshot: customer.taxId,
        });

        const customerAudits = await db
          .select()
          .from(auditLogs)
          .where(
            and(
              eq(auditLogs.tenantId, testTenantId),
              eq(auditLogs.resourceType, 'customer'),
              eq(auditLogs.resourceId, customer.id)
            )
          )
          .all();
        const previousAudit = customerAudits.find(
          row => row.action === 'customer.credit_limit.update'
        );
        expect(previousAudit).toMatchObject({ before: null, after: null, metadata: null });
        const dispositionAudit = customerAudits.find(
          row => row.action === 'customer.personal_data.anonymize'
        );
        expect(dispositionAudit?.metadata).toMatchObject({
          disposition: 'anonymized',
          linkedRecordCounts: { sales: 1 },
        });
        expect(JSON.stringify(customerAudits)).not.toContain(customer.name);
        expect(JSON.stringify(customerAudits)).not.toContain(customer.email);

        const syncRows = await db
          .select()
          .from(syncOutbox)
          .where(
            and(
              eq(syncOutbox.tenantId, testTenantId),
              eq(syncOutbox.entityType, 'customers'),
              eq(syncOutbox.entityId, customer.id)
            )
          )
          .all();
        expect(syncRows).toHaveLength(1);
        expect(syncRows[0]).toMatchObject({
          operation: 'update',
          payload: { id: customer.id, name: '—', privacyStatus: 'anonymized' },
        });
        const serializedSync = JSON.stringify(syncRows);
        expect(serializedSync).not.toContain(customer.name);
        expect(serializedSync).not.toContain(customer.email);
        expect(serializedSync).not.toContain(customer.phone);
        expect(serializedSync).not.toContain(customer.address);
        expect(serializedSync).not.toContain(customer.city);
        expect(serializedSync).not.toContain(customer.state);
        expect(serializedSync).not.toContain(customer.postalCode);
        expect(serializedSync).not.toContain(customer.country);
        expect(serializedSync).not.toContain(customer.taxId);
        expect(serializedSync).not.toContain(customer.notes);

        await expect(
          caller.customers.exportPersonalData({ id: customer.id })
        ).rejects.toMatchObject({ code: 'NOT_FOUND' });
        expect(
          (await caller.customers.list({ page: 1, perPage: 100 })).items.some(
            row => row.id === customer.id
          )
        ).toBe(false);
        expect(
          (await caller.customers.search({ q: suffix })).items.some(row => row.id === customer.id)
        ).toBe(false);

        await expect(
          caller.customers.update({
            id: customer.id,
            version: anonymized!.version,
            name: 'Restored personal data',
            email: 'restored@example.com',
            isActive: true,
          })
        ).rejects.toMatchObject({ code: 'NOT_FOUND' });
        expect(
          await db
            .select()
            .from(customers)
            .where(and(eq(customers.tenantId, testTenantId), eq(customers.id, customer.id)))
            .get()
        ).toMatchObject({
          name: '—',
          email: null,
          isActive: false,
          privacyStatus: 'anonymized',
        });
      });

      it('scrubs the recipient copy kept in delivery orders and waits for open deliveries', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const db = getDatabase();
        const suffix = nanoid(6);
        const customer = await caller.customers.create({
          name: `Delivery Privacy ${suffix}`,
          phone: '+57 300 555 0246',
          address: `Carrera privada ${suffix}`,
        });
        const deliveredId = `privacy-delivered-${suffix}`;
        const openId = `privacy-open-${suffix}`;
        await db.insert(deliveryOrders).values([
          {
            id: deliveredId,
            tenantId: testTenantId,
            siteId: defaultSiteId,
            customerId: customer.id,
            customerName: customer.name,
            customerPhone: customer.phone,
            address: customer.address!,
            addressNotes: `Porteria ${suffix}`,
            status: 'delivered',
            totalAmount: 25,
            itemsSnapshot: '[{"name":"Delivered item","quantity":1}]',
          },
          {
            id: openId,
            tenantId: testTenantId,
            siteId: defaultSiteId,
            customerId: customer.id,
            customerName: customer.name,
            customerPhone: customer.phone,
            address: customer.address!,
            addressNotes: `Torre ${suffix}`,
            status: 'dispatched',
            courierName: 'Courier',
            totalAmount: 30,
          },
        ]);

        const preview = await caller.customers.previewPersonalDataDisposition({ id: customer.id });
        expect(preview).toMatchObject({
          disposition: 'anonymize',
          linkedRecordCounts: { deliveryOrders: 2 },
        });

        for (const status of ['accepted', 'preparing', 'dispatched'] as const) {
          await db.update(deliveryOrders).set({ status }).where(eq(deliveryOrders.id, openId));
          await expect(
            caller.customers.disposePersonalData({
              id: customer.id,
              version: preview.customer.version,
              confirmation: preview.customer.name,
            })
          ).rejects.toMatchObject({
            code: 'CONFLICT',
            cause: { errorCode: 'DELIVERY_ACTIVE_BLOCKS_PRIVACY_DISPOSAL' },
          });
        }
        const blockedCustomer = await db
          .select()
          .from(customers)
          .where(and(eq(customers.tenantId, testTenantId), eq(customers.id, customer.id)))
          .get();
        expect(blockedCustomer).toMatchObject({ name: customer.name, privacyStatus: 'active' });
        const blockedDelivery = await db
          .select()
          .from(deliveryOrders)
          .where(and(eq(deliveryOrders.tenantId, testTenantId), eq(deliveryOrders.id, openId)))
          .get();
        expect(blockedDelivery).toMatchObject({
          customerName: customer.name,
          address: customer.address,
        });

        await db
          .update(deliveryOrders)
          .set({ status: 'cancelled', cancellationReason: 'Customer unreachable' })
          .where(eq(deliveryOrders.id, openId));

        await expect(
          caller.customers.disposePersonalData({
            id: customer.id,
            version: preview.customer.version,
            confirmation: preview.customer.name,
          })
        ).resolves.toEqual({ success: true, id: customer.id, disposition: 'anonymized' });

        const deliveries = await db
          .select()
          .from(deliveryOrders)
          .where(
            and(
              eq(deliveryOrders.tenantId, testTenantId),
              eq(deliveryOrders.customerId, customer.id)
            )
          )
          .all();
        expect(deliveries).toHaveLength(2);
        for (const delivery of deliveries) {
          expect(delivery).toMatchObject({
            customerId: customer.id,
            customerName: '—',
            customerPhone: null,
            address: '—',
            addressNotes: null,
            version: 1,
          });
        }
        expect(deliveries.find(row => row.id === deliveredId)).toMatchObject({
          status: 'delivered',
          totalAmount: 25,
          itemsSnapshot: '[{"name":"Delivered item","quantity":1}]',
        });
        expect(deliveries.find(row => row.id === openId)).toMatchObject({
          status: 'cancelled',
          totalAmount: 30,
        });
        const serializedDeliveries = JSON.stringify(deliveries);
        expect(serializedDeliveries).not.toContain(customer.name);
        expect(serializedDeliveries).not.toContain(customer.phone);
        expect(serializedDeliveries).not.toContain(customer.address);
        expect(serializedDeliveries).not.toContain(`Porteria ${suffix}`);
        expect(serializedDeliveries).not.toContain(`Torre ${suffix}`);
      });

      it('rejects stale versions and non-admin roles before mutating privacy data', async () => {
        const adminCaller = appRouter.createCaller(adminCtx());
        const customer = await adminCaller.customers.create({
          name: `Protected Privacy ${nanoid(6)}`,
        });

        await expect(
          appRouter
            .createCaller(managerCtx())
            .customers.previewPersonalDataDisposition({ id: customer.id })
        ).rejects.toMatchObject({ code: 'FORBIDDEN' });
        await expect(
          appRouter.createCaller(cashierCtx()).customers.disposePersonalData({
            id: customer.id,
            version: customer.version,
            confirmation: customer.name,
          })
        ).rejects.toMatchObject({ code: 'FORBIDDEN' });
        await expect(
          adminCaller.customers.disposePersonalData({
            id: customer.id,
            version: customer.version + 1,
            confirmation: customer.name,
          })
        ).rejects.toMatchObject({ code: 'CONFLICT' });

        await expect(adminCaller.customers.getById({ id: customer.id })).resolves.toMatchObject({
          name: customer.name,
          privacyStatus: 'active',
        });
      });

      it('erases a customer from the history of a promotion given to someone else', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const db = getDatabase();
        const suffix = nanoid(6);
        const registered = await caller.customers.create({ name: `Álvaro ${suffix}` });
        const former = await caller.customers.update({
          id: registered.id,
          version: registered.version,
          name: `Former ${suffix}`,
          creditLimit: 100,
        });
        const next = await caller.customers.create({ name: `Next ${suffix}` });
        const rule = {
          ruleKind: 'percentage' as const,
          discountPct: 10,
          minQuantity: 1,
          priority: 0,
          combinable: false,
        };
        const created = await caller.promotions.create({
          ...rule,
          name: `VIP ${former.name}`,
          customerId: former.id,
        });
        await db.insert(syncConflicts).values({
          id: `reassigned-conflict-${suffix}`,
          tenantId: testTenantId,
          entityType: 'promotions',
          entityId: created.id,
          localData: { id: created.id, customerId: next.id, name: `VIP ${next.name}` },
          remoteData: { id: created.id, customerId: former.id, name: `VIP ${former.name}` },
          status: 'pending',
        });
        // The label keeps the former customer's name after the change of owner.
        await caller.promotions.update({
          ...rule,
          id: created.id,
          version: created.version,
          name: `VIP ${former.name}`,
          customerId: next.id,
        });

        await db.insert(products).values({
          id: `reassigned-product-${suffix}`,
          tenantId: testTenantId,
          name: 'Reassigned item',
          sku: `REASSIGNED-${suffix}`,
        });
        await db.insert(sales).values({
          id: `reassigned-sale-${suffix}`,
          tenantId: testTenantId,
          saleNumber: `REASSIGNED-${suffix}`,
          customerId: next.id,
          status: 'draft',
          createdBy: adminUserId,
        });
        await db.insert(saleItems).values({
          id: `reassigned-item-${suffix}`,
          saleId: `reassigned-sale-${suffix}`,
          productId: `reassigned-product-${suffix}`,
          quantity: 1,
          unitPrice: 20,
          total: 18,
        });
        // Synced rows are purged, so the former name is only left in the audit history.
        await db.delete(syncOutbox).where(eq(syncOutbox.entityId, former.id));
        // Sold under the name the customer had before, typed without its accent.
        await db.insert(saleItemPromotions).values({
          id: `reassigned-line-${suffix}`,
          tenantId: testTenantId,
          saleItemId: `reassigned-item-${suffix}`,
          promotionId: created.id,
          promotionVersion: created.version,
          nameSnapshot: `vip ALVARO  ${suffix}`,
          discountPct: 10,
          discountAmount: 2,
          priority: 0,
          combinable: false,
          position: 0,
          source: 'manual',
        });
        const soldLine = { id: `reassigned-line-${suffix}`, nameSnapshot: `vip ALVARO  ${suffix}` };
        await db.insert(syncOutbox).values({
          id: `reassigned-line-copy-${suffix}`,
          tenantId: testTenantId,
          entityType: 'sale_item_promotions',
          entityId: soldLine.id,
          operation: 'create',
          payload: soldLine,
          status: 'synced',
        });
        await db.insert(syncConflicts).values({
          id: `reassigned-line-conflict-${suffix}`,
          tenantId: testTenantId,
          entityType: 'sale_item_promotions',
          entityId: soldLine.id,
          localData: soldLine,
          remoteData: soldLine,
          status: 'pending',
        });

        await caller.customers.delete({ id: former.id });

        const lineCopies = db
          .select()
          .from(syncOutbox)
          .where(eq(syncOutbox.entityId, soldLine.id))
          .all();
        expect(lineCopies).toHaveLength(2);
        expect(lineCopies).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ operation: 'create', status: 'synced' }),
            expect.objectContaining({ operation: 'update', status: 'queued' }),
          ])
        );
        const lineConflict = db
          .select()
          .from(syncConflicts)
          .where(eq(syncConflicts.entityId, soldLine.id))
          .get();
        expect(JSON.stringify([lineCopies, lineConflict])).not.toContain('ALVARO');

        expect(
          db
            .select({ name: saleItemPromotions.nameSnapshot })
            .from(saleItemPromotions)
            .where(eq(saleItemPromotions.promotionId, created.id))
            .get()
        ).toEqual({ name: '—' });

        const promotion = db.select().from(promotions).where(eq(promotions.id, created.id)).get();
        expect(promotion).toMatchObject({ customerId: next.id, name: 'VIP —', status: 'draft' });
        const outbox = db
          .select()
          .from(syncOutbox)
          .where(eq(syncOutbox.entityId, created.id))
          .all();
        expect(outbox.map(row => row.operation)).toContain('create');
        const conflict = db
          .select()
          .from(syncConflicts)
          .where(eq(syncConflicts.entityId, created.id))
          .get();
        expect(conflict).toMatchObject({
          status: 'pending',
          localData: { customerId: next.id },
          remoteData: { customerId: null, name: '—', status: 'archived' },
        });
        const audits = db
          .select()
          .from(auditLogs)
          .where(eq(auditLogs.resourceId, created.id))
          .all();
        expect(audits.length).toBeGreaterThan(0);
        for (const copies of [outbox, conflict, audits]) {
          expect(JSON.stringify(copies)).not.toContain(former.id);
          expect(JSON.stringify(copies)).not.toContain(former.name);
        }
      });

      it.each(['delete', 'disposePersonalData'] as const)(
        'remembers every former name of a renamed customer until %s erases them',
        async disposal => {
          const caller = appRouter.createCaller(adminCtx());
          const db = getDatabase();
          const suffix = nanoid(6);
          const names = [`Beatriz ${suffix}`, `Carolina ${suffix}`, `Daniela ${suffix}`];
          const registered = await caller.customers.create({ name: names[0]! });
          const next = await caller.customers.create({ name: `Next ${suffix}` });
          const rule = {
            ruleKind: 'percentage' as const,
            discountPct: 10,
            minQuantity: 1,
            priority: 0,
            combinable: false,
          };
          const created = await caller.promotions.create({
            ...rule,
            name: `VIP ${names[0]}`,
            customerId: registered.id,
          });
          await caller.promotions.update({
            ...rule,
            id: created.id,
            version: created.version,
            name: `VIP ${names[0]} y ${names[1]}`,
            customerId: next.id,
          });
          const renamed = await caller.customers.update({
            id: registered.id,
            version: registered.version,
            name: names[1],
          });
          const current = await caller.customers.update({
            id: registered.id,
            version: renamed.version,
            name: names[2],
          });
          // Saving the same name again is not a rename.
          const saved = await caller.customers.update({
            id: registered.id,
            version: current.version,
            name: names[2],
            city: 'Cali',
          });

          const ofCustomer = and(
            eq(auditLogs.tenantId, testTenantId),
            eq(auditLogs.resourceType, 'customer'),
            eq(auditLogs.resourceId, registered.id)
          );
          const renames = db
            .select()
            .from(auditLogs)
            .where(and(ofCustomer, eq(auditLogs.action, 'customer.name.update')))
            .all();
          expect(renames).toHaveLength(2);
          expect(renames).toEqual(
            expect.arrayContaining(
              [
                [names[0], names[1]],
                [names[1], names[2]],
              ].map(([before, after]) =>
                expect.objectContaining({
                  before: { name: before },
                  after: { name: after },
                  metadata: { customerName: before },
                })
              )
            )
          );

          // Sent sync rows are purged, so only the audit trail remembers the former names.
          await db.delete(syncOutbox).where(eq(syncOutbox.entityId, registered.id));
          if (disposal === 'delete') {
            await caller.customers.delete({ id: registered.id });
          } else {
            await caller.customers.disposePersonalData({
              id: registered.id,
              version: saved.version,
              confirmation: saved.name,
            });
          }

          const promotion = db.select().from(promotions).where(eq(promotions.id, created.id)).get();
          expect(promotion).toMatchObject({ customerId: next.id, name: 'VIP — y —' });
          const survivors = [
            db.select().from(auditLogs).where(eq(auditLogs.tenantId, testTenantId)).all(),
            db.select().from(syncOutbox).where(eq(syncOutbox.tenantId, testTenantId)).all(),
            db.select().from(customers).where(eq(customers.tenantId, testTenantId)).all(),
            promotion,
          ];
          for (const name of names) {
            expect(JSON.stringify(survivors)).not.toContain(name);
          }
          // The rename stays on record, without the names.
          const redacted = db
            .select()
            .from(auditLogs)
            .where(and(ofCustomer, eq(auditLogs.action, 'customer.name.update')))
            .all();
          expect(redacted).toHaveLength(2);
        }
      );

      it.each(['outbox', 'conflict'] as const)(
        'finds a reassigned promotion when only its %s copy remembers the customer',
        async store => {
          const caller = appRouter.createCaller(adminCtx());
          const db = getDatabase();
          const suffix = nanoid(6);
          const former = await caller.customers.create({ name: `Former ${suffix}` });
          const next = await caller.customers.create({ name: `Next ${suffix}` });
          const created = await caller.promotions.create({
            ruleKind: 'percentage',
            discountPct: 10,
            minQuantity: 1,
            priority: 0,
            combinable: false,
            name: `VIP ${former.name}`,
            customerId: next.id,
          });
          const stale = { id: created.id, customerId: former.id, name: `VIP ${former.name}` };
          if (store === 'outbox') {
            await db
              .update(syncOutbox)
              .set({ payload: stale })
              .where(eq(syncOutbox.entityId, created.id));
          } else {
            await db.insert(syncConflicts).values({
              id: `remembered-conflict-${suffix}`,
              tenantId: testTenantId,
              entityType: 'promotions',
              entityId: created.id,
              localData: { ...stale, status: 'active' },
              remoteData: null,
              status: 'pending',
            });
          }

          await caller.customers.delete({ id: former.id });

          const promotion = db.select().from(promotions).where(eq(promotions.id, created.id)).get();
          expect(promotion).toMatchObject({ customerId: next.id, name: 'VIP —' });
          const conflict = db
            .select()
            .from(syncConflicts)
            .where(eq(syncConflicts.entityId, created.id))
            .get();
          // Keeping the local copy must not reopen the discount to every customer.
          if (store === 'conflict') {
            expect(conflict?.localData).toMatchObject({ customerId: next.id, status: 'draft' });
          }
          const outbox = db
            .select()
            .from(syncOutbox)
            .where(eq(syncOutbox.entityId, created.id))
            .all();
          expect(outbox.length).toBeGreaterThan(0);
          for (const copies of [outbox, conflict ?? null]) {
            expect(JSON.stringify(copies)).not.toContain(former.id);
            expect(JSON.stringify(copies)).not.toContain(former.name);
          }
        }
      );

      it('archives and unlinks exclusive promotions when deleting or anonymizing a customer', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const db = getDatabase();
        const suffix = nanoid(6);

        // Control promotion for another customer must remain untouched
        const otherCustomer = await caller.customers.create({
          name: `Other Promo Customer ${suffix}`,
        });
        const otherPromoId = `privacy-promo-other-${suffix}`;
        await db.insert(promotions).values({
          id: otherPromoId,
          tenantId: testTenantId,
          name: `Other VIP ${suffix}`,
          status: 'active',
          ruleKind: 'percentage',
          discountPct: 12,
          customerId: otherCustomer.id,
          createdBy: adminUserId,
          updatedBy: adminUserId,
        });

        // 1) Unlinked customer with an active exclusive promotion -> disposePersonalData deletes cleanly
        const promoCustomer = await caller.customers.create({
          name: `Promo Privacy ${suffix}`,
          email: `promo-${suffix}@example.com`,
        });
        const promoId = `privacy-promo-delete-${suffix}`;
        await db.insert(promotions).values({
          id: promoId,
          tenantId: testTenantId,
          name: `VIP ${promoCustomer.name} 10%`,
          status: 'active',
          ruleKind: 'percentage',
          discountPct: 10,
          customerId: promoCustomer.id,
          createdBy: adminUserId,
          updatedBy: adminUserId,
        });
        await db.insert(syncOutbox).values({
          id: `stale-promo-sync-${suffix}`,
          tenantId: testTenantId,
          entityType: 'promotions',
          entityId: promoId,
          operation: 'create',
          status: 'queued',
          payload: {
            id: promoId,
            name: `VIP ${promoCustomer.name} 10%`,
            customerId: promoCustomer.id,
            status: 'active',
          },
        });
        await db.insert(syncConflicts).values({
          id: `promo-conflict-${suffix}`,
          tenantId: testTenantId,
          entityType: 'promotions',
          entityId: promoId,
          localData: { id: promoId, customerId: promoCustomer.id, status: 'active' },
          remoteData: { id: promoId, status: 'paused' },
          status: 'pending',
        });

        const deletePreview = await caller.customers.previewPersonalDataDisposition({
          id: promoCustomer.id,
        });
        expect(deletePreview).toMatchObject({
          disposition: 'delete',
          totalLinkedRecords: 0,
          exclusivePromotionsCount: 1,
        });

        // Stale version rolls back transaction leaving exclusive promotion untouched
        await expect(
          caller.customers.disposePersonalData({
            id: promoCustomer.id,
            version: deletePreview.customer.version + 9,
            confirmation: deletePreview.customer.name,
          })
        ).rejects.toMatchObject({ code: 'CONFLICT' });
        expect(
          await db
            .select()
            .from(promotions)
            .where(and(eq(promotions.tenantId, testTenantId), eq(promotions.id, promoId)))
            .get()
        ).toMatchObject({ status: 'active', customerId: promoCustomer.id, version: 1 });

        await expect(
          caller.customers.disposePersonalData({
            id: promoCustomer.id,
            version: deletePreview.customer.version,
            confirmation: deletePreview.customer.name,
          })
        ).resolves.toEqual({ success: true, id: promoCustomer.id, disposition: 'deleted' });

        expect(
          await db.select().from(customers).where(eq(customers.id, promoCustomer.id)).get()
        ).toBeUndefined();

        const archivedPromo = await db
          .select()
          .from(promotions)
          .where(and(eq(promotions.tenantId, testTenantId), eq(promotions.id, promoId)))
          .get();
        expect(archivedPromo).toMatchObject({
          name: '—',
          status: 'archived',
          customerId: null,
          version: 2,
          updatedBy: adminUserId,
        });

        // Unsynced 'create' without prior 'synced' row stays a 'create' with scrubbed payload
        const promoSyncRows = await db
          .select()
          .from(syncOutbox)
          .where(
            and(
              eq(syncOutbox.tenantId, testTenantId),
              eq(syncOutbox.entityType, 'promotions'),
              eq(syncOutbox.entityId, promoId)
            )
          )
          .all();
        expect(promoSyncRows).toHaveLength(1);
        expect(promoSyncRows[0]).toMatchObject({
          operation: 'create',
          payload: expect.objectContaining({
            id: promoId,
            name: '—',
            status: 'archived',
            customerId: null,
            version: 2,
          }),
        });
        expect(JSON.stringify(promoSyncRows)).not.toContain(promoCustomer.name);

        // Pending manual sync conflict was resolved so push is not blocked
        const resolvedConflict = await db
          .select()
          .from(syncConflicts)
          .where(eq(syncConflicts.id, `promo-conflict-${suffix}`))
          .get();
        expect(resolvedConflict).toMatchObject({
          status: 'resolved',
          resolution: 'local_wins',
          remoteData: null,
        });
        expect(resolvedConflict?.localData).toMatchObject({
          id: promoId,
          name: '—',
          status: 'archived',
          customerId: null,
        });

        // Promotion audit log emitted
        const promoAudit = await db
          .select()
          .from(auditLogs)
          .where(
            and(
              eq(auditLogs.tenantId, testTenantId),
              eq(auditLogs.resourceType, 'promotion'),
              eq(auditLogs.resourceId, promoId)
            )
          )
          .get();
        expect(promoAudit).toMatchObject({
          action: 'promotion.status_changed',
          before: { status: 'active', version: 1 },
          after: { status: 'archived', version: 2 },
          metadata: { reason: 'customer_privacy_disposition', customerUnlinked: true },
        });

        const deleteAudit = await db
          .select()
          .from(auditLogs)
          .where(
            and(
              eq(auditLogs.tenantId, testTenantId),
              eq(auditLogs.resourceId, promoCustomer.id),
              eq(auditLogs.action, 'customer.personal_data.delete')
            )
          )
          .get();
        expect(deleteAudit?.metadata).toMatchObject({
          disposition: 'deleted',
          releasedExclusivePromotionIds: [promoId],
        });

        // 2) customers.delete also unlinks and archives exclusive promotions and scrubs their history
        const legacyDeleteCustomer = await caller.customers.create({
          name: `Legacy Delete Promo ${suffix}`,
        });
        const legacyPromo = await caller.promotions.create({
          name: `VIP ${legacyDeleteCustomer.name} 15%`,
          ruleKind: 'percentage',
          discountPct: 15,
          customerId: legacyDeleteCustomer.id,
          minQuantity: 1,
          priority: 0,
          combinable: false,
        });
        const legacyPromoId = legacyPromo.id;
        await db
          .update(syncOutbox)
          .set({ status: 'synced' })
          .where(
            and(
              eq(syncOutbox.tenantId, testTenantId),
              eq(syncOutbox.entityType, 'promotions'),
              eq(syncOutbox.entityId, legacyPromoId)
            )
          )
          .run();

        await expect(caller.customers.delete({ id: legacyDeleteCustomer.id })).resolves.toEqual({
          success: true,
          id: legacyDeleteCustomer.id,
        });
        expect(
          await db.select().from(customers).where(eq(customers.id, legacyDeleteCustomer.id)).get()
        ).toBeUndefined();
        expect(
          await db
            .select()
            .from(promotions)
            .where(and(eq(promotions.tenantId, testTenantId), eq(promotions.id, legacyPromoId)))
            .get()
        ).toMatchObject({
          name: '—',
          status: 'archived',
          customerId: null,
          version: 2,
        });
        const legacySyncRows = await db
          .select()
          .from(syncOutbox)
          .where(
            and(
              eq(syncOutbox.tenantId, testTenantId),
              eq(syncOutbox.entityType, 'promotions'),
              eq(syncOutbox.entityId, legacyPromoId)
            )
          )
          .all();
        // Synced rows held the customer's name and id, so none survive; the scrubbed update replaces them.
        expect(legacySyncRows).toHaveLength(1);
        expect(legacySyncRows[0]).toMatchObject({ status: 'queued', operation: 'update' });
        expect(JSON.stringify(legacySyncRows)).not.toContain(legacyDeleteCustomer.name);
        expect(JSON.stringify(legacySyncRows)).not.toContain(legacyDeleteCustomer.id);
        const legacyPromoAudits = await db
          .select()
          .from(auditLogs)
          .where(
            and(
              eq(auditLogs.tenantId, testTenantId),
              eq(auditLogs.resourceType, 'promotion'),
              eq(auditLogs.resourceId, legacyPromoId)
            )
          )
          .all();
        expect(legacyPromoAudits.find(row => row.action === 'promotion.create')).toMatchObject({
          before: null,
          after: null,
          metadata: null,
        });
        expect(JSON.stringify(legacyPromoAudits)).not.toContain(legacyDeleteCustomer.name);
        expect(JSON.stringify(legacyPromoAudits)).not.toContain(legacyDeleteCustomer.id);

        // 3) Linked customer with sale + exclusive promotion -> anonymizes AND archives/unlinks promotion
        const linkedPromoCustomer = await caller.customers.create({
          name: `Linked Promo ${suffix}`,
        });
        await db.insert(sales).values({
          id: `privacy-promo-sale-${suffix}`,
          tenantId: testTenantId,
          saleNumber: `PROMO-PRIV-${suffix}`,
          customerId: linkedPromoCustomer.id,
          customerNameSnapshot: linkedPromoCustomer.name,
          receiptIdentitySnapshotVersion: 1,
          status: 'draft',
          createdBy: adminUserId,
        });
        const linkedPromoId = `privacy-promo-anonymize-${suffix}`;
        await db.insert(promotions).values({
          id: linkedPromoId,
          tenantId: testTenantId,
          name: `Linked VIP ${suffix}`,
          status: 'active',
          ruleKind: 'percentage',
          discountPct: 5,
          customerId: linkedPromoCustomer.id,
          createdBy: adminUserId,
          updatedBy: adminUserId,
        });

        const anonymizePreview = await caller.customers.previewPersonalDataDisposition({
          id: linkedPromoCustomer.id,
        });
        expect(anonymizePreview).toMatchObject({
          disposition: 'anonymize',
          totalLinkedRecords: 1,
          exclusivePromotionsCount: 1,
        });

        await expect(
          caller.customers.disposePersonalData({
            id: linkedPromoCustomer.id,
            version: anonymizePreview.customer.version,
            confirmation: anonymizePreview.customer.name,
          })
        ).resolves.toEqual({
          success: true,
          id: linkedPromoCustomer.id,
          disposition: 'anonymized',
        });
        expect(
          await db
            .select()
            .from(promotions)
            .where(and(eq(promotions.tenantId, testTenantId), eq(promotions.id, linkedPromoId)))
            .get()
        ).toMatchObject({
          name: '—',
          status: 'archived',
          customerId: null,
          version: 2,
        });

        // Anonymized customer cannot be targeted by new promotions
        await expect(
          caller.promotions.create({
            name: `Rejected Anon Promo ${suffix}`,
            ruleKind: 'percentage',
            discountPct: 10,
            customerId: linkedPromoCustomer.id,
            minQuantity: 1,
            priority: 0,
            combinable: false,
          })
        ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

        // Control promotion for another customer stayed untouched
        expect(
          await db
            .select()
            .from(promotions)
            .where(and(eq(promotions.tenantId, testTenantId), eq(promotions.id, otherPromoId)))
            .get()
        ).toMatchObject({
          name: `Other VIP ${suffix}`,
          status: 'active',
          customerId: otherCustomer.id,
          version: 1,
        });
      });
    });

    describe('customers.search', () => {
      it('finds a customer by partial name', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const uniqueName = `Quincy Larson ${nanoid(6)}`;
        await caller.customers.create({ name: uniqueName });

        const result = await caller.customers.search({ q: 'Quincy Larson' });
        expect(result.items.length).toBeGreaterThanOrEqual(1);
        expect(result.items.some(c => c.name === uniqueName)).toBe(true);
      });
    });
  });

  // ============================================================================
  // SALES
  // ============================================================================

  describe('sales', () => {
    const adminCtx = () =>
      createTestContext({
        id: adminUserId,
        email: 'admin@collections-test.com',
        role: 'admin',
        tenantId: testTenantId,
      });
    const cashierCtx = () =>
      createTestContext({
        id: cashierUserId,
        email: 'cashier@collections-test.com',
        role: 'cashier',
        tenantId: testTenantId,
      });

    let saleProductId: string;
    let saleUnitId: string;
    let createdSaleId: string;

    beforeAll(async () => {
      // Create a product to use in sale tests
      const caller = appRouter.createCaller(adminCtx());
      const product = await caller.products.create({
        name: 'Sale Test Product',
        sku: `SALE-PROD-${nanoid(6)}`,
        price: 100.0,
        cost: 50.0,
        taxRate: 10,
        stock: 50,
        minStock: 5,
      });
      saleProductId = product.id;
      saleUnitId =
        product.unitAssignments?.find(assignment => assignment.isBase)?.unitId ??
        product.unitAssignments?.[0]?.unitId ??
        '';
      if (!saleUnitId) {
        throw new Error('Expected sale product to have a base unit assignment');
      }
    });

    describe('sales.create', () => {
      it('creates a sale with 1 item, verifies total calculation and stock decrement', async () => {
        const caller = appRouter.createCaller(adminCtx());

        // Capture stock before sale
        const stockBefore = await caller.inventory.productStock({ productId: saleProductId });

        const result = await caller.sales.create({
          items: [
            {
              productId: saleProductId,
              unitId: saleUnitId,
              quantity: 2,
              unitPrice: 100.0,
              discount: 0,
              taxRate: 10,
            },
          ],
          paymentMethod: 'cash',
          paymentStatus: 'paid',
          status: 'completed',
        });

        createdSaleId = result.id;

        // Prices are VAT-inclusive, so subtotal is the extracted base value.
        expect(result.subtotal).toBeCloseTo(181.8181818181818);
        expect(result.taxAmount).toBeCloseTo(18.181818181818187);
        expect(result.total).toBe(200);
        expect(result.items).toHaveLength(1);
        expect(result.items[0].productId).toBe(saleProductId);
        expect(result.items[0].quantity).toBe(2);
        expect(result.tenantId).toBe(testTenantId);

        // Verify stock was decremented
        const stockAfter = await caller.inventory.productStock({ productId: saleProductId });
        expect(stockAfter.stock).toBe(stockBefore.stock - 2);
      });
    });

    describe('sales.list', () => {
      it('returns a paginated list that includes the created sale', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.sales.list({ page: 1, perPage: 50 });

        expect(Array.isArray(result.items)).toBe(true);
        expect(result.totalItems).toBeGreaterThanOrEqual(1);

        const found = result.items.find(s => s.id === createdSaleId);
        expect(found).toBeDefined();
      });
    });

    describe('sales.getById', () => {
      it('returns the sale with items array', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.sales.getById({ id: createdSaleId });

        expect(result.id).toBe(createdSaleId);
        expect(Array.isArray(result.items)).toBe(true);
        expect(result.items.length).toBeGreaterThanOrEqual(1);
      });
    });

    describe('sales.void', () => {
      it('admin can void a sale', async () => {
        const caller = appRouter.createCaller(adminCtx());

        // Create a fresh sale to void
        const product = await caller.products.create({
          name: `Void Test Product ${nanoid(4)}`,
          sku: `VOID-PROD-${nanoid(6)}`,
          price: 10.0,
          stock: 10,
        });
        const unitId =
          product.unitAssignments?.find(assignment => assignment.isBase)?.unitId ??
          product.unitAssignments?.[0]?.unitId ??
          '';
        if (!unitId) {
          throw new Error('Expected void test product to have a base unit assignment');
        }
        const sale = await caller.sales.create({
          items: [
            {
              productId: product.id,
              unitId,
              quantity: 1,
              unitPrice: 10.0,
              discount: 0,
              taxRate: 0,
            },
          ],
          paymentMethod: 'cash',
          paymentStatus: 'paid',
          status: 'completed',
        });

        const voided = await caller.sales.void({ id: sale.id, reason: 'Test void' });
        expect(voided.status).toBe('voided');
        expect(voided.id).toBe(sale.id);
      });

      it('cashier gets FORBIDDEN when attempting to void a sale', async () => {
        const adminCaller = appRouter.createCaller(adminCtx());
        const cashierCaller = appRouter.createCaller(cashierCtx());

        const product = await adminCaller.products.create({
          name: `Cashier Void Test ${nanoid(4)}`,
          sku: `CASHIER-VOID-${nanoid(6)}`,
          price: 10.0,
          stock: 10,
        });
        const unitId =
          product.unitAssignments?.find(assignment => assignment.isBase)?.unitId ??
          product.unitAssignments?.[0]?.unitId ??
          '';
        if (!unitId) {
          throw new Error('Expected cashier void product to have a base unit assignment');
        }
        const sale = await adminCaller.sales.create({
          items: [
            {
              productId: product.id,
              unitId,
              quantity: 1,
              unitPrice: 10.0,
              discount: 0,
              taxRate: 0,
            },
          ],
          paymentMethod: 'cash',
          paymentStatus: 'pending',
          status: 'completed',
        });

        try {
          await cashierCaller.sales.void({ id: sale.id });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('FORBIDDEN');
        }
      });

      it('throws BAD_REQUEST when voiding an already-voided sale', async () => {
        const caller = appRouter.createCaller(adminCtx());

        const product = await caller.products.create({
          name: `Double Void Product ${nanoid(4)}`,
          sku: `DVOID-${nanoid(6)}`,
          price: 10.0,
          stock: 10,
        });
        const unitId =
          product.unitAssignments?.find(assignment => assignment.isBase)?.unitId ??
          product.unitAssignments?.[0]?.unitId ??
          '';
        if (!unitId) {
          throw new Error('Expected double void product to have a base unit assignment');
        }
        const sale = await caller.sales.create({
          items: [
            {
              productId: product.id,
              unitId,
              quantity: 1,
              unitPrice: 10.0,
              discount: 0,
              taxRate: 0,
            },
          ],
          paymentMethod: 'cash',
          paymentStatus: 'paid',
          status: 'completed',
        });

        // First void succeeds
        await caller.sales.void({ id: sale.id });

        // Second void should fail
        try {
          await caller.sales.void({ id: sale.id });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('BAD_REQUEST');
        }
      });
    });
  });

  // ============================================================================
  // INVENTORY
  // ============================================================================

  describe('inventory', () => {
    const adminCtx = () =>
      createTestContext({
        id: adminUserId,
        email: 'admin@collections-test.com',
        role: 'admin',
        tenantId: testTenantId,
      });
    const cashierCtx = () =>
      createTestContext({
        id: cashierUserId,
        email: 'cashier@collections-test.com',
        role: 'cashier',
        tenantId: testTenantId,
      });

    let invProductId: string;
    let movementId: string;

    beforeAll(async () => {
      const caller = appRouter.createCaller(adminCtx());
      const product = await caller.products.create({
        name: `Inventory Test Product ${nanoid(4)}`,
        sku: `INV-PROD-${nanoid(6)}`,
        price: 20.0,
        stock: 0,
        minStock: 5,
      });
      invProductId = product.id;
    });

    describe('inventory.createMovement', () => {
      it('manual adjustment increases product stock', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const stockBefore = await caller.inventory.productStock({ productId: invProductId });

        const movement = await caller.inventory.createMovement({
          productId: invProductId,
          type: 'adjustment',
          quantity: 30,
          notes: 'Manual stock receipt correction',
        });

        movementId = movement.id;

        expect(movement.id).toBeDefined();
        expect(movement.type).toBe('adjustment');
        expect(movement.quantity).toBe(30);
        expect(movement.newStock).toBe(stockBefore.stock + 30);
        expect(movement.tenantId).toBe(testTenantId);

        const stockAfter = await caller.inventory.productStock({ productId: invProductId });
        expect(stockAfter.stock).toBe(stockBefore.stock + 30);
      });
    });

    describe('inventory.listMovements', () => {
      it('returns movements including the one just created', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.inventory.listMovements({
          page: 1,
          perPage: 50,
          productId: invProductId,
        });

        expect(Array.isArray(result.items)).toBe(true);
        expect(result.totalItems).toBeGreaterThanOrEqual(1);

        const found = result.items.find(m => m.id === movementId);
        expect(found).toBeDefined();
        expect(found!.type).toBe('adjustment');
      });
    });

    describe('inventory.adjustStock', () => {
      it('admin sets absolute stock level', async () => {
        const caller = appRouter.createCaller(adminCtx());
        const result = await caller.inventory.adjustStock({
          productId: invProductId,
          newStock: 42,
          notes: 'Manual count correction',
        });

        expect(result.product.stock).toBe(42);
        expect(result.movementId).toBeDefined();
      });

      it('cashier gets FORBIDDEN when attempting to adjust stock', async () => {
        const cashierCaller = appRouter.createCaller(cashierCtx());

        try {
          await cashierCaller.inventory.adjustStock({
            notes: 'Counted on the shelf',
            productId: invProductId,
            newStock: 100,
          });
          expect.unreachable('Should have thrown');
        } catch (err) {
          expect(err).toBeInstanceOf(TRPCError);
          expect((err as TRPCError).code).toBe('FORBIDDEN');
        }
      });
    });

    describe('inventory.productStock', () => {
      it('returns current stock and isLowStock flag', async () => {
        const caller = appRouter.createCaller(adminCtx());
        // Stock was set to 42, minStock is 5, so isLowStock should be false
        const result = await caller.inventory.productStock({ productId: invProductId });

        expect(result.productId).toBe(invProductId);
        expect(result.stock).toBe(42);
        expect(result.minStock).toBe(5);
        expect(result.isLowStock).toBe(false);

        // Adjust to below minStock and verify isLowStock becomes true
        await caller.inventory.adjustStock({
          notes: 'Counted on the shelf',
          productId: invProductId,
          newStock: 3,
        });
        const lowResult = await caller.inventory.productStock({ productId: invProductId });
        expect(lowResult.isLowStock).toBe(true);
      });
    });
  });
});
