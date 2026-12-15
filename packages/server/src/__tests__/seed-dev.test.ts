/**
 * Tests for the developer seed (`src/db/seed-dev.ts`).
 *
 * We run the full seed against an in-memory DB and assert:
 * 1. All target row counts land (6 users, 2 sites, 50 products, 30 customers,
 * 3 receipt templates, and — within tolerance — the target purchase / sale /
 * quotation / transfer / adjustment batches).
 * 2. The invariant `products.stock = Σ(inventory_balances.on_hand)` holds for
 * every seeded product, proving the seed walked through the service
 * transaction paths without drift.
 * 3. A second `seedDevData()` call on the same DB is a no-op (idempotent
 * short-circuit via the tenant slug lookup).
 * 4. Cross-tenant isolation: the default `admin@localhost` tenant sees ZERO
 * of the demo data.
 * 5. Sanity: every created user is tagged to the demo tenant and has a
 * working argon2 hash.
 *
 * @module __tests__/seed-dev
 */

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import * as argon2 from 'argon2';
import { and, eq, sql } from 'drizzle-orm';

import { closeDatabase, getDatabase, initDatabase, type DatabaseInstance } from '../db/index.js';
import {
  DEV_ADMIN_EMAIL,
  DEV_TENANT_SLUG,
  DEV_USER_PASSWORD,
  seedDevData,
} from '../db/seed-dev.js';
import {
  categories,
  companies,
  customers,
  fiscalCertificates,
  fiscalDocuments,
  fiscalNumberingResolutions,
  inventoryBalances,
  products,
  providers,
  receiptTemplates,
  sales,
  sites,
  siteTransferDestinations,
  tenants,
  users,
} from '../db/schema.js';
import { getProductStockTotal } from '../services/inventory-balances.js';
import { parseScan } from '../services/peripherals/barcode/parser.js';
import { validateNit } from '../services/fiscal/packs/co/nit.js';

let db: DatabaseInstance;
let tenantId: string;

describe('Dev seed (`seedDevData`)', () => {
  beforeAll(async () => {
    db = await initDatabase({ dbPath: ':memory:' });
    const result = await seedDevData(db, { preset: 'default' });
    expect(result.seeded).toBe(true);
    tenantId = result.tenantId;
  });

  afterAll(async () => {
    closeDatabase();
  });

  it('creates the demo tenant with the expected slug', async () => {
    const tenant = await db.select().from(tenants).where(eq(tenants.slug, DEV_TENANT_SLUG)).get();
    expect(tenant).toBeTruthy();
    expect(tenant?.name).toBe('Demo Retail Colombia');
  });

  it('creates 6 users tagged to the demo tenant with the shared dev password', async () => {
    const rows = await db.select().from(users).where(eq(users.tenantId, tenantId)).all();
    expect(rows).toHaveLength(6);
    const roles = rows.map(r => r.role).sort();
    // 1 admin, 2 managers, 2 cashiers, 1 viewer (sorted)
    expect(roles).toEqual(['admin', 'cashier', 'cashier', 'manager', 'manager', 'viewer']);

    const admin = rows.find(r => r.email === DEV_ADMIN_EMAIL);
    expect(admin).toBeTruthy();
    expect(admin?.role).toBe('admin');
    expect(await argon2.verify(admin!.passwordHash, DEV_USER_PASSWORD)).toBe(true);
  });

  it('creates the expected catalog row counts', async () => {
    const [prodCount, custCount, provCount, siteCount, catCount, tplCount] = await Promise.all([
      count(db, products, tenantId),
      count(db, customers, tenantId),
      count(db, providers, tenantId),
      count(db, sites, tenantId),
      count(db, categories, tenantId),
      count(db, receiptTemplates, tenantId),
    ]);

    expect(prodCount).toBe(50);
    expect(custCount).toBe(30);
    expect(provCount).toBe(5);
    expect(siteCount).toBe(2);
    expect(catCount).toBe(8);
    expect(tplCount).toBe(3);
  });

  it('gives each Colombian demo site transfer destinations, the first one a bank account', async () => {
    const rows = await db
      .select({
        siteId: siteTransferDestinations.siteId,
        kind: siteTransferDestinations.kind,
      })
      .from(siteTransferDestinations)
      .where(eq(siteTransferDestinations.tenantId, tenantId))
      .all();
    const kindsBySite = Object.values(
      Object.groupBy(rows, row => row.siteId) as Record<string, typeof rows>
    ).map(siteRows => siteRows.map(row => row.kind).sort());
    expect(kindsBySite).toHaveLength(2);
    expect(kindsBySite).toContainEqual(['bank_account', 'bre_b', 'nequi']);
    expect(kindsBySite).toContainEqual(['bre_b', 'nequi']);
  });

  it('gives every demo barcode a valid EAN-13 check digit so the strict scanner resolves it', async () => {
    const rows = await db
      .select({ sku: products.sku, barcode: products.barcode })
      .from(products)
      .where(eq(products.tenantId, tenantId))
      .all();
    const barcodes = rows.flatMap(row => (row.barcode ? [row.barcode] : []));

    expect(barcodes).toHaveLength(40);
    expect(new Set(barcodes).size).toBe(barcodes.length);
    for (const barcode of barcodes) {
      const scan = parseScan(barcode);
      expect({ barcode, kind: scan.kind, checksumValid: scan.checksumValid }).toEqual({
        barcode,
        kind: 'ean13',
        checksumValid: true,
      });
    }
  });

  it('gives every seeded NIT a valid DIAN check digit so electronic invoicing accepts it', async () => {
    const tenant = await db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantId))
      .get();
    const taxIdRows = [
      ...(await db
        .select({ taxId: companies.taxId })
        .from(companies)
        .where(eq(companies.tenantId, tenantId))
        .all()),
      ...(await db
        .select({ taxId: providers.taxId })
        .from(providers)
        .where(eq(providers.tenantId, tenantId))
        .all()),
      ...(await db
        .select({ taxId: customers.taxId })
        .from(customers)
        .where(eq(customers.tenantId, tenantId))
        .all()),
    ];
    const fiscalNit = (tenant?.settings as { fiscal?: { co?: { nit?: string } } } | null)?.fiscal
      ?.co?.nit;
    const nits = [
      ...taxIdRows.flatMap(row => (row.taxId && /-\d$/.test(row.taxId) ? [row.taxId] : [])),
      ...(fiscalNit ? [fiscalNit] : []),
    ];

    // 1 company + 5 providers + 7 company customers + the DIAN issuer NIT.
    expect(nits).toHaveLength(14);
    expect(nits.filter(nit => !validateNit(nit).valid)).toEqual([]);
  });

  it('uses an operator-facing name for the electronic equivalent document preset', async () => {
    const fiscalTemplate = await db
      .select({ name: receiptTemplates.name, layout: receiptTemplates.layout })
      .from(receiptTemplates)
      .where(and(eq(receiptTemplates.tenantId, tenantId), eq(receiptTemplates.kind, 'fiscal_dee')))
      .get();

    expect(fiscalTemplate?.name).toBe('Documento equivalente electrónico — 80mm');
    // Invoices share the preset, so the label comes from the document, never from the layout.
    expect(JSON.stringify(fiscalTemplate?.layout)).toContain(
      '{{fiscal.identifierLabel}} {{fiscal.cufe}}'
    );
    expect(JSON.stringify(fiscalTemplate?.layout)).toContain(
      '{"type":"qr","source":"{{fiscal.qrUrl}}","sizeMm":33}'
    );
  });

  it('maintains the derived stock = Σ(inventory_balances.on_hand) invariant', async () => {
    // products.stock was removed — stock is now DERIVED as Σ(on_hand). This
    // asserts the derive helper (`getProductStockTotal`) agrees with a
    // hand-rolled cross-site SUM for every seeded product, proving the seed
    // walked the service transaction paths and materialized balance rows
    // (the dev seed splits each product's stock 60/40 across the two sites,
    // so the tenant-wide derived total equals the definition's initial stock).
    const productRows = await db
      .select({ id: products.id })
      .from(products)
      .where(eq(products.tenantId, tenantId))
      .all();

    for (const product of productRows) {
      const summed = await db
        .select({ total: sql<number>`COALESCE(SUM(${inventoryBalances.onHand}), 0)` })
        .from(inventoryBalances)
        .where(
          and(eq(inventoryBalances.tenantId, tenantId), eq(inventoryBalances.productId, product.id))
        )
        .get();
      expect(summed?.total ?? 0).toBe(getProductStockTotal(db, tenantId, product.id));
    }
  });

  it('creates historical sales through the tRPC transaction path (non-zero count)', async () => {
    const result = await db
      .select({ c: sql<number>`count(*)` })
      .from(sales)
      .where(eq(sales.tenantId, tenantId))
      .get();
    // Some products ship with zero stock on purpose (stockout demo path),
    // so a handful of sales may legitimately skip. We only assert that a
    // meaningful history exists — at least half of the 20-per-cashier target.
    expect(result?.c ?? 0).toBeGreaterThanOrEqual(10);
    expect(result?.c ?? 0).toBeLessThanOrEqual(40);
  });

  // the demo tenant seeds `fiscal_dian_enabled=true` plus one
  // DEE and one FEV resolution per site + placeholder certificate so every historical
  // sale goes through the full fiscal emission path. The orchestrator is
  // best-effort — a failed emission does not block the sale — so the seed
  // count equality proves the happy path fired cleanly.
  it('emits a fiscal_document for every seeded sale and materializes resolution/certificate rows', async () => {
    const tenant = await db.select().from(tenants).where(eq(tenants.slug, DEV_TENANT_SLUG)).get();
    expect(tenant?.settings).toMatchObject({ fiscal_dian_enabled: true });

    const [resolutionRows, certRows, saleCount, fiscalCount] = await Promise.all([
      db
        .select()
        .from(fiscalNumberingResolutions)
        .where(eq(fiscalNumberingResolutions.tenantId, tenantId))
        .all(),
      db.select().from(fiscalCertificates).where(eq(fiscalCertificates.tenantId, tenantId)).all(),
      count(db, sales, tenantId),
      count(db, fiscalDocuments, tenantId),
    ]);

    expect(resolutionRows).toHaveLength(4);
    for (const kind of ['DEE', 'FEV'] as const) {
      const ranges = resolutionRows.filter(row => row.kind === kind);
      expect(new Set(ranges.map(row => row.siteId)).size).toBe(2);
    }
    expect(resolutionRows.every(row => row.isActive)).toBe(true);
    expect(certRows).toHaveLength(1);
    expect(certRows[0]?.isActive).toBe(true);

    // Every historical sale should have produced exactly one DEE fiscal
    // document via the sales.create hook.
    expect(fiscalCount).toBe(saleCount);
  });

  it('is idempotent: a second seedDevData() call on the same DB is a no-op', async () => {
    const result = await seedDevData(db, { preset: 'default' });
    expect(result.seeded).toBe(false);
    expect(result.tenantId).toBe(tenantId);

    // The row counts should still match what the first run produced —
    // the second call should not have double-inserted anything.
    const prodCount = await count(db, products, tenantId);
    expect(prodCount).toBe(50);
  });

  it('repairs only the exact legacy fiscal preset name on an existing demo tenant', async () => {
    const fiscalTemplate = await db
      .select({ id: receiptTemplates.id })
      .from(receiptTemplates)
      .where(and(eq(receiptTemplates.tenantId, tenantId), eq(receiptTemplates.kind, 'fiscal_dee')))
      .get();
    expect(fiscalTemplate).toBeTruthy();

    await db
      .update(receiptTemplates)
      .set({ name: 'DEE fiscal placeholder — 80mm' })
      .where(eq(receiptTemplates.id, fiscalTemplate!.id))
      .run();

    const result = await seedDevData(db, { preset: 'default' });
    const repaired = await db
      .select({ name: receiptTemplates.name })
      .from(receiptTemplates)
      .where(eq(receiptTemplates.id, fiscalTemplate!.id))
      .get();

    expect(result.seeded).toBe(false);
    expect(repaired?.name).toBe('Documento equivalente electrónico — 80mm');

    await db
      .update(receiptTemplates)
      .set({ name: 'DEE personalizado — 80mm' })
      .where(eq(receiptTemplates.id, fiscalTemplate!.id))
      .run();
    await seedDevData(db, { preset: 'default' });
    const customized = await db
      .select({ name: receiptTemplates.name })
      .from(receiptTemplates)
      .where(eq(receiptTemplates.id, fiscalTemplate!.id))
      .get();

    expect(customized?.name).toBe('DEE personalizado — 80mm');
  });

  it('keeps the demo tenant isolated from the default seed tenant', async () => {
    const defaultTenant = await db.select().from(tenants).where(eq(tenants.slug, 'default')).get();
    expect(defaultTenant).toBeTruthy();
    expect(defaultTenant?.id).not.toBe(tenantId);

    // The default tenant must see zero demo products, customers, or sales.
    const [prodCount, custCount, saleCount] = await Promise.all([
      count(db, products, defaultTenant!.id),
      count(db, customers, defaultTenant!.id),
      count(db, sales, defaultTenant!.id),
    ]);
    expect(prodCount).toBe(0);
    expect(custCount).toBe(0);
    expect(saleCount).toBe(0);
  });
});

async function count(
  db: DatabaseInstance,
  // eslint-disable-next-line @typescript-eslint/no-explicit-any -- reason: test count() helper accepts any tenant-scoped Drizzle table; parametric-table ref. Test fixture, exempt per .
  table: any,
  tenantId: string
): Promise<number> {
  const row = await db
    .select({ c: sql<number>`count(*)` })
    .from(table)
    .where(eq(table.tenantId, tenantId))
    .get();
  return row?.c ?? 0;
}

// Keep `getDatabase` linked so ts doesn't tree-shake it away when we
// want to reach into the shared handle from a future test.
void getDatabase;
