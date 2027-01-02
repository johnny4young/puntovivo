import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, asc, eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { auditLogs, productTaxComponents, products, syncOutbox, users } from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { nanoid } from 'nanoid';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;

function createTestContext(role: 'admin' | 'manager' = 'admin'): Context {
  const db = getDatabase();
  const mockReq = {
    server: server.app,
    headers: {},
    user: {
      userId,
      email: 'admin@localhost',
      role,
      tenantId,
    },
    jwtVerify: async () => {},
  } as unknown as Context['req'];

  const mockRes = {} as unknown as Context['res'];

  return {
    req: mockReq,
    res: mockRes,
    db,
    user: {
      id: userId,
      email: 'admin@localhost',
      role,
      tenantId,
    },
    tenantId,
    siteId: null,
  };
}

describe('VAT Rates tRPC Router', () => {
  beforeAll(async () => {
    server = await createServer({
      dbPath: ':memory:',
      verbose: false,
    });

    const db = getDatabase();
    const seededUser = await db
      .select()
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!seededUser) {
      throw new Error('Expected seeded admin user');
    }

    tenantId = seededUser.tenantId;
    userId = seededUser.id;
  });

  afterAll(async () => {
    await server.close();
  });

  it('creates, lists, updates, searches, and deletes vat rates', async () => {
    const caller = appRouter.createCaller(createTestContext());

    const created = await caller.vatRates.create({
      name: 'IVA 12%',
      rate: 12,
      isActive: true,
    });

    expect(created.name).toBe('IVA 12%');
    expect(created.rate).toBe(12);

    const listed = await caller.vatRates.list({ page: 1, perPage: 50 });
    expect(listed.items.some(vatRate => vatRate.id === created.id)).toBe(true);

    const updated = await caller.vatRates.update({
      id: created.id,
      name: 'IVA 12 Updated',
      rate: 12.5,
    });
    expect(updated.name).toBe('IVA 12 Updated');
    expect(updated.rate).toBe(12.5);

    const searched = await caller.vatRates.search({ q: 'Updated', limit: 10 });
    expect(searched.items.map(vatRate => vatRate.id)).toContain(created.id);

    const removed = await caller.vatRates.delete({ id: created.id });
    expect(removed.success).toBe(true);

    const afterDelete = await caller.vatRates.list({ page: 1, perPage: 50 });
    expect(afterDelete.items.some(vatRate => vatRate.id === created.id)).toBe(false);
  });

  it('restamps normalized product definitions when a catalog rate kind changes', async () => {
    const caller = appRouter.createCaller(createTestContext());
    const db = getDatabase();
    const rate = await caller.vatRates.create({
      name: 'Kind correction probe',
      rate: 8,
      kind: 'iva',
      isActive: true,
    });
    const productId = nanoid();
    const now = new Date().toISOString();
    await db.insert(products).values({
      id: productId,
      tenantId,
      name: 'Tax kind correction product',
      sku: `TAX-KIND-${productId}`,
      vatRateId: rate.id,
      taxRate: 8,
      taxKind: 'iva',
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(productTaxComponents).values({
      id: nanoid(),
      tenantId,
      productId,
      componentKey: `vat:${rate.id}`,
      vatRateId: rate.id,
      taxKind: 'iva',
      taxRate: 8,
      position: 0,
      createdAt: now,
      updatedAt: now,
    });

    await caller.vatRates.update({ id: rate.id, kind: 'inc' });

    expect(await db.select().from(products).where(eq(products.id, productId)).get()).toMatchObject({
      taxKind: 'inc',
    });
    expect(
      await db
        .select()
        .from(productTaxComponents)
        .where(eq(productTaxComponents.productId, productId))
        .get()
    ).toMatchObject({ taxKind: 'inc', taxRate: 8 });
  });

  describe('products that carry a rate', () => {
    async function createRate(name: string, rate: number, kind: 'iva' | 'inc' = 'iva') {
      return appRouter.createCaller(createTestContext()).vatRates.create({ name, rate, kind });
    }

    async function createProductOn(
      name: string,
      rates: ReadonlyArray<{ id: string; rate: number; kind: 'iva' | 'inc' }>
    ) {
      const db = getDatabase();
      const id = nanoid();
      await db.insert(products).values({
        id,
        tenantId,
        name,
        sku: `RETAX-${id}`,
        price: 1_190_000,
        vatRateId: rates[0]!.id,
        taxRate: rates.reduce((sum, rate) => sum + rate.rate, 0),
        taxKind: rates[0]!.kind,
      });
      for (const [position, rate] of rates.entries()) {
        await db.insert(productTaxComponents).values({
          id: nanoid(),
          tenantId,
          productId: id,
          componentKey: `vat:${rate.id}`,
          vatRateId: rate.id,
          taxKind: rate.kind,
          taxRate: rate.rate,
          position,
        });
      }
      return id;
    }

    const readProduct = (id: string) =>
      getDatabase().select().from(products).where(eq(products.id, id)).get()!;
    const readComponents = (id: string) =>
      getDatabase()
        .select({
          vatRateId: productTaxComponents.vatRateId,
          taxKind: productTaxComponents.taxKind,
          taxRate: productTaxComponents.taxRate,
        })
        .from(productTaxComponents)
        .where(eq(productTaxComponents.productId, id))
        .orderBy(asc(productTaxComponents.position))
        .all();

    it('keeps the products as they are unless the administrator asks to change them', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const rate = await createRate('Retax opt-in', 5);
      const productId = await createProductOn('Opt-in product', [rate]);

      const kept = await caller.vatRates.update({ id: rate.id, rate: 19 });
      expect(kept.productsUpdated).toBe(0);
      expect(readProduct(productId).taxRate).toBe(5);

      // The product still charges 5 %, and the usage report says so.
      expect(await caller.vatRates.productUsage({ id: rate.id })).toMatchObject({
        total: 1,
        outdated: 1,
        items: [{ id: productId, taxRate: 5, componentRate: 5, price: 1_190_000 }],
      });

      const applied = await caller.vatRates.update({ id: rate.id, applyToProducts: true });
      expect(applied.productsUpdated).toBe(1);
      expect(readProduct(productId)).toMatchObject({ taxRate: 19, price: 1_190_000, version: 1 });
      expect(readComponents(productId)).toEqual([
        { vatRateId: rate.id, taxKind: 'iva', taxRate: 19 },
      ]);
      expect((await caller.vatRates.productUsage({ id: rate.id })).outdated).toBe(0);

      const again = await caller.vatRates.update({ id: rate.id, applyToProducts: true });
      expect(again.productsUpdated).toBe(0);
    });

    it('moves only the selected products, with their audit and sync entries', async () => {
      const db = getDatabase();
      const caller = appRouter.createCaller(createTestContext());
      const exempt = await createRate('Retax exempt', 0);
      const general = await createRate('Retax general', 19);
      const phone = await createProductOn('Celular de prueba', [exempt]);
      const rice = await createProductOn('Arroz de prueba', [exempt]);
      const other = await createProductOn('Ajeno a la tarifa', [general]);

      const found = await caller.vatRates.productUsage({ id: exempt.id, search: 'celular' });
      expect(found).toMatchObject({ total: 2, matching: 1, items: [{ id: phone }] });

      // A product that is not on the source rate is left alone.
      const moved = await caller.vatRates.moveProducts({
        fromVatRateId: exempt.id,
        toVatRateId: general.id,
        productIds: [phone, other],
      });
      expect(moved.productsUpdated).toBe(1);
      expect(readProduct(phone)).toMatchObject({
        vatRateId: general.id,
        taxRate: 19,
        price: 1_190_000,
      });
      expect(readComponents(phone)).toEqual([
        { vatRateId: general.id, taxKind: 'iva', taxRate: 19 },
      ]);
      expect(readProduct(rice)).toMatchObject({ vatRateId: exempt.id, taxRate: 0, version: 0 });
      expect(readProduct(other).version).toBe(0);

      const audit = db
        .select()
        .from(auditLogs)
        .where(and(eq(auditLogs.action, 'product.update'), eq(auditLogs.resourceId, phone)))
        .all();
      expect(audit).toHaveLength(1);
      expect(audit[0]!.after).toMatchObject({ taxRate: 19, vatRateId: general.id });
      const synced = db
        .select()
        .from(syncOutbox)
        .where(and(eq(syncOutbox.entityType, 'products'), eq(syncOutbox.entityId, phone)))
        .all();
      expect(synced).toHaveLength(1);
    });

    it('replaces only the matching component of a product with several taxes', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const exempt = await createRate('Retax multi exempt', 0);
      const consumption = await createRate('Retax multi INC', 8, 'inc');
      const general = await createRate('Retax multi general', 19);
      const productId = await createProductOn('Varios impuestos', [consumption, exempt]);

      expect(await caller.vatRates.productUsage({ id: exempt.id })).toMatchObject({
        total: 1,
        items: [{ taxRate: 8, componentRate: 0 }],
      });
      await caller.vatRates.moveProducts({
        fromVatRateId: exempt.id,
        toVatRateId: general.id,
        productIds: [productId],
      });

      expect(readProduct(productId)).toMatchObject({
        vatRateId: consumption.id,
        taxKind: 'inc',
        taxRate: 27,
      });
      expect(readComponents(productId)).toEqual([
        { vatRateId: consumption.id, taxKind: 'inc', taxRate: 8 },
        { vatRateId: general.id, taxKind: 'iva', taxRate: 19 },
      ]);
    });

    it('rejects an inactive target and users who are not administrators', async () => {
      const caller = appRouter.createCaller(createTestContext());
      const exempt = await createRate('Retax guard exempt', 0);
      const inactive = await caller.vatRates.create({
        name: 'Retax guard inactive',
        rate: 19,
        isActive: false,
      });
      const productId = await createProductOn('Protegido', [exempt]);
      const move = { fromVatRateId: exempt.id, productIds: [productId] };

      await expect(
        caller.vatRates.moveProducts({ ...move, toVatRateId: inactive.id })
      ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
      await expect(
        appRouter
          .createCaller(createTestContext('manager'))
          .vatRates.moveProducts({ ...move, toVatRateId: exempt.id })
      ).rejects.toMatchObject({ code: 'FORBIDDEN' });
      expect(readProduct(productId)).toMatchObject({ vatRateId: exempt.id, taxRate: 0 });
    });
  });
});
