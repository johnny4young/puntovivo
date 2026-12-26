import * as productRead from '../services/products/product-read.js';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';

import {
  auditLogs,
  initialInventory,
  inventoryBalances,
  products,
  sites,
  tenants,
  unitXProduct,
  units,
  users,
  vatRates,
} from '../db/schema.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import { createServer, type PuntovivoServer } from '../index.js';
import { parseImportNumber } from '../application/launch-migration/index.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { makeEnvelopeHeadersProxy } from './utils/criticalCommandFixture.js';
import {
  MAX_PRODUCT_IMPORT_ROWS,
  previewLaunchProductImportInput,
} from '../trpc/schemas/launchMigration.js';

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let userId: string;
let siteId: string;
let deviceId: string;

function createTestContext(
  role: Context['user'] extends infer U ? NonNullable<U>['role'] : never = 'admin',
  overrides?: { tenantId?: string; headers?: Record<string, string> }
): Context {
  const effectiveTenantId = overrides?.tenantId ?? tenantId;
  return {
    req: {
      server: server.app,
      headers: overrides?.headers ?? {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: {
      id: userId,
      email: 'admin@localhost',
      role,
      tenantId: effectiveTenantId,
    },
    tenantId: effectiveTenantId,
    siteId,
  };
}

function row(
  rowNumber: number,
  values: Partial<{
    name: string;
    sku: string;
    description: string;
    barcode: string;
    unit: string;
    price: string;
    price2: string;
    price3: string;
    cost: string;
    stock: string;
    minStock: string;
    taxName: string;
    taxRate: string;
    tracksStock: string;
    tracksLots: string;
    sellByFraction: string;
  }>
) {
  return { rowNumber, values };
}

describe(' launch migration', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    db = getDatabase();
    const admin = await db
      .select({ id: users.id, tenantId: users.tenantId })
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!admin) throw new Error('Expected seeded admin');
    tenantId = admin.tenantId;
    userId = admin.id;
    const site = await db
      .select({ id: sites.id })
      .from(sites)
      .where(eq(sites.tenantId, tenantId))
      .get();
    if (!site) throw new Error('Expected seeded site');
    siteId = site.id;

    const registration = await registerDeviceService(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'launch-migration-test',
    });
    deviceId = registration.deviceId;

    await appRouter.createCaller(createTestContext()).products.create({
      name: 'Existing product',
      sku: 'EXISTING-123A',
      barcode: ' 7700000123008 ',
      price: 10,
      cost: 4,
      stock: 0,
      minStock: 0,
      taxRate: 0,
      initialCost: 4,
      isActive: true,
    });
  });

  afterAll(async () => {
    await server.close();
  });

  it('parses dot, comma, currency, and automatic spreadsheet number formats', () => {
    expect(parseImportNumber('1,234.56', 'dot')).toBe(1234.56);
    expect(parseImportNumber('$ 1.234,56', 'comma')).toBe(1234.56);
    expect(parseImportNumber('1,234,567.89', 'dot')).toBe(1234567.89);
    expect(parseImportNumber('1.234.567,89', 'comma')).toBe(1234567.89);
    expect(parseImportNumber('1.234,56', 'auto')).toBe(1234.56);
    expect(parseImportNumber('2.500', 'auto')).toBe(2500);
    expect(parseImportNumber('1234.567', 'auto')).toBe(1234.567);
    expect(parseImportNumber('2,5', 'auto')).toBe(2.5);
    expect(parseImportNumber('not-a-number', 'auto')).toBeNull();
    expect(parseImportNumber('abc12', 'auto')).toBeNull();
    expect(parseImportNumber('=1+1', 'auto')).toBeNull();
    expect(parseImportNumber('1$2', 'auto')).toBeNull();
    expect(parseImportNumber('1,2,3', 'auto')).toBeNull();
    expect(parseImportNumber('1,23.45', 'dot')).toBeNull();
    expect(parseImportNumber('1 2', 'auto')).toBeNull();
    expect(parseImportNumber('1\n2', 'auto')).toBeNull();
    expect(parseImportNumber('1 234,56', 'auto')).toBe(1234.56);
  });

  it('rejects unknown envelope fields and duplicate row numbers', () => {
    expect(
      previewLaunchProductImportInput.safeParse({
        dataMode: 'real',
        sourceName: 'strict.csv',
        rows: [{ ...row(2, { name: 'Strict', sku: 'STRICT-123A' }), unexpected: true }],
      }).success
    ).toBe(false);
    expect(
      previewLaunchProductImportInput.safeParse({
        dataMode: 'real',
        sourceName: 'strict.csv',
        rows: [row(2, { name: 'Strict', sku: 'STRICT-123A' })],
        unexpected: true,
      }).success
    ).toBe(false);
    expect(
      previewLaunchProductImportInput.safeParse({
        dataMode: 'real',
        sourceName: 'duplicates.csv',
        rows: [
          row(2, { name: 'First', sku: 'ROW-FIRST-123A' }),
          row(2, { name: 'Second', sku: 'ROW-SECOND-123A' }),
        ],
      }).success
    ).toBe(false);
  });

  it('returns row-level description length issues within the bounded transport contract', async () => {
    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'demo',
        sourceName: 'descriptions.csv',
        rows: [
          row(2, {
            name: 'Allowed description',
            sku: 'DESCRIPTION-OK-123A',
            description: 'a'.repeat(1_500),
          }),
          row(3, {
            name: 'Long description',
            sku: 'DESCRIPTION-LONG-123A',
            description: 'b'.repeat(2_001),
          }),
        ],
      });

    expect(preview.rows[0]?.status).toBe('ready');
    expect(preview.dataMode).toBe('demo');
    expect(preview.rows[1]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'too_long', field: 'description' }],
    });
  });

  it('previews normalized rows with tenant-scoped file and database deduplication', async () => {
    const foreignTenantId = nanoid();
    await db.insert(tenants).values({
      id: foreignTenantId,
      name: 'Foreign tenant',
      slug: `foreign-${foreignTenantId}`,
      defaultCurrencyCode: 'COP',
      isActive: true,
    });
    await db.insert(products).values({
      id: nanoid(),
      tenantId: foreignTenantId,
      name: 'Foreign-only SKU',
      sku: 'FOREIGN-SAFE-123A',
      price: 1,
      cost: 1,
      initialCost: 1,
      currencyCode: 'COP',
      minStock: 0,
      isActive: true,
      syncStatus: 'pending',
      syncVersion: 1,
    });
    const deactivatedId = nanoid();
    await db.insert(products).values({
      id: deactivatedId,
      tenantId,
      name: 'Deactivated holder',
      sku: 'DEACTIVATED-123A',
      barcode: '7700000124012',
      price: 1,
      cost: 1,
      initialCost: 1,
      currencyCode: 'COP',
      minStock: 0,
      isActive: false,
      syncStatus: 'pending',
      syncVersion: 1,
    });
    const tenantUnit = await db.select().from(units).where(eq(units.tenantId, tenantId)).get();
    await db.insert(unitXProduct).values({
      id: nanoid(),
      productId: deactivatedId,
      unitId: tenantUnit!.id,
      isBase: true,
      barcode: '7700000124029',
    });

    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'real',
        sourceName: 'catalogo-inicial.csv',
        decimalFormat: 'comma',
        rows: [
          row(2, {
            name: 'Café premium',
            sku: 'NEW-123A',
            barcode: '7700000123992',
            price: '12.345,50',
            cost: '7.000,25',
            stock: '2,5',
            minStock: '1',
            taxRate: '19',
          }),
          row(3, { name: 'Repeated', sku: 'new-123a' }),
          row(4, { sku: 'MISSING-NAME' }),
          row(5, { name: 'Exists', sku: ' existing-123a ' }),
          row(6, { name: 'Existing barcode', sku: 'BARCODE-CLASH', barcode: '7700000123008' }),
          row(7, { name: 'Cross tenant safe', sku: 'FOREIGN-SAFE-123A' }),
          row(8, { name: 'Reused barcode', sku: 'REUSED-123A', barcode: '7700000124012' }),
          row(9, { name: 'Reused packaging', sku: 'REUSED-124A', barcode: '7700000124029' }),
        ],
      });

    expect(preview.summary).toEqual({ total: 8, ready: 4, duplicates: 3, invalid: 1 });
    expect(preview.rows[0]).toMatchObject({
      rowNumber: 2,
      status: 'ready',
      normalized: { price: 12345.5, cost: 7000.25, stock: 2.5 },
    });
    expect(preview.rows[1]?.issues).toContainEqual({
      code: 'duplicate_file_sku',
      field: 'sku',
    });
    expect(preview.rows[3]?.issues).toContainEqual({
      code: 'duplicate_existing_sku',
      field: 'sku',
    });
    expect(preview.rows[4]?.issues).toContainEqual({
      code: 'duplicate_existing_barcode',
      field: 'barcode',
    });
    expect(preview.rows[5]?.status).toBe('ready');
    expect(preview.rows[6]?.status).toBe('ready');
    expect(preview.rows[7]?.status).toBe('ready');
  });

  it('validates lot-tracking booleans and rejects opening stock without lot evidence', async () => {
    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'real',
        sourceName: 'lot-products.csv',
        rows: [
          row(2, {
            name: 'Tracked medicine',
            sku: 'TRACKED-IMPORT-123A',
            stock: '0',
            tracksLots: 'Sí',
          }),
          row(3, {
            name: 'Unsafe tracked medicine',
            sku: 'TRACKED-STOCK-123A',
            stock: '3',
            tracksLots: 'yes',
          }),
          row(4, {
            name: 'Unknown tracking mode',
            sku: 'TRACKED-INVALID-123A',
            stock: '0',
            tracksLots: 'sometimes',
          }),
        ],
      });

    expect(preview.rows[0]).toMatchObject({
      status: 'ready',
      normalized: { tracksLots: true, stock: 0 },
    });
    expect(preview.rows[1]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'lot_tracking_requires_zero_stock', field: 'stock' }],
    });
    expect(preview.rows[2]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'invalid_boolean', field: 'tracksLots' }],
    });
  });

  it('previews service semantics without silently converting inventory state', async () => {
    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'real',
        sourceName: 'services.csv',
        rows: [
          row(2, {
            name: 'Installation service',
            sku: 'SERVICE-READY-123A',
            stock: '0',
            tracksStock: 'No',
          }),
          row(3, {
            name: 'Legacy physical default',
            sku: 'PHYSICAL-DEFAULT-123A',
            stock: '0',
          }),
          row(4, {
            name: 'Stocked service',
            sku: 'SERVICE-STOCK-123A',
            stock: '2',
            tracksStock: 'false',
          }),
          row(5, {
            name: 'Lot service',
            sku: 'SERVICE-LOT-123A',
            stock: '0',
            tracksStock: '0',
            tracksLots: 'yes',
          }),
          row(6, {
            name: 'Unknown service mode',
            sku: 'SERVICE-UNKNOWN-123A',
            tracksStock: 'sometimes',
          }),
        ],
      });

    expect(preview.rows[0]).toMatchObject({
      status: 'ready',
      normalized: { tracksStock: false, tracksLots: false, stock: 0 },
    });
    expect(preview.rows[1]).toMatchObject({
      status: 'ready',
      normalized: { tracksStock: true },
    });
    expect(preview.rows[2]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'service_requires_zero_stock', field: 'stock' }],
    });
    expect(preview.rows[3]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'service_tracking_conflict', field: 'tracksLots' }],
    });
    expect(preview.rows[4]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'invalid_boolean', field: 'tracksStock' }],
    });
  });

  it('resolves tenant units and tax names while failing closed on ambiguous source values', async () => {
    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'real',
        sourceName: 'source-aware-products.csv',
        rows: [
          row(2, {
            name: 'Resolved catalogs',
            sku: 'PROFILE-RESOLVED-123A',
            unit: 'kg',
            taxName: 'IVA 19%',
            taxRate: '19',
          }),
          row(3, {
            name: 'Unknown unit',
            sku: 'PROFILE-UNIT-123A',
            unit: 'pallet',
          }),
          row(4, {
            name: 'Unknown tax',
            sku: 'PROFILE-TAX-123A',
            taxName: 'VAT external',
          }),
          row(5, {
            name: 'Mismatched tax',
            sku: 'PROFILE-TAX-MISMATCH-123A',
            taxName: 'IVA 19%',
            taxRate: '5',
          }),
        ],
      });

    expect(preview.rows[0]).toMatchObject({
      status: 'ready',
      normalized: { unit: 'kg', taxName: 'IVA 19%', taxRate: 19 },
    });
    expect(preview.rows[0]?.normalized.unitId).toBeTruthy();
    expect(preview.rows[0]?.normalized.vatRateId).toBeTruthy();
    expect(preview.rows[1]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'unit_not_found', field: 'unit' }],
    });
    expect(preview.rows[2]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'tax_not_found', field: 'taxName' }],
    });
    expect(preview.rows[3]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'ambiguous_tax', field: 'taxName' }],
    });
  });

  it('fails closed when normalized unit and tax catalogs have multiple matches', async () => {
    const duplicateUnitId = nanoid();
    const duplicateVatRateId = nanoid();
    await db.insert(units).values({
      id: duplicateUnitId,
      tenantId,
      name: 'Kilogramo',
      abbreviation: 'KILO2',
      isActive: true,
    });
    await db.insert(vatRates).values({
      id: duplicateVatRateId,
      tenantId,
      name: 'iva 19%',
      rate: 19,
      isActive: true,
    });

    try {
      const preview = await appRouter
        .createCaller(createTestContext())
        .launchMigration.previewProducts({
          dataMode: 'demo',
          sourceName: 'ambiguous-catalogs.csv',
          rows: [
            row(2, {
              name: 'Ambiguous catalogs',
              sku: 'PROFILE-AMBIGUOUS-123A',
              unit: 'kg',
              taxName: 'IVA 19%',
              taxRate: '19',
            }),
          ],
        });

      expect(preview.rows[0]).toMatchObject({
        status: 'invalid',
        issues: expect.arrayContaining([
          { code: 'ambiguous_unit', field: 'unit' },
          { code: 'ambiguous_tax', field: 'taxName' },
        ]),
      });
    } finally {
      await db.delete(units).where(eq(units.id, duplicateUnitId)).run();
      await db.delete(vatRates).where(eq(vatRates.id, duplicateVatRateId)).run();
    }
  });

  it('does not resolve unit or tax catalogs from another tenant', async () => {
    const foreignTenantId = nanoid();
    const foreignUnitId = nanoid();
    const foreignVatRateId = nanoid();
    await db.insert(tenants).values({
      id: foreignTenantId,
      name: 'Foreign import catalogs',
      slug: `foreign-import-${foreignTenantId}`,
      defaultCurrencyCode: 'COP',
      isActive: true,
    });
    await db.insert(units).values({
      id: foreignUnitId,
      tenantId: foreignTenantId,
      name: 'Pallet',
      abbreviation: 'PAL',
      isActive: true,
    });
    await db.insert(vatRates).values({
      id: foreignVatRateId,
      tenantId: foreignTenantId,
      name: 'External VAT 7%',
      rate: 7,
      isActive: true,
    });

    try {
      const preview = await appRouter
        .createCaller(createTestContext())
        .launchMigration.previewProducts({
          dataMode: 'demo',
          sourceName: 'foreign-catalogs.csv',
          rows: [
            row(2, {
              name: 'Tenant-scoped catalogs',
              sku: 'PROFILE-TENANT-CATALOG-123A',
              unit: 'PAL',
              taxName: 'External VAT 7%',
              taxRate: '7',
            }),
          ],
        });

      expect(preview.rows[0]).toMatchObject({
        status: 'invalid',
        issues: expect.arrayContaining([
          { code: 'unit_not_found', field: 'unit' },
          { code: 'tax_not_found', field: 'taxName' },
        ]),
      });
    } finally {
      await db.delete(units).where(eq(units.id, foreignUnitId)).run();
      await db.delete(vatRates).where(eq(vatRates.id, foreignVatRateId)).run();
      await db.delete(tenants).where(eq(tenants.id, foreignTenantId)).run();
    }
  });

  it('flags a duplicate barcode inside the source file before confirmation', async () => {
    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'demo',
        sourceName: 'duplicate-barcodes.csv',
        rows: [
          row(2, {
            name: 'First barcode',
            sku: 'PROFILE-BARCODE-FIRST-123A',
            barcode: '7709999000000',
          }),
          row(3, {
            name: 'Repeated barcode',
            sku: 'PROFILE-BARCODE-SECOND-123A',
            barcode: '7709999000000',
          }),
        ],
      });

    expect(preview.rows[0]?.status).toBe('ready');
    expect(preview.rows[1]).toMatchObject({
      status: 'duplicate',
      issues: [{ code: 'duplicate_file_barcode', field: 'barcode' }],
    });
  });

  it('imports with validated units and exact stock without hydrating unused display relations', async () => {
    const sku = `LEAN-IMPORT-${nanoid()}`;
    const input = {
      dataMode: 'real' as const,
      sourceName: 'lean-import.csv',
      rows: [
        row(2, {
          name: 'Lean import',
          sku,
          unit: 'kg',
          stock: '4',
          cost: '7.81',
          price: '12.50',
          taxRate: '19',
        }),
      ],
    };
    const caller = appRouter.createCaller(createTestContext());
    const preview = await caller.launchMigration.previewProducts(input);
    expect(preview.summary.ready).toBe(1);
    const hydrate = vi.spyOn(productRead, 'getProductWithRelations');
    let productId = '';
    try {
      const result = await caller.launchMigration.importProducts({
        ...input,
        confirmedRealData: true,
        previewHash: preview.previewHash,
      });
      expect(result.summary).toMatchObject({
        imported: 1,
        stockInitialized: 1,
        failed: 0,
        warnings: 0,
      });
      productId = result.importedRows[0]!.productId;
      expect(hydrate).not.toHaveBeenCalled();
    } finally {
      hydrate.mockRestore();
    }
    const stored = await productRead.getProductWithRelations(db, productId, tenantId);
    expect(stored).toMatchObject({
      id: productId,
      sku,
      stock: 4,
      cost: 7.81,
      price: 12.5,
      taxRate: 19,
    });
    expect(stored?.unitAssignments).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ unitAbbreviation: 'KG', isBase: true, equivalence: 1 }),
      ])
    );
    expect(
      db
        .select()
        .from(products)
        .where(and(eq(products.id, productId), eq(products.tenantId, tenantId)))
        .get()
    ).toMatchObject({ inventoryValueCents: 3124, cogsValueCents: 3124, valuationQuantity: 4 });
    expect(
      await productRead.getProductWithRelations(db, productId, 'foreign-import-tenant')
    ).toBeNull();
  });

  it('imports price tiers 2 and 3 on the product and its base unit', async () => {
    const sku = `TIER-IMPORT-${nanoid()}`;
    const input = {
      dataMode: 'real' as const,
      sourceName: 'monica-export.csv',
      decimalFormat: 'comma' as const,
      rows: [
        row(2, {
          name: 'Arroz 500 g',
          sku,
          unit: 'und',
          cost: '2.100',
          price: '3.000',
          price2: '2.800',
          price3: '2.650,50',
        }),
      ],
    };
    const caller = appRouter.createCaller(createTestContext());
    const preview = await caller.launchMigration.previewProducts(input);
    expect(preview.rows[0]).toMatchObject({
      status: 'ready',
      normalized: { price: 3000, price2: 2800, price3: 2650.5, stock: 0 },
    });
    const result = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: preview.previewHash,
    });
    expect(result.summary).toMatchObject({ imported: 1, stockInitialized: 0, failed: 0 });
    const productId = result.importedRows[0]!.productId;
    expect(db.select().from(products).where(eq(products.id, productId)).get()).toMatchObject({
      price: 3000,
      price2: 2800,
      price3: 2650.5,
    });
    expect(
      db.select().from(unitXProduct).where(eq(unitXProduct.productId, productId)).get()
    ).toMatchObject({ price: 3000, price2: 2800, price3: 2650.5, isBase: true });
  });

  it('rejects negative or non-numeric price tiers per row', async () => {
    const preview = await appRouter
      .createCaller(createTestContext())
      .launchMigration.previewProducts({
        dataMode: 'demo',
        sourceName: 'tiers.csv',
        rows: [
          row(2, { name: 'Bad tiers', sku: `TIER-BAD-${nanoid()}`, price2: '-1', price3: 'abc' }),
        ],
      });
    expect(preview.rows[0]?.status).toBe('invalid');
    expect(preview.rows[0]?.issues).toEqual(
      expect.arrayContaining([
        { code: 'out_of_range', field: 'price2' },
        { code: 'invalid_number', field: 'price3' },
      ])
    );
  });

  it('accepts up to 2,000 product rows per import and rejects more', () => {
    const rows = (count: number) =>
      Array.from({ length: count }, (_, index) =>
        row(index + 2, { name: `Bulk ${index}`, sku: `BULK-${index}` })
      );
    const parse = (count: number) =>
      previewLaunchProductImportInput.safeParse({
        dataMode: 'demo',
        sourceName: 'bulk.csv',
        rows: rows(count),
      }).success;
    expect(parse(MAX_PRODUCT_IMPORT_ROWS)).toBe(true);
    expect(parse(MAX_PRODUCT_IMPORT_ROWS + 1)).toBe(false);
  });

  it('imports a zero-stock product with lot tracking enabled', async () => {
    const input = {
      dataMode: 'real' as const,
      sourceName: 'tracked-products.csv',
      rows: [
        row(2, {
          name: 'Tracked import ready',
          sku: `TRACKED-READY-${nanoid()}`,
          stock: '0',
          tracksLots: 'true',
        }),
      ],
    };
    const caller = appRouter.createCaller(createTestContext());
    const preview = await caller.launchMigration.previewProducts(input);
    const result = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: preview.previewHash,
    });

    expect(result.summary).toMatchObject({ imported: 1, stockInitialized: 0, failed: 0 });
    const imported = await db
      .select({ tracksLots: products.tracksLots })
      .from(products)
      .where(eq(products.sku, input.rows[0]!.values.sku!))
      .get();
    expect(imported?.tracksLots).toBe(true);
  });

  it('imports a service without creating inventory balances', async () => {
    const sku = `SERVICE-IMPORT-${nanoid()}`;
    const input = {
      dataMode: 'real' as const,
      sourceName: 'service-products.csv',
      rows: [
        row(2, {
          name: 'Delivery and setup',
          sku,
          price: '45',
          stock: '0',
          tracksStock: 'No',
        }),
      ],
    };
    const caller = appRouter.createCaller(createTestContext());
    const preview = await caller.launchMigration.previewProducts(input);
    const result = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: preview.previewHash,
    });

    expect(result.summary).toMatchObject({ imported: 1, stockInitialized: 0, failed: 0 });
    const imported = await db
      .select({ id: products.id, tracksStock: products.tracksStock })
      .from(products)
      .where(and(eq(products.tenantId, tenantId), eq(products.sku, sku)))
      .get();
    expect(imported?.tracksStock).toBe(false);
    expect(
      await db
        .select()
        .from(inventoryBalances)
        .where(eq(inventoryBalances.productId, imported!.id))
        .all()
    ).toHaveLength(0);
  });

  it('imports products, prices, and opening stock with audit evidence and retry-safe skips', async () => {
    const input = {
      dataMode: 'real' as const,
      sourceName: 'launch-products.xlsx',
      decimalFormat: 'dot' as const,
      rows: [
        row(2, {
          name: 'Imported cacao',
          sku: 'IMPORT-123A-CACAO',
          description: 'Launch catalog',
          barcode: '7700000123114',
          unit: 'KG',
          price: '15.50',
          cost: '8.25',
          stock: '12.5',
          minStock: '3',
          taxName: 'IVA 19%',
          taxRate: '19',
        }),
        row(3, { name: '', sku: 'INVALID-123A' }),
        row(4, {
          name: 'Imported zero stock',
          sku: 'IMPORT-123A-ZERO',
          price: '5',
          cost: '2',
          stock: '0',
        }),
      ],
    };
    const caller = appRouter.createCaller(createTestContext());
    const preview = await caller.launchMigration.previewProducts(input);
    const result = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: preview.previewHash,
    });

    expect(result.summary).toEqual({
      total: 3,
      imported: 2,
      stockInitialized: 1,
      skipped: 0,
      invalid: 1,
      failed: 0,
      warnings: 0,
    });
    const product = await db
      .select()
      .from(products)
      .where(and(eq(products.tenantId, tenantId), eq(products.sku, 'IMPORT-123A-CACAO')))
      .get();
    expect(product).toMatchObject({
      name: 'Imported cacao',
      price: 15.5,
      cost: 8.25,
      initialCost: 8.25,
      minStock: 3,
      taxRate: 19,
      vatRateId: expect.any(String),
    });
    const importedUnit = await db
      .select({ abbreviation: units.abbreviation })
      .from(unitXProduct)
      .innerJoin(units, eq(unitXProduct.unitId, units.id))
      .where(eq(unitXProduct.productId, product!.id))
      .get();
    expect(importedUnit?.abbreviation).toBe('KG');
    const balance = await db
      .select()
      .from(inventoryBalances)
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, product!.id)
        )
      )
      .get();
    expect(balance?.onHand).toBe(12.5);
    const opening = await db
      .select()
      .from(initialInventory)
      .where(
        and(eq(initialInventory.tenantId, tenantId), eq(initialInventory.productId, product!.id))
      )
      .get();
    expect(opening).toMatchObject({ mode: 'initial', quantity: 12.5, cost: 8.25 });

    const audit = await db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, result.importId),
          eq(auditLogs.action, 'data_import.products')
        )
      )
      .get();
    expect(audit?.actorId).toBe(userId);
    expect(audit?.resourceType).toBe('data_import');
    expect(JSON.stringify(audit)).not.toContain('Imported cacao');
    expect(JSON.stringify(audit)).not.toContain('launch-products.xlsx');
    expect(audit?.metadata).toMatchObject({ dataMode: 'real', sourceFormat: 'xlsx' });

    const retryPreview = await caller.launchMigration.previewProducts(input);
    const retry = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: retryPreview.previewHash,
    });
    expect(retry.summary).toMatchObject({ imported: 0, skipped: 2, invalid: 1 });
    expect(retry.skippedRows).toEqual(
      expect.arrayContaining([
        {
          rowNumber: 2,
          issues: expect.arrayContaining([
            { code: 'duplicate_existing_sku', field: 'sku' },
            { code: 'duplicate_existing_barcode', field: 'barcode' },
          ]),
        },
        {
          rowNumber: 4,
          issues: [{ code: 'duplicate_existing_sku', field: 'sku' }],
        },
      ])
    );
  });

  it('rejects stale preview hashes and non-admin callers', async () => {
    const input = {
      dataMode: 'real' as const,
      sourceName: 'guard.csv',
      decimalFormat: 'auto' as const,
      rows: [row(2, { name: 'Guarded', sku: 'GUARD-123A' })],
    };
    const admin = appRouter.createCaller(createTestContext());
    await expect(
      admin.launchMigration.importProducts({
        ...input,
        confirmedRealData: true,
        previewHash: '0'.repeat(64),
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    const manager = appRouter.createCaller(createTestContext('manager'));
    await expect(manager.launchMigration.previewProducts(input)).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
  });

  it('habilita venta fraccionada al importar productos por peso, volumen o longitud y permite vender decimales en caja', async () => {
    const caller = appRouter.createCaller(createTestContext());
    const suffix = nanoid(6);

    const input = {
      dataMode: 'real' as const,
      sourceName: 'fraccionados.csv',
      decimalFormat: 'comma' as const,
      rows: [
        row(2, {
          name: 'Tomate chonto',
          sku: `tomate-kg-${suffix}`,
          unit: 'KG',
          price: '4500',
          cost: '3000',
          stock: '12,5',
        }),
        row(3, {
          name: 'Aceite a granel',
          sku: `aceite-lt-${suffix}`,
          unit: 'Litro',
          price: '9200',
          cost: '6800',
          stock: '8,5',
        }),
        row(4, {
          name: 'Cable calibre doce',
          sku: `cable-mt-${suffix}`,
          unit: 'Metro',
          price: '3100',
          cost: '2000',
          stock: '25,5',
        }),
      ],
    };

    const preview = await caller.launchMigration.previewProducts(input);
    expect(preview.summary).toEqual({ total: 3, ready: 3, duplicates: 0, invalid: 0 });
    for (const previewRow of preview.rows) {
      expect(previewRow.normalized).toMatchObject({
        sellByFraction: true,
        sellByFractionSource: 'inferred',
        fractionStep: 0.001,
        fractionMinimum: 0.001,
      });
      expect(previewRow.issues).toEqual([]);
    }

    const committed = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: preview.previewHash,
    });
    expect(committed.summary.imported).toBe(3);

    const tomateId = committed.importedRows.find(item => item.rowNumber === 2)!.productId;
    const storedTomate = await db.select().from(products).where(eq(products.id, tomateId)).get();
    expect(storedTomate).toMatchObject({
      sellByFraction: true,
      fractionStep: 0.001,
      fractionMinimum: 0.001,
    });

    const baseUnit = await db
      .select({ unitId: unitXProduct.unitId })
      .from(unitXProduct)
      .where(and(eq(unitXProduct.productId, tomateId), eq(unitXProduct.isBase, true)))
      .get();

    const salesCaller = appRouter.createCaller(
      createTestContext('admin', {
        headers: makeEnvelopeHeadersProxy({ getDeviceId: () => deviceId }),
      })
    );
    await salesCaller.cashSessions.open({
      registerName: `Caja fraccionada ${suffix}`,
      openingFloat: 100,
      denominations: [{ value: 100, count: 1 }],
    });

    const sale = await salesCaller.sales.create({
      items: [
        {
          productId: tomateId,
          unitId: baseUnit!.unitId,
          quantity: 1.5,
          unitPrice: 4500,
          discount: 0,
          taxRate: 0,
        },
      ],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      amountReceived: 7000,
      status: 'completed',
    });
    expect(sale.id).toBeTruthy();
  });

  it('respeta la columna explícita sellByFraction, permite no inventariables pesados y conserva advertencias en el reporte', async () => {
    const caller = appRouter.createCaller(createTestContext());
    const suffix = nanoid(6);
    const input = {
      dataMode: 'real' as const,
      sourceName: 'loyverse-mix.csv',
      decimalFormat: 'dot' as const,
      rows: [
        row(2, {
          name: 'Carne a granel',
          sku: `loy-peso-${suffix}`,
          price: '18000',
          cost: '12000',
          stock: '5.5',
          tracksStock: 'Y',
          sellByFraction: 'Y',
        }),
        row(3, {
          name: 'Arroz empacado',
          sku: `loy-entero-${suffix}`,
          unit: 'KG',
          price: '4800',
          cost: '3500',
          stock: '12.5',
          tracksStock: 'Y',
          sellByFraction: 'N',
        }),
        row(4, {
          name: 'Fruta sin inventario',
          sku: `loy-no-stock-${suffix}`,
          price: '6000',
          cost: '3500',
          stock: '0',
          tracksStock: 'N',
          sellByFraction: 'Y',
        }),
        row(5, {
          name: 'Servicio por kilo sin columna explícita',
          sku: `srv-kg-${suffix}`,
          unit: 'KG',
          price: '15000',
          cost: '0',
          stock: '0',
          tracksStock: 'N',
        }),
        row(6, {
          name: 'Booleano inválido',
          sku: `bad-bool-${suffix}`,
          unit: 'UND',
          price: '2000',
          cost: '1000',
          stock: '2.5',
          sellByFraction: 'maybe',
        }),
      ],
    };

    const preview = await caller.launchMigration.previewProducts(input);
    expect(preview.summary).toEqual({ total: 5, ready: 4, duplicates: 0, invalid: 1 });

    // Row 2: explicit Y without unit -> ready + fractional_without_unit warning
    expect(preview.rows[0]).toMatchObject({
      status: 'ready',
      normalized: {
        sellByFraction: true,
        sellByFractionSource: 'explicit',
        fractionStep: 0.001,
        fractionMinimum: 0.001,
      },
      issues: [{ code: 'fractional_without_unit', field: 'unit' }],
    });

    // Row 3: KG + explicit N -> stays whole + decimal_stock_whole_unit warning
    expect(preview.rows[1]).toMatchObject({
      status: 'ready',
      normalized: {
        sellByFraction: false,
        sellByFractionSource: 'explicit',
        fractionStep: null,
        fractionMinimum: null,
      },
      issues: [{ code: 'decimal_stock_whole_unit', field: 'stock' }],
    });

    // Row 4: tracksStock N + explicit Y -> accepted ready + fractional_without_unit warning
    expect(preview.rows[2]).toMatchObject({
      status: 'ready',
      normalized: {
        tracksStock: false,
        sellByFraction: true,
        sellByFractionSource: 'explicit',
        fractionStep: 0.001,
        fractionMinimum: 0.001,
      },
      issues: [{ code: 'fractional_without_unit', field: 'unit' }],
    });

    // Row 5: tracksStock N + unit KG + omitted sellByFraction -> never auto-inferred
    expect(preview.rows[3]).toMatchObject({
      status: 'ready',
      normalized: {
        tracksStock: false,
        sellByFraction: false,
        sellByFractionSource: 'default',
        fractionStep: null,
        fractionMinimum: null,
      },
      issues: [],
    });

    // Row 6: invalid boolean -> invalid, does NOT emit decimal_stock_whole_unit
    expect(preview.rows[4]).toMatchObject({
      status: 'invalid',
      issues: [{ code: 'invalid_boolean', field: 'sellByFraction' }],
    });

    const committed = await caller.launchMigration.importProducts({
      ...input,
      confirmedRealData: true,
      previewHash: preview.previewHash,
    });
    expect(committed.summary).toMatchObject({
      imported: 4,
      invalid: 1,
      warnings: 3,
    });
    expect(committed.importedRows.find(r => r.rowNumber === 2)?.issues).toEqual([
      { code: 'fractional_without_unit', field: 'unit' },
    ]);
    expect(committed.importedRows.find(r => r.rowNumber === 3)?.issues).toEqual([
      { code: 'decimal_stock_whole_unit', field: 'stock' },
    ]);
    expect(committed.importedRows.find(r => r.rowNumber === 4)?.issues).toEqual([
      { code: 'fractional_without_unit', field: 'unit' },
    ]);

    // Verify non-stock-tracked weighed product sells 1.5 at the register
    const nonStockId = committed.importedRows.find(r => r.rowNumber === 4)!.productId;
    const nonStockUnit = await db
      .select({ unitId: unitXProduct.unitId })
      .from(unitXProduct)
      .where(and(eq(unitXProduct.productId, nonStockId), eq(unitXProduct.isBase, true)))
      .get();
    const nonStockSalesCaller = appRouter.createCaller(
      createTestContext('admin', {
        headers: makeEnvelopeHeadersProxy({ getDeviceId: () => deviceId }),
      })
    );
    const nonStockSale = await nonStockSalesCaller.sales.create({
      items: [
        {
          productId: nonStockId,
          unitId: nonStockUnit!.unitId,
          quantity: 1.5,
          unitPrice: 6000,
          discount: 0,
          taxRate: 0,
        },
      ],
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      amountReceived: 9000,
      status: 'completed',
    });
    expect(nonStockSale.id).toBeTruthy();
  });

  it('no emite decimal_stock_whole_unit cuando la unidad no existe o tracksStock es inválido', async () => {
    const caller = appRouter.createCaller(createTestContext());
    const preview = await caller.launchMigration.previewProducts({
      dataMode: 'demo',
      sourceName: 'guard-warnings.csv',
      decimalFormat: 'dot',
      rows: [
        row(2, {
          name: 'Unidad inexistente',
          sku: 'no-unit-dec-a',
          unit: 'INEXISTENTE',
          stock: '4.5',
        }),
        row(3, {
          name: 'Stock tracking inválido',
          sku: 'bad-track-dec-b',
          unit: 'UND',
          tracksStock: 'talvez',
          stock: '4.5',
        }),
      ],
    });
    expect(preview.rows[0]?.issues).toEqual([{ code: 'unit_not_found', field: 'unit' }]);
    expect(preview.rows[1]?.issues).toEqual([{ code: 'invalid_boolean', field: 'tracksStock' }]);
  });

  it('clasifica unidades heredadas y alias extendidos sin confundir Lote o Granel ni romper L junto a LT', async () => {
    const caller = appRouter.createCaller(createTestContext());
    const customMassId = nanoid();
    const legacyMetroId = nanoid();
    const legacyLoteId = nanoid();
    const legacyGranelId = nanoid();
    const literLId = nanoid();

    await db.insert(units).values([
      {
        id: customMassId,
        tenantId,
        name: 'Arroba',
        abbreviation: 'ARR',
        dimension: 'mass',
        isActive: true,
      },
      {
        id: legacyMetroId,
        tenantId,
        name: 'Metros',
        abbreviation: 'MTRL',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
      {
        id: legacyLoteId,
        tenantId,
        name: 'Lote',
        abbreviation: 'LOT',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
      {
        id: legacyGranelId,
        tenantId,
        name: 'Granel',
        abbreviation: 'GRN',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
      {
        id: literLId,
        tenantId,
        name: 'Litro corto',
        abbreviation: 'L',
        dimension: 'volume',
        standardCode: 'LTR',
        isActive: true,
      },
    ]);

    try {
      const preview = await caller.launchMigration.previewProducts({
        dataMode: 'demo',
        sourceName: 'unidades-heredadas.csv',
        rows: [
          row(2, { name: 'Papa por arroba', sku: 'u-arr-a', unit: 'ARR', stock: '2' }),
          row(3, { name: 'Tela por metro', sku: 'u-mt-b', unit: 'MTRL', stock: '5' }),
          row(4, { name: 'Caja estándar', sku: 'u-cj-c', unit: 'CJ', stock: '3' }),
          row(5, { name: 'Unidad estándar', sku: 'u-und-d', unit: 'UND', stock: '4' }),
          row(6, { name: 'Lote heredado', sku: 'u-lot-e', unit: 'LOT', stock: '2' }),
          row(7, { name: 'Granel heredado', sku: 'u-grn-f', unit: 'GRN', stock: '2' }),
          // Tenant has both L and LT; LT must still resolve cleanly via Pass 1
          row(8, { name: 'Leche en litros', sku: 'u-lt-g', unit: 'LT', stock: '6' }),
        ],
      });

      expect(preview.rows[0]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: true, sellByFractionSource: 'inferred' },
      });
      expect(preview.rows[1]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: true, sellByFractionSource: 'inferred' },
      });
      expect(preview.rows[2]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: false, sellByFractionSource: 'default' },
      });
      expect(preview.rows[3]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: false, sellByFractionSource: 'default' },
      });
      expect(preview.rows[4]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: false, sellByFractionSource: 'default' },
      });
      expect(preview.rows[5]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: false, sellByFractionSource: 'default' },
      });
      expect(preview.rows[6]).toMatchObject({
        status: 'ready',
        normalized: { sellByFraction: true, sellByFractionSource: 'inferred' },
      });
    } finally {
      await db.delete(units).where(eq(units.id, customMassId)).run();
      await db.delete(units).where(eq(units.id, legacyMetroId)).run();
      await db.delete(units).where(eq(units.id, legacyLoteId)).run();
      await db.delete(units).where(eq(units.id, legacyGranelId)).run();
      await db.delete(units).where(eq(units.id, literLId)).run();
    }
  });

  it('evita que Litro resuelva a una unidad heredada LT llamada Lote y no infiere fraccionada para LT=Lote ni GR=Granel', async () => {
    const legacyTenantId = nanoid();
    const loteLtId = nanoid();
    const granelGrId = nanoid();
    await db.insert(tenants).values({
      id: legacyTenantId,
      name: 'Tenant legado unidades',
      slug: `legacy-units-${legacyTenantId}`,
      defaultCurrencyCode: 'COP',
      isActive: true,
    });
    await db.insert(units).values([
      {
        id: loteLtId,
        tenantId: legacyTenantId,
        name: 'Lote',
        abbreviation: 'LT',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
      {
        id: granelGrId,
        tenantId: legacyTenantId,
        name: 'Granel',
        abbreviation: 'GR',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
    ]);

    try {
      const caller = appRouter.createCaller(
        createTestContext('admin', { tenantId: legacyTenantId })
      );
      const preview = await caller.launchMigration.previewProducts({
        dataMode: 'demo',
        sourceName: 'legacy-lote-granel.csv',
        rows: [
          row(2, { name: 'Aceite', sku: 'leg-litro-a', unit: 'Litro', stock: '2' }),
          row(3, { name: 'Lote de ropa', sku: 'leg-lt-b', unit: 'LT', stock: '2' }),
          row(4, { name: 'Paquete granel', sku: 'leg-gr-c', unit: 'GR', stock: '2' }),
        ],
      });

      // Litro must NOT match LT=Lote
      expect(preview.rows[0]).toMatchObject({
        status: 'invalid',
        issues: [{ code: 'unit_not_found', field: 'unit' }],
      });
      // LT=Lote and GR=Granel match by exact Pass 1 abbreviation, but stay non-fractional because dimension is null and name is not mass/volume
      expect(preview.rows[1]).toMatchObject({
        status: 'ready',
        normalized: { unitId: loteLtId, sellByFraction: false, sellByFractionSource: 'default' },
      });
      expect(preview.rows[2]).toMatchObject({
        status: 'ready',
        normalized: { unitId: granelGrId, sellByFraction: false, sellByFractionSource: 'default' },
      });
    } finally {
      await db.delete(units).where(eq(units.tenantId, legacyTenantId)).run();
      await db.delete(tenants).where(eq(tenants.id, legacyTenantId)).run();
    }
  });

  it('no multiplica por 1000 existencias decimales menores a 1 con 3 decimales en formato auto y emite decimal_stock_whole_unit', async () => {
    expect(parseImportNumber('0.250', 'auto')).toBe(0.25);
    expect(parseImportNumber('0,125', 'auto')).toBe(0.125);
    expect(parseImportNumber('0.001', 'auto')).toBe(0.001);
    expect(parseImportNumber('0.500', 'auto')).toBe(0.5);
    expect(parseImportNumber('1.000', 'auto')).toBe(1000);

    const caller = appRouter.createCaller(createTestContext('admin'));
    const preview = await caller.launchMigration.previewProducts({
      dataMode: 'demo',
      sourceName: 'auto-decimal-stock.csv',
      decimalFormat: 'auto',
      rows: [row(2, { name: 'Arroz bolsa', sku: 'ARR-AUTO-500', unit: 'UND', stock: '0.500' })],
    });

    expect(preview.rows[0]).toMatchObject({
      status: 'ready',
      normalized: { stock: 0.5, sellByFraction: false },
      issues: [{ code: 'decimal_stock_whole_unit', field: 'stock' }],
    });
  });

  it('infiere dimensión y venta fraccionada para unidades heredadas con nombres en inglés sin dimension ni standardCode', async () => {
    const legacyEnTenantId = nanoid();
    const kgEnId = nanoid();
    const literEnId = nanoid();
    await db.insert(tenants).values({
      id: legacyEnTenantId,
      name: 'Tenant legado EN',
      slug: `legacy-en-${legacyEnTenantId}`,
      defaultCurrencyCode: 'USD',
      isActive: true,
    });
    await db.insert(units).values([
      {
        id: kgEnId,
        tenantId: legacyEnTenantId,
        name: 'Kilogram',
        abbreviation: 'KG',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
      {
        id: literEnId,
        tenantId: legacyEnTenantId,
        name: 'Liter',
        abbreviation: 'LT',
        dimension: null,
        standardCode: null,
        isActive: true,
      },
    ]);

    try {
      const caller = appRouter.createCaller(
        createTestContext('admin', { tenantId: legacyEnTenantId })
      );
      const preview = await caller.launchMigration.previewProducts({
        dataMode: 'demo',
        sourceName: 'legacy-en-units.csv',
        rows: [
          row(2, { name: 'Bulk coffee', sku: 'EN-KG-1', unit: 'KG', stock: '2.5' }),
          row(3, { name: 'Olive oil', sku: 'EN-LT-1', unit: 'Liter', stock: '1.5' }),
        ],
      });

      expect(preview.rows[0]).toMatchObject({
        status: 'ready',
        normalized: { unitId: kgEnId, sellByFraction: true, sellByFractionSource: 'inferred' },
      });
      expect(preview.rows[1]).toMatchObject({
        status: 'ready',
        normalized: { unitId: literEnId, sellByFraction: true, sellByFractionSource: 'inferred' },
      });
    } finally {
      await db.delete(units).where(eq(units.tenantId, legacyEnTenantId)).run();
      await db.delete(tenants).where(eq(tenants.id, legacyEnTenantId)).run();
    }
  });
});
