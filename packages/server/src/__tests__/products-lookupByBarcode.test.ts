/**
 * `products.lookupByBarcode` router tests.
 *
 * Covers exact-match resolution, GS1 prefix-2x weight/price decoding,
 * cross-tenant isolation, and the strict/permissive parse policies.
 *
 * The procedure is `tenantProcedure` (any tenant-authenticated user
 * can scan; cross-tenant isolation is the security gate). Cashiers
 * and viewers both succeed; the procedure rejects scans that
 * resolve to a different tenant's products by returning `null`.
 */

import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  products,
  sitePeripherals,
  sites,
  tenants,
  unitXProduct,
  units,
  users,
  vatRates,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteId: string;
let companyId: string;
let baseUnitId: string;
let kilogramUnitId: string;
let gramUnitId: string;
let metreUnitId: string;
let vatRateId: string;
const createdProductIds = new Set<string>();
const createdSiteIds = new Set<string>();
const now = () => new Date().toISOString();

// EAN-13 with verified checksum, treated as plain barcode (no GS1).
const EAN13_PLAIN = '9788471800213';
// GS1 prefix-2x weight-embedded: 2 0 12345 01234 9 — sku 12345, 1.234 kg.
const GS1_WEIGHT = '2012345012349';
// GS1 prefix-2x price-embedded:  2 1 12345 00199 9 — sku 12345, $1.99.
const GS1_PRICE = '2112345001999';

function makeContext(
  role: 'admin' | 'cashier' | 'viewer',
  activeSiteId: string | null = siteId
): Context {
  const db = getDatabase();
  return {
    req: {
      server: server.app,
      headers: {},
      user: { userId, email: 'admin@localhost', role, tenantId },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: { id: userId, email: 'admin@localhost', role, tenantId },
    tenantId,
    siteId: activeSiteId,
  };
}

async function insertProduct(opts: {
  tenantId: string;
  barcode: string | null;
  name: string;
  isActive?: boolean;
  sellByFraction?: boolean;
  fractionStep?: number | null;
  fractionMinimum?: number | null;
}) {
  const db = getDatabase();
  const id = nanoid();
  await db.insert(products).values({
    id,
    tenantId: opts.tenantId,
    name: opts.name,
    sku: `SKU-${id.slice(0, 6)}`,
    description: null,
    categoryId: null,
    providerId: null,
    vatRateId,
    locationId: null,
    initialCost: 100,
    cost: 100,
    price: 200,
    price2: 220,
    price3: 240,
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate: 0,
    stock: 50,
    minStock: 0,
    sellByFraction: opts.sellByFraction ?? false,
    fractionStep: opts.fractionStep ?? null,
    fractionMinimum: opts.fractionMinimum ?? null,
    isActive: opts.isActive ?? true,
    barcode: opts.barcode,
    imageUrl: null,
    embedding: null,
    embeddingModel: null,
    embeddingTextHash: null,
    embeddingUpdatedAt: null,
    createdAt: now(),
    updatedAt: now(),
  });
  createdProductIds.add(id);
  return id;
}

async function assignBaseUnit(productId: string, unitId: string, price = 200) {
  await getDatabase().insert(unitXProduct).values({
    id: nanoid(),
    productId,
    unitId,
    equivalence: 1,
    price,
    isBase: true,
    barcode: null,
    createdAt: now(),
    updatedAt: now(),
  });
}

/** A mass assignment that is NOT the product's base, with an equivalence. */
async function assignNonBaseUnit(
  productId: string,
  unitId: string,
  equivalence: number,
  price = 200
) {
  await getDatabase().insert(unitXProduct).values({
    id: nanoid(),
    productId,
    unitId,
    equivalence,
    price,
    isBase: false,
    barcode: null,
    createdAt: now(),
    updatedAt: now(),
  });
}

describe('products.lookupByBarcode', () => {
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
    const seededSite = await db.select().from(sites).where(eq(sites.tenantId, tenantId)).get();
    if (!seededSite) throw new Error('Expected seeded site');
    siteId = seededSite.id;
    companyId = seededSite.companyId;
    const seededVatRate = await db
      .select()
      .from(vatRates)
      .where(eq(vatRates.tenantId, tenantId))
      .get();
    if (!seededVatRate) throw new Error('Expected seeded VAT rate');
    vatRateId = seededVatRate.id;
    const seededUnits = await db.select().from(units).where(eq(units.tenantId, tenantId)).all();
    const baseUnit = seededUnits.find(u => u.abbreviation === 'UND');
    const kilogramUnit = seededUnits.find(u => u.abbreviation === 'KG');
    const gramUnit = seededUnits.find(u => u.abbreviation === 'GR');
    const metreUnit = seededUnits.find(u => u.abbreviation === 'MT');
    if (!baseUnit) throw new Error('Expected seeded base unit');
    if (!kilogramUnit) throw new Error('Expected seeded kilogram unit');
    if (!gramUnit) throw new Error('Expected seeded gram unit');
    if (!metreUnit) throw new Error('Expected seeded metre unit');
    baseUnitId = baseUnit.id;
    kilogramUnitId = kilogramUnit.id;
    gramUnitId = gramUnit.id;
    metreUnitId = metreUnit.id;
  });

  afterAll(async () => {
    await server.close();
  });

  afterEach(async () => {
    const db = getDatabase();
    await db.delete(sitePeripherals).where(eq(sitePeripherals.tenantId, tenantId));
    for (const productId of createdProductIds) {
      await db.delete(unitXProduct).where(eq(unitXProduct.productId, productId));
      await db.delete(products).where(eq(products.id, productId));
    }
    for (const createdSiteId of createdSiteIds) {
      await db.delete(sites).where(eq(sites.id, createdSiteId));
    }
    createdProductIds.clear();
    createdSiteIds.clear();
  });

  it('returns the product with parsed.kind=ean13 on an exact match', async () => {
    await insertProduct({ tenantId, barcode: EAN13_PLAIN, name: 'EAN13 product' });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: EAN13_PLAIN });
    expect(result).not.toBeNull();
    expect(result!.product.barcode).toBe(EAN13_PLAIN);
    expect(result!.parsed.kind).toBe('ean13');
    expect(result!.suggestedQuantity).toBeNull();
    expect(result!.suggestedPrice).toBeNull();
  });

  it('returns null when no product carries the scanned barcode', async () => {
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: '0000000000000' });
    expect(result).toBeNull();
  });

  it('returns suggestedQuantity from a GS1 weight-embedded label and looks up by SKU prefix', async () => {
    // Product registered with barcode = 5-digit SKU prefix '12345'.
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Weighted produce',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignBaseUnit(productId, kilogramUnitId);
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: GS1_WEIGHT });
    expect(result).not.toBeNull();
    expect(result!.parsed.kind).toBe('gs1-weight');
    expect(result!.product.barcode).toBe('12345');
    expect(result!.suggestedQuantity).toBe(1.234);
    expect(result!.suggestedPrice).toBeNull();
  });

  it('does not decode site-owned GS1 semantics when the request has no active site', async () => {
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Site-scoped weighted produce',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignBaseUnit(productId, kilogramUnitId);

    const result = await appRouter
      .createCaller(makeContext('cashier', null))
      .products.lookupByBarcode({ barcode: GS1_WEIGHT });

    expect(result).toBeNull();
  });

  it('returns suggestedPrice from a GS1 price-embedded label and looks up by SKU prefix', async () => {
    await insertProduct({ tenantId, barcode: '12345', name: 'Bulk priced item' });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: GS1_PRICE });
    expect(result).not.toBeNull();
    expect(result!.parsed.kind).toBe('gs1-price');
    expect(result!.suggestedPrice).toBe(1.99);
    expect(result!.suggestedQuantity).toBeNull();
  });

  it('uses the active site scanner map without leaking semantics across sites', async () => {
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Custom weighted item',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignBaseUnit(productId, kilogramUnitId);
    const secondarySiteId = nanoid();
    createdSiteIds.add(secondarySiteId);
    await getDatabase()
      .insert(sites)
      .values({
        id: secondarySiteId,
        tenantId,
        companyId,
        name: `Secondary scale ${secondarySiteId.slice(0, 5)}`,
        isActive: true,
        createdAt: now(),
        updatedAt: now(),
      });
    await appRouter.createCaller(makeContext('admin')).peripherals.register({
      siteId,
      kind: 'scanner',
      driver: 'wedge',
      config: { gs1Prefixes: { weight: ['21'], price: ['20'] } },
    });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: GS1_PRICE });
    const secondaryLookup = appRouter
      .createCaller(makeContext('cashier', secondarySiteId))
      .products.lookupByBarcode({ barcode: GS1_PRICE });

    expect(result).not.toBeNull();
    expect(result!.parsed.kind).toBe('gs1-weight');
    expect(result!.suggestedQuantity).toBe(0.199);
    expect(result!.suggestedPrice).toBeNull();
    await expect(secondaryLookup).rejects.toMatchObject({
      cause: expect.objectContaining({
        errorCode: 'GS1_PRICE_FRACTIONAL_PRODUCT_UNSUPPORTED',
      }),
    });
  });

  it('rejects a scale weight that violates the product fraction policy before cart entry', async () => {
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Whole packaged cut',
    });
    await assignBaseUnit(productId, kilogramUnitId);

    await expect(
      appRouter
        .createCaller(makeContext('cashier'))
        .products.lookupByBarcode({ barcode: GS1_WEIGHT })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'SALE_QUANTITY_NOT_WHOLE' }),
    });
  });

  it('converts the scale kilograms into the configured mass base unit', async () => {
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Weighted grams',
      sellByFraction: true,
      fractionStep: 1,
      fractionMinimum: 1,
    });
    await assignBaseUnit(productId, gramUnitId);

    const result = await appRouter
      .createCaller(makeContext('cashier'))
      .products.lookupByBarcode({ barcode: GS1_WEIGHT });

    expect(result).not.toBeNull();
    expect(result!.parsed.weightKg).toBe(1.234);
    expect(result!.suggestedQuantity).toBe(1234);
  });

  it('fails closed when a weight label resolves to a non-mass base unit', async () => {
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Cable by metre',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignBaseUnit(productId, metreUnitId);

    await expect(
      appRouter
        .createCaller(makeContext('cashier'))
        .products.lookupByBarcode({ barcode: GS1_WEIGHT })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'GS1_WEIGHT_UNIT_UNSUPPORTED' }),
    });
  });

  it('fails closed when the mass base unit has been deactivated', async () => {
    // The assignment loader did not expose units.isActive, so this scan
    // succeeded and produced a weighted cart line that resolveSaleItems then
    // refused at checkout with SALE_UNIT_INVALID. The cashier only found out
    // at payment, holding a line they could not sell.
    const db = getDatabase();
    const retiredKilogramId = nanoid();
    await db.insert(units).values({
      id: retiredKilogramId,
      tenantId,
      name: 'Retired kilogram',
      abbreviation: 'kg-old',
      dimension: 'mass',
      referenceFactor: 1000,
      isActive: true,
      createdAt: now(),
      updatedAt: now(),
    });
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Meat on a retired unit',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignBaseUnit(productId, retiredKilogramId);

    // While the unit is live the scan is legitimate.
    await expect(
      appRouter
        .createCaller(makeContext('cashier'))
        .products.lookupByBarcode({ barcode: GS1_WEIGHT })
    ).resolves.toBeDefined();

    await db
      .update(units)
      .set({ isActive: false })
      .where(and(eq(units.id, retiredKilogramId), eq(units.tenantId, tenantId)))
      .run();

    await expect(
      appRouter
        .createCaller(makeContext('cashier'))
        .products.lookupByBarcode({ barcode: GS1_WEIGHT })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'GS1_WEIGHT_UNIT_UNSUPPORTED' }),
    });
  });

  it('fails closed when a weight label resolves without an explicit base unit', async () => {
    await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Legacy unclassified weight',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });

    await expect(
      appRouter
        .createCaller(makeContext('cashier'))
        .products.lookupByBarcode({ barcode: GS1_WEIGHT })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'GS1_WEIGHT_UNIT_UNSUPPORTED' }),
    });
  });

  it('fails closed when the only mass assignment is not the base unit', async () => {
    // The guard used to fall back to unitAssignments[0], so a legacy product
    // whose sole assignment is a NON-base mass unit slipped through. The
    // suggested quantity would then be expressed in that unit while checkout
    // applied its equivalence again — a 10x KG assignment decrements ten
    // times the weight actually sold.
    const productId = await insertProduct({
      tenantId,
      barcode: '12345',
      name: 'Legacy non-base mass',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignNonBaseUnit(productId, kilogramUnitId, 10);

    await expect(
      appRouter
        .createCaller(makeContext('cashier'))
        .products.lookupByBarcode({ barcode: GS1_WEIGHT })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'GS1_WEIGHT_UNIT_UNSUPPORTED' }),
    });
  });

  it('does not interpret a packaging barcode as a variable-measure product code', async () => {
    const productId = await insertProduct({
      tenantId,
      barcode: 'BASE-CUT',
      name: 'Packaged cut',
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });
    await assignBaseUnit(productId, kilogramUnitId);
    await getDatabase().insert(unitXProduct).values({
      id: nanoid(),
      tenantId,
      productId,
      unitId: baseUnitId,
      equivalence: 2,
      price: 350,
      isBase: false,
      barcode: '12345',
      createdAt: now(),
      updatedAt: now(),
    });

    const result = await appRouter
      .createCaller(makeContext('cashier'))
      .products.lookupByBarcode({ barcode: GS1_WEIGHT });

    expect(result).toBeNull();
  });

  it('honors gs1Scheme=none by looking up the full EAN-13 code', async () => {
    await insertProduct({ tenantId, barcode: GS1_WEIGHT, name: 'Full GS1 code product' });
    await appRouter.createCaller(makeContext('admin')).peripherals.register({
      siteId,
      kind: 'scanner',
      driver: 'wedge',
      config: { gs1Scheme: 'none' },
    });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: GS1_WEIGHT });
    expect(result).not.toBeNull();
    expect(result!.product.barcode).toBe(GS1_WEIGHT);
    expect(result!.parsed.kind).toBe('ean13');
    expect(result!.suggestedQuantity).toBeNull();
  });

  it('fails closed when a legacy active scanner row has an invalid prefix map', async () => {
    await insertProduct({ tenantId, barcode: GS1_PRICE, name: 'Legacy full-code product' });
    await getDatabase()
      .insert(sitePeripherals)
      .values({
        id: nanoid(),
        tenantId,
        siteId,
        kind: 'scanner',
        driver: 'wedge',
        config: { gs1Prefixes: { weight: [], price: [] } },
        isActive: true,
        createdAt: now(),
        updatedAt: now(),
      });

    const result = await appRouter
      .createCaller(makeContext('cashier'))
      .products.lookupByBarcode({ barcode: GS1_PRICE });

    expect(result).not.toBeNull();
    expect(result!.parsed.kind).toBe('ean13');
    expect(result!.suggestedQuantity).toBeNull();
    expect(result!.suggestedPrice).toBeNull();
  });

  it('honors cross-tenant isolation — a barcode from tenant B is null for tenant A', async () => {
    const db = getDatabase();
    const foreignTenantId = `tenant-${nanoid(6)}`;
    await db.insert(tenants).values({
      id: foreignTenantId,
      name: 'Foreign Tenant',
      slug: `foreign-${nanoid(6)}`,
      settings: {},
      isActive: true,
      createdAt: now(),
      updatedAt: now(),
    });
    await insertProduct({
      tenantId: foreignTenantId,
      barcode: '7700000000002',
      name: 'Other tenant product',
    });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: '7700000000002' });
    expect(result).toBeNull();
  });

  it('rejects a corrupted EAN-13 in strict policy as a misread, not a missing product', async () => {
    await insertProduct({ tenantId, barcode: '9788471800217', name: 'Corrupted barcode' });
    const caller = appRouter.createCaller(makeContext('cashier'));
    await expect(
      caller.products.lookupByBarcode({ barcode: '9788471800217', parsePolicy: 'strict' })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: { errorCode: 'GS1_CHECK_DIGIT_INVALID' },
    });
  });

  it('rejects a corrupted GS1 label in strict policy as a misread', async () => {
    await insertProduct({ tenantId, barcode: '12345', name: 'Corrupted GS1 product' });
    const caller = appRouter.createCaller(makeContext('cashier'));
    await expect(
      caller.products.lookupByBarcode({ barcode: '2012345012345', parsePolicy: 'strict' })
    ).rejects.toMatchObject({ cause: { errorCode: 'GS1_CHECK_DIGIT_INVALID' } });
  });

  it('still returns null for a valid EAN-13 that no product carries', async () => {
    const caller = appRouter.createCaller(makeContext('cashier'));
    await expect(
      caller.products.lookupByBarcode({ barcode: '7790000000003', parsePolicy: 'strict' })
    ).resolves.toBeNull();
  });

  it('falls through to exact lookup for basic Code128-style values in strict policy', async () => {
    await insertProduct({ tenantId, barcode: 'SKU-ABC-001', name: 'Code128 product' });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({
      barcode: 'SKU-ABC-001',
      parsePolicy: 'strict',
    });
    expect(result).not.toBeNull();
    expect(result!.product.name).toBe('Code128 product');
    expect(result!.parsed.kind).toBe('unknown');
  });

  it('falls through in permissive policy even when the checksum fails', async () => {
    // Use a different corrupted code to avoid colliding with the prior
    // strict-policy test's seeded product.
    await insertProduct({ tenantId, barcode: '9788471800218', name: 'Permissive lookup ok' });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({
      barcode: '9788471800218',
      parsePolicy: 'permissive',
    });
    expect(result).not.toBeNull();
    expect(result!.product.name).toBe('Permissive lookup ok');
    expect(result!.parsed.checksumValid).toBe(false);
  });

  it('skips inactive products', async () => {
    await insertProduct({ tenantId, barcode: '9999999999994', name: 'Inactive', isActive: false });
    const caller = appRouter.createCaller(makeContext('cashier'));
    const result = await caller.products.lookupByBarcode({ barcode: '9999999999994' });
    expect(result).toBeNull();
  });

  it('resolves a packaging-level barcode to the product AND the scanned unit (Tier B)', async () => {
    // Base-unit barcode on the product; a distinct case barcode on a
    // unit_x_product assignment (equivalence 24).
    // Letter-containing codes parse as kind=unknown, so they exercise the
    // packaging DB resolution directly without the EAN checksum path.
    const db = getDatabase();
    const productId = await insertProduct({
      tenantId,
      barcode: 'COLA-UNIT',
      name: 'Gaseosa (unidad + caja)',
    });
    const caseUnitId = nanoid();
    await db.insert(units).values({
      id: caseUnitId,
      tenantId,
      name: 'Caja',
      abbreviation: `CJ-${caseUnitId.slice(0, 4)}`,
      dimension: 'count',
      standardCode: 'XBX',
      referenceFactor: 1,
      isActive: true,
      createdAt: now(),
      updatedAt: now(),
    });
    await db.insert(unitXProduct).values([
      {
        id: nanoid(),
        productId,
        unitId: baseUnitId,
        equivalence: 1,
        price: 200,
        isBase: true,
        barcode: null,
        createdAt: now(),
        updatedAt: now(),
      },
      {
        id: nanoid(),
        tenantId,
        productId,
        unitId: caseUnitId,
        equivalence: 24,
        price: 4200,
        isBase: false,
        barcode: 'COLA-CASE',
        createdAt: now(),
        updatedAt: now(),
      },
    ]);

    const caller = appRouter.createCaller(makeContext('cashier'));

    // Scanning the CASE barcode resolves the product and the case unit.
    const cased = await caller.products.lookupByBarcode({ barcode: 'COLA-CASE' });
    expect(cased).not.toBeNull();
    expect(cased!.product.id).toBe(productId);
    expect(cased!.resolvedUnitId).toBe(caseUnitId);
    expect(cased!.resolvedUnitPrice).toBe(4200);

    // Scanning the product's BASE barcode leaves resolvedUnitId null.
    const base = await caller.products.lookupByBarcode({ barcode: 'COLA-UNIT' });
    expect(base).not.toBeNull();
    expect(base!.product.id).toBe(productId);
    expect(base!.resolvedUnitId).toBeNull();
  });
  it('enforces tenant-scoped uniqueness on product and packaging barcodes while allowing nulls and other tenants', async () => {
    const db = getDatabase();
    const first = await insertProduct({ tenantId, barcode: 'UNIQ-PROD', name: 'Producto Único A' });
    const second = await insertProduct({
      tenantId,
      barcode: 'UNIQ-PROD-B',
      name: 'Producto Único B',
    });

    // Duplicate products.barcode inside the same tenant is rejected by SQLite.
    await expect(
      insertProduct({ tenantId, barcode: 'UNIQ-PROD', name: 'Producto Duplicado' })
    ).rejects.toThrow(/UNIQUE constraint failed/i);

    // Another tenant may reuse the exact same manufacturer barcode.
    const otherTenantId = `tenant-barcode-other-${nanoid(6)}`;
    await db.insert(tenants).values({
      id: otherTenantId,
      name: 'Other Barcode Tenant',
      slug: otherTenantId,
      isActive: true,
      createdAt: now(),
      updatedAt: now(),
    });
    await expect(
      insertProduct({ tenantId: otherTenantId, barcode: 'UNIQ-PROD', name: 'Otro Tenant' })
    ).resolves.toBeTruthy();

    // Multiple NULL barcodes in the same tenant remain allowed.
    await expect(
      insertProduct({ tenantId, barcode: null, name: 'Sin Código A' })
    ).resolves.toBeTruthy();
    await expect(
      insertProduct({ tenantId, barcode: null, name: 'Sin Código B' })
    ).resolves.toBeTruthy();

    // Duplicate unit_x_product.barcode inside the same tenant is rejected by SQLite.
    await db.insert(unitXProduct).values({
      id: nanoid(),
      tenantId,
      productId: first,
      unitId: baseUnitId,
      equivalence: 12,
      price: 2400,
      isBase: false,
      barcode: 'UNIQ-PACK',
      createdAt: now(),
      updatedAt: now(),
    });
    await expect(
      db.insert(unitXProduct).values({
        id: nanoid(),
        tenantId,
        productId: second,
        unitId: baseUnitId,
        equivalence: 12,
        price: 2400,
        isBase: false,
        barcode: 'UNIQ-PACK',
        createdAt: now(),
        updatedAt: now(),
      })
    ).rejects.toThrow(/UNIQUE constraint failed/i);

    // The API write path surfaces a clear CONFLICT error instead of a raw SQLite error.
    const adminCaller = appRouter.createCaller(makeContext('admin'));
    await expect(
      adminCaller.products.create({
        name: 'API Duplicado Base',
        sku: `SKU-DUP-BASE-${nanoid(6)}`,
        price: 100,
        cost: 50,
        barcode: 'UNIQ-PROD',
      })
    ).rejects.toMatchObject({ code: 'CONFLICT' });

    await expect(
      adminCaller.products.create({
        name: 'API Duplicado Empaque',
        sku: `SKU-DUP-PACK-${nanoid(6)}`,
        price: 100,
        cost: 50,
        barcode: 'UNIQ-PACK',
      })
    ).rejects.toMatchObject({ code: 'CONFLICT' });

    const caseUnitId = nanoid();
    await db.insert(units).values({
      id: caseUnitId,
      tenantId,
      name: 'Caja Uniq',
      abbreviation: `CU-${caseUnitId.slice(0, 4)}`,
      dimension: 'count',
      standardCode: 'XBX',
      referenceFactor: 1,
      isActive: true,
      createdAt: now(),
      updatedAt: now(),
    });

    await expect(
      adminCaller.products.create({
        name: 'API Empaque Choca Con Base',
        sku: `SKU-DUP-XTABLE-${nanoid(6)}`,
        price: 100,
        cost: 50,
        unitAssignments: [
          { unitId: baseUnitId, equivalence: 1, price: 100, isBase: true },
          {
            unitId: caseUnitId,
            equivalence: 6,
            price: 550,
            isBase: false,
            barcode: 'UNIQ-PROD',
          },
        ],
      })
    ).rejects.toMatchObject({ code: 'CONFLICT' });

    await assignBaseUnit(second, baseUnitId);
    await expect(
      adminCaller.products.update({
        id: second,
        version: 0,
        barcode: 'UNIQ-PROD',
      })
    ).rejects.toMatchObject({ code: 'CONFLICT' });

    const hit = await appRouter
      .createCaller(makeContext('cashier'))
      .products.lookupByBarcode({ barcode: 'UNIQ-PACK' });
    expect(hit!.product.id).toBe(first);
  });
});
