/**
 * Fiscal orchestrator (`enqueueFiscalEmission` + worker + intents) integration tests.
 *
 * Runs HTTP-less against the in-memory sqlite DB seeded by `createServer`.
 * Uses `ColombiaMockAdapter` directly so the CUDE stays deterministic and we
 * can assert byte-for-byte equality with `computeCude`.
 *
 * Coverage:
 * - Feature flag off → returns null, no fiscal document row inserted.
 * - Happy path → CUDE matches pure `computeCude` with the tenant NIT and
 * software PIN; buyer + line snapshots
 * land on the fiscal_documents / fiscal_document_items rows.
 * - Consumidor final (customerId null) → buyer defaults to DIAN constants
 * (222222222222, '13', 'Consumidor final') without touching customers.
 * - Buyer snapshot immutability: mutating `customers.name` post-emission
 * leaves `fiscal_documents.buyer_name` unchanged.
 * - Line snapshot immutability: mutating `products.name` post-emission
 * leaves `fiscal_document_items.product_name` unchanged.
 * - Idempotency: calling emit twice with the same
 * (tenantId, source, sourceId, kind) returns the first row (no dup).
 * - Cross-tenant isolation: tenant B cannot see tenant A's documents.
 * - Resolution consecutive advancement after each emission.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { and, eq, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  cashSessions,
  companies,
  customers,
  fiscalDocumentItems,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  fiscalOutbox,
  identificationTypes,
  products,
  saleItems,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import { computeCude } from '../services/fiscal/cude.js';
import { splitIssueTimestamp } from '../services/fiscal/orchestrator/helpers.js';
import { CONSUMIDOR_FINAL } from '../services/fiscal/cufe.js';
import { ColombiaMockAdapter } from '../services/fiscal/packs/co/mock-adapter.js';
import type { FiscalAdapter } from '../services/fiscal/adapter.js';
import { createFiscalWorker } from '../services/fiscal/fiscal-worker.js';
import { advanceFiscalConsecutive } from '../services/fiscal/numbering/select.js';
import {
  enqueueFiscalEmission,
  insertFiscalIntentInTransaction,
  materializeFiscalEmissionIntent,
  prepareSaleFiscalIntent,
} from '../services/fiscal/orchestrator.js';
import { ServerErrorWithCode } from '../lib/errorCodes.js';

let server: PuntovivoServer;

interface TenantHarness {
  tenantId: string;
  userId: string;
  companyId: string;
  siteId: string;
  cashSessionId: string;
  productId: string;
  customerId: string;
  resolutionId: string;
}

const CO_FISCAL = { nit: '900373115-3', softwareId: 'sw-test', softwarePin: '12301' };

async function seedFiscalTenant(slugSuffix: string, enableFlag: boolean): Promise<TenantHarness> {
  const db = getDatabase();
  const now = new Date().toISOString();
  const tenantId = `tenant-${slugSuffix}`;
  const userId = `user-${slugSuffix}`;
  const companyId = `company-${slugSuffix}`;
  const siteId = `site-${slugSuffix}`;
  const cashSessionId = `cash-${slugSuffix}`;
  const productId = `product-${slugSuffix}`;
  const customerId = `customer-${slugSuffix}`;
  const resolutionId = `res-${slugSuffix}`;

  await db.insert(tenants).values({
    id: tenantId,
    name: `Fiscal Tenant ${slugSuffix}`,
    slug: `fiscal-${slugSuffix}`,
    settings: enableFlag ? { fiscal_dian_enabled: true, fiscal: { co: CO_FISCAL } } : {},
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(tenantLocaleSettings).values({
    tenantId,
    countryCode: 'CO',
    updatedAt: now,
  });

  await db.insert(users).values({
    id: userId,
    tenantId,
    email: `admin-${slugSuffix}@example.com`,
    name: `Admin ${slugSuffix}`,
    passwordHash: 'x',
    sessionVersion: 1,
    role: 'admin',
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(companies).values({
    id: companyId,
    tenantId,
    name: `Company ${slugSuffix}`,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(sites).values({
    id: siteId,
    tenantId,
    companyId,
    name: `Site ${slugSuffix}`,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(cashSessions).values({
    id: cashSessionId,
    tenantId,
    siteId,
    cashierId: userId,
    registerName: `register-${slugSuffix}`,
    openingFloat: 0,
    openingCountDenominations: [],
    expectedBalance: 0,
    status: 'open',
    openedAt: now,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(products).values({
    id: productId,
    tenantId,
    name: `Product ${slugSuffix}`,
    sku: `SKU-${slugSuffix}`,
    price: 100,
    price2: 100,
    price3: 100,
    cost: 50,
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate: 19,
    initialCost: 50,
    stock: 100,
    minStock: 0,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(customers).values({
    id: customerId,
    tenantId,
    name: `Customer ${slugSuffix}`,
    taxId: '800123456',
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(fiscalNumberingResolutions).values({
    id: resolutionId,
    tenantId,
    siteId,
    kind: 'DEE',
    resolutionNumber: '18760000001',
    prefix: `PFX${slugSuffix.slice(0, 3).toUpperCase()}`,
    fromNumber: 1,
    toNumber: 10000,
    currentNumber: 0,
    technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
    // A real DIAN resolution is valid for months. The fixture used to set
    // validFrom and validUntil both to `now`, a zero-width window that no
    // resolution has, and nothing noticed because nothing checked.
    validFrom: new Date(Date.parse(now) - 86_400_000).toISOString(),
    validUntil: new Date(Date.parse(now) + 365 * 86_400_000).toISOString(),
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  return {
    tenantId,
    userId,
    companyId,
    siteId,
    cashSessionId,
    productId,
    customerId,
    resolutionId,
  };
}

async function seedCompletedSale(opts: {
  harness: TenantHarness;
  saleNumber: string;
  customerId: string | null;
  subtotal?: number;
  taxAmount?: number;
  total?: number;
  taxKind?: 'iva' | 'inc';
  itemUnitPrice?: number;
  itemQuantity?: number;
  itemDiscount?: number;
}): Promise<string> {
  const db = getDatabase();
  const now = new Date().toISOString();
  const saleId = nanoid();
  const subtotal = opts.subtotal ?? 100;
  const taxAmount = opts.taxAmount ?? 19;
  const total = opts.total ?? 119;

  await db.insert(sales).values({
    id: saleId,
    tenantId: opts.harness.tenantId,
    saleNumber: opts.saleNumber,
    customerId: opts.customerId,
    subtotal,
    taxAmount,
    discountAmount: 0,
    total,
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    status: 'completed',
    cashSessionId: opts.harness.cashSessionId,
    createdBy: opts.harness.userId,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(saleItems).values({
    id: nanoid(),
    saleId,
    productId: opts.harness.productId,
    // A sale written by the app always freezes these (runFreshSale copies the
    // resolved catalog labels onto the line). The fixture used to omit them
    // and lean on the emitter's live-catalog fallback, which is exactly the
    // fabrication that fallback was removed for.
    productNameSnapshot: 'Product as sold',
    productSkuSnapshot: 'SKU-AS-SOLD',
    quantity: opts.itemQuantity ?? 1,
    unitPrice: opts.itemUnitPrice ?? subtotal,
    unitEquivalence: 1,
    discount: opts.itemDiscount ?? 0,
    taxRate: 19,
    taxKind: opts.taxKind ?? 'iva',
    taxAmount,
    costAtSale: 50,
    total,
  });

  return saleId;
}

async function seedSecondSiteResolution(
  harness: TenantHarness,
  suffix: string
): Promise<TenantHarness> {
  const db = getDatabase();
  const now = new Date().toISOString();
  const siteId = `site-${suffix}`;
  const cashSessionId = `cash-${suffix}`;
  const resolutionId = `res-${suffix}`;

  await db.insert(sites).values({
    id: siteId,
    tenantId: harness.tenantId,
    companyId: harness.companyId,
    name: `Site ${suffix}`,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(cashSessions).values({
    id: cashSessionId,
    tenantId: harness.tenantId,
    siteId,
    cashierId: harness.userId,
    registerName: `register-${suffix}`,
    openingFloat: 0,
    openingCountDenominations: [],
    expectedBalance: 0,
    status: 'open',
    openedAt: now,
    createdAt: now,
    updatedAt: now,
  });

  await db.insert(fiscalNumberingResolutions).values({
    id: resolutionId,
    tenantId: harness.tenantId,
    siteId,
    kind: 'DEE',
    resolutionNumber: '18760000002',
    prefix: `S${suffix.slice(0, 3).toUpperCase()}`,
    fromNumber: 1,
    toNumber: 10000,
    currentNumber: 41,
    technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
    validFrom: new Date(Date.parse(now) - 86_400_000).toISOString(),
    validUntil: new Date(Date.parse(now) + 365 * 86_400_000).toISOString(),
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });

  return {
    ...harness,
    siteId,
    cashSessionId,
    resolutionId,
  };
}

describe('fiscal orchestrator emission', () => {
  let harness: TenantHarness;
  let adapter: ColombiaMockAdapter;
  const silentLog = {
    debug: () => undefined,
    info: () => undefined,
    warn: () => undefined,
    error: () => undefined,
  };

  async function emitViaOutbox(opts: {
    tenantId: string;
    userId: string;
    source: 'sale' | 'void' | 'return';
    sourceId: string;
    saleId: string;
    kind: 'DEE' | 'FEV' | 'NC' | 'ND';
    adapter?: FiscalAdapter;
  }) {
    const db = getDatabase();
    const queued = await enqueueFiscalEmission({
      db,
      tenantId: opts.tenantId,
      userId: opts.userId,
      source: opts.source,
      sourceId: opts.sourceId,
      saleId: opts.saleId,
      kind: opts.kind,
      log: silentLog,
    });
    if (!queued) return null;
    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => opts.adapter ?? adapter,
    });
    await worker.tickOnce(opts.tenantId);
    const stored = await db
      .select({
        id: fiscalDocuments.id,
        cufe: fiscalDocuments.cufe,
        documentNumber: fiscalDocuments.documentNumber,
        status: fiscalDocuments.status,
      })
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, queued.id))
      .get();
    return stored ?? queued;
  }

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    harness = await seedFiscalTenant('a', /* enableFlag */ true);
    adapter = new ColombiaMockAdapter();
  });

  afterAll(async () => {
    await server.close();
  });

  beforeEach(async () => {
    const db = getDatabase();
    // Reset fiscal state between tests so (tenant, documentNumber) and
    // (source, sourceId, kind) are not polluted across cases.
    await db.delete(fiscalOutbox);
    await db.delete(fiscalEmissionIntents);
    await db.delete(fiscalDocumentItems);
    await db.delete(fiscalDocuments);
    await db
      .update(fiscalNumberingResolutions)
      .set({ currentNumber: 0 })
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId));
  });

  it('returns null and inserts no row when fiscal_dian_enabled is false', async () => {
    const db = getDatabase();
    // Flip the flag off for this single assertion then restore.
    await db.update(tenants).set({ settings: {} }).where(eq(tenants.id, harness.tenantId));

    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'DISABLED-0001',
      customerId: harness.customerId,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });

    expect(result).toBeNull();
    const rows = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.tenantId, harness.tenantId))
      .all();
    expect(rows).toHaveLength(0);

    // Restore the flag for the rest of the suite.
    await db
      .update(tenants)
      .set({ settings: { fiscal_dian_enabled: true, fiscal: { co: CO_FISCAL } } })
      .where(eq(tenants.id, harness.tenantId));
  });

  it('skips emission (no row) for an unsupported country, sale stays non-fatal', async () => {
    const db = getDatabase();
    // Move the tenant to a country with no fiscal pack; keep DIAN enabled.
    // the registry no longer falls back to a Colombia-shaped
    // document; the orchestrator must skip emission cleanly so the sale
    // still completes.
    await db
      .update(tenantLocaleSettings)
      .set({ countryCode: 'US' })
      .where(eq(tenantLocaleSettings.tenantId, harness.tenantId));

    try {
      const saleId = await seedCompletedSale({
        harness,
        saleNumber: 'UNSUPPORTED-0001',
        customerId: harness.customerId,
      });

      const result = await enqueueFiscalEmission({
        db,
        tenantId: harness.tenantId,
        userId: harness.userId,
        source: 'sale',
        sourceId: saleId,
        saleId,
        kind: 'DEE',
      });

      expect(result).toBeNull();
      const rows = await db
        .select()
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.tenantId, harness.tenantId))
        .all();
      expect(rows).toHaveLength(0);
    } finally {
      // Restore CO for the rest of the suite even if an assertion fails.
      await db
        .update(tenantLocaleSettings)
        .set({ countryCode: 'CO' })
        .where(eq(tenantLocaleSettings.tenantId, harness.tenantId));
    }
  });

  it('freezes only the fiscal branch into the outbox payload, never secrets', async () => {
    const db = getDatabase();
    const fullSettings = {
      fiscal_dian_enabled: true,
      fiscal: { co: CO_FISCAL, mx: { rfc: 'AAA010101AAA' } },
      payments: { wompi: { credentials: { privateKey: 'prv_test_must_not_freeze' } } },
      modules: { copilot: true },
    };
    await db
      .update(tenants)
      .set({ settings: fullSettings })
      .where(eq(tenants.id, harness.tenantId));
    try {
      const saleId = await seedCompletedSale({
        harness,
        saleNumber: 'FREEZE-0001',
        customerId: harness.customerId,
      });
      await enqueueFiscalEmission({
        db,
        tenantId: harness.tenantId,
        userId: harness.userId,
        source: 'sale',
        sourceId: saleId,
        saleId,
        kind: 'DEE',
        log: {
          debug: () => undefined,
          info: () => undefined,
          warn: () => undefined,
          error: () => undefined,
        },
      });
      const doc = await db
        .select({ id: fiscalDocuments.id })
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.sourceId, saleId))
        .get();
      const outbox = await db
        .select({ payload: fiscalOutbox.payload })
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.fiscalDocumentId, doc!.id))
        .get();
      const frozen = (outbox!.payload as { adapterInput: { tenantSettings: unknown } }).adapterInput
        .tenantSettings;
      expect(frozen).toEqual({
        fiscal_dian_enabled: true,
        fiscal: { co: { nit: CO_FISCAL.nit, softwareId: CO_FISCAL.softwareId } },
      });
    } finally {
      await db
        .update(tenants)
        .set({ settings: { fiscal_dian_enabled: true, fiscal: { co: CO_FISCAL } } })
        .where(eq(tenants.id, harness.tenantId));
    }
  });

  it('warns when the pack configuration makes enqueue skip the obligation', async () => {
    const db = getDatabase();
    await db
      .update(tenants)
      .set({ settings: { fiscal_dian_enabled: true, fiscal: { co: { nit: CO_FISCAL.nit } } } })
      .where(eq(tenants.id, harness.tenantId));
    const warn = vi.fn();
    try {
      const saleId = await seedCompletedSale({
        harness,
        saleNumber: 'SKIP-0001',
        customerId: harness.customerId,
      });
      const result = await enqueueFiscalEmission({
        db,
        tenantId: harness.tenantId,
        userId: harness.userId,
        source: 'sale',
        sourceId: saleId,
        saleId,
        kind: 'DEE',
        log: { debug: () => undefined, info: () => undefined, warn, error: () => undefined },
      });
      expect(result).toBeNull();
      expect(warn).toHaveBeenCalledWith(
        expect.objectContaining({
          issues: [expect.objectContaining({ code: 'MISSING_SOFTWARE' })],
        }),
        'fiscal pack validateConfig rejected; skipping enqueue'
      );
    } finally {
      await db
        .update(tenants)
        .set({ settings: { fiscal_dian_enabled: true, fiscal: { co: CO_FISCAL } } })
        .where(eq(tenants.id, harness.tenantId));
    }
  });

  it('rejects a stale tax header before inserting a document or advancing numbering', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'TAX-MISMATCH-0001',
      customerId: harness.customerId,
      taxAmount: 18,
      total: 118,
    });
    // The frozen line still carries 19 while the header was deliberately
    // corrupted to 18 by the fixture above.
    await db.update(saleItems).set({ taxAmount: 19 }).where(eq(saleItems.saleId, saleId));

    try {
      await enqueueFiscalEmission({
        db,
        tenantId: harness.tenantId,
        userId: harness.userId,
        source: 'sale',
        sourceId: saleId,
        saleId,
        kind: 'DEE',
        log: silentLog,
      });
      throw new Error('Expected queued fiscal tax parity to fail');
    } catch (error) {
      expect((error as { cause?: unknown }).cause).toBeInstanceOf(ServerErrorWithCode);
      expect((error as { cause: ServerErrorWithCode }).cause.errorCode).toBe(
        'FISCAL_TAX_TOTAL_MISMATCH'
      );
    }

    expect(
      await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.sourceId, saleId)).all()
    ).toHaveLength(0);
    expect(
      await db
        .select({ currentNumber: fiscalNumberingResolutions.currentNumber })
        .from(fiscalNumberingResolutions)
        .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
        .get()
    ).toEqual({ currentNumber: 0 });
  });

  it('emits a fiscal_document with a deterministic CUDE matching computeCude', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'HAPPY-0001',
      customerId: harness.customerId,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });

    expect(result).not.toBeNull();
    expect(result?.cufe).toMatch(/^[0-9a-f]{96}$/);
    expect(result?.status).toBe('sent');
    expect(result?.documentNumber).toBe('PFXA1');

    const stored = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, result!.id))
      .get();
    expect(stored).toBeTruthy();
    expect(stored!.tenantId).toBe(harness.tenantId);
    expect(stored!.source).toBe('sale');
    expect(stored!.sourceId).toBe(saleId);
    expect(stored!.kind).toBe('DEE');
    expect(stored!.consecutive).toBe(1);
    expect(stored!.status).toBe('sent');
    expect(stored!.providerId).toBe('mock-co');
    expect(stored!.customerId).toBe(harness.customerId);
    expect(stored!.buyerName).toBe(`Customer a`);
    expect(stored!.buyerTaxId).toBe('800123456');
    expect(stored!.subtotal).toBeCloseTo(100);
    expect(stored!.taxAmount).toBeCloseTo(19);
    expect(stored!.totalAmount).toBeCloseTo(119);
    expect(stored!.currencyCode).toBeDefined();

    // Line snapshot is materialized with product name + sku at emission.
    const items = await db
      .select()
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, result!.id))
      .all();
    expect(items).toHaveLength(1);
    expect(items[0]?.productName).toBe('Product as sold');
    expect(items[0]?.productSku).toBe('SKU-AS-SOLD');
    expect(items[0]?.quantity).toBe(1);
    expect(items[0]?.lineTotal).toBeCloseTo(119);
    expect(items[0]?.taxCategoryCode).toBe('01');

    // Resolution consecutive advanced.
    const refreshed = await db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get();
    expect(refreshed?.currentNumber).toBe(1);

    // CUDE equals the pure helper for the same inputs. We re-derive it
    // from the stored snapshot so we don't rebuild the adapter input
    // lookup logic here.
    const expectedCufe = computeCude({
      documentNumber: stored!.documentNumber,
      ...splitIssueTimestamp(new Date(stored!.emittedAt), 'America/Bogota'),
      subtotal: stored!.subtotal,
      ivaAmount: stored!.taxAmount,
      incAmount: 0,
      icaAmount: 0,
      totalAmount: stored!.totalAmount,
      issuerNit: '900373115',
      buyerIdNumber: stored!.buyerTaxId,
      softwarePin: CO_FISCAL.softwarePin,
      environment: '2',
    });
    expect(stored!.cufe).toBe(expectedCufe);
  });

  it('stores the same instant the document code hashes when the provider is slow', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'SLOW-0001',
      customerId: harness.customerId,
    });
    let sentTime = '';
    const slow: typeof adapter = Object.create(adapter, {
      issue: {
        value: async (input: Parameters<typeof adapter.issue>[0]) => {
          sentTime = input.issueTime;
          await new Promise(resolve => setTimeout(resolve, 1_100));
          return adapter.issue(input);
        },
      },
    });
    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
      adapter: slow,
    });
    const stored = db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, result!.id))
      .get()!;
    expect(splitIssueTimestamp(new Date(stored.emittedAt), 'America/Bogota').issueTime).toBe(
      sentTime
    );
  });

  it('classifies an INC sale as category 04 and hashes the tax into the CUDE incAmount slot', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'INC-0001',
      customerId: harness.customerId,
      taxKind: 'inc',
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });
    expect(result?.status).toBe('sent');

    const items = await db
      .select()
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, result!.id))
      .all();
    expect(items).toHaveLength(1);
    expect(items[0]?.taxCategoryCode).toBe('04');

    const stored = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, result!.id))
      .get();

    // The end-to-end CUDE must carry the tax in the INC bucket ('04')
    // with the IVA slot at zero - swapping the buckets in tax-lines.ts
    // would produce a different hash and fail here.
    const expectedCufe = computeCude({
      documentNumber: stored!.documentNumber,
      ...splitIssueTimestamp(new Date(stored!.emittedAt), 'America/Bogota'),
      subtotal: stored!.subtotal,
      ivaAmount: 0,
      incAmount: stored!.taxAmount,
      icaAmount: 0,
      totalAmount: stored!.totalAmount,
      issuerNit: '900373115',
      buyerIdNumber: stored!.buyerTaxId,
      softwarePin: CO_FISCAL.softwarePin,
      environment: '2',
    });
    expect(stored!.cufe).toBe(expectedCufe);

    const wrongBucketCufe = computeCude({
      documentNumber: stored!.documentNumber,
      ...splitIssueTimestamp(new Date(stored!.emittedAt), 'America/Bogota'),
      subtotal: stored!.subtotal,
      ivaAmount: stored!.taxAmount,
      incAmount: 0,
      icaAmount: 0,
      totalAmount: stored!.totalAmount,
      issuerNit: '900373115',
      buyerIdNumber: stored!.buyerTaxId,
      softwarePin: CO_FISCAL.softwarePin,
      environment: '2',
    });
    expect(stored!.cufe).not.toBe(wrongBucketCufe);
  });

  it('rounds the frozen line discount to two decimals so the item CHECK cannot abort emission', async () => {
    const db = getDatabase();
    // 10.99 x 3 at 7% -> raw 2.3079: without rounding the 2-decimal CHECK
    // on fiscal_document_items rejects the insert INSIDE the write tx and
    // the sale commits silently un-invoiced.
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'DISC-0001',
      customerId: harness.customerId,
      itemUnitPrice: 10.99,
      itemQuantity: 3,
      itemDiscount: 7,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });
    expect(result?.status).toBe('sent');

    const items = await db
      .select()
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, result!.id))
      .all();
    expect(items).toHaveLength(1);
    expect(items[0]?.discountAmount).toBe(2.31);
  });

  it('falls back to consumidor final constants when customerId is null', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'FINAL-0001',
      customerId: null,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });

    expect(result).not.toBeNull();
    const stored = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, result!.id))
      .get();
    expect(stored?.customerId).toBeNull();
    expect(stored?.buyerTaxId).toBe(CONSUMIDOR_FINAL.taxId);
    expect(stored?.buyerTaxIdTypeCode).toBe('13');
    expect(stored?.buyerName).toBe(CONSUMIDOR_FINAL.name);
    expect(stored?.buyerEmail).toBeNull();
  });

  it.each([
    ['has no taxId', null],
    ['is saved with the consumidor final id', '222222222222'],
  ])('stamps type 13 when a NIT customer %s', async (_label, customerTaxId) => {
    const db = getDatabase();
    const now = new Date().toISOString();
    await db
      .insert(identificationTypes)
      .values({
        id: 'id-type-nit-cf',
        tenantId: harness.tenantId,
        name: 'NIT',
        code: 'NIT',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .onConflictDoNothing();
    await db.insert(customers).values({
      id: `customer-cf-nit-${customerTaxId ?? 'none'}`,
      tenantId: harness.tenantId,
      name: 'Cliente Sin Documento',
      taxId: customerTaxId,
      identificationTypeId: 'id-type-nit-cf',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: `SALE-CF-NIT-${customerTaxId ?? 'none'}`,
      customerId: `customer-cf-nit-${customerTaxId ?? 'none'}`,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });

    const stored = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, result!.id))
      .get();
    expect(stored?.buyerTaxId).toBe(CONSUMIDOR_FINAL.taxId);
    expect(stored?.buyerTaxIdTypeCode).toBe('13');
  });

  it('uses the numbering resolution that belongs to the sale site', async () => {
    const db = getDatabase();
    const secondSiteHarness = await seedSecondSiteResolution(harness, 'site-b');
    const saleId = await seedCompletedSale({
      harness: secondSiteHarness,
      saleNumber: 'SITE-B-0001',
      customerId: harness.customerId,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });

    expect(result).not.toBeNull();
    expect(result?.documentNumber).toBe('SSIT42');

    const primaryResolution = await db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get();
    const secondSiteResolution = await db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, secondSiteHarness.resolutionId))
      .get();

    expect(primaryResolution?.currentNumber).toBe(0);
    expect(secondSiteResolution?.currentNumber).toBe(42);
  });

  it('freezes buyer snapshot: mutating customers.name after emission leaves fiscal_documents.buyer_name unchanged', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'FROZEN-0001',
      customerId: harness.customerId,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });
    expect(result).not.toBeNull();

    // Mutate the source customer row AFTER emission.
    await db
      .update(customers)
      .set({ name: 'Customer Renamed', taxId: '999999999' })
      .where(eq(customers.id, harness.customerId));

    const stored = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, result!.id))
      .get();
    // Snapshot is frozen — the fiscal document reflects the ORIGINAL name.
    expect(stored?.buyerName).toBe('Customer a');
    expect(stored?.buyerTaxId).toBe('800123456');

    // Reset the customer for later tests.
    await db
      .update(customers)
      .set({ name: 'Customer a', taxId: '800123456' })
      .where(eq(customers.id, harness.customerId));
  });

  it('freezes line snapshot: mutating products.name after emission leaves fiscal_document_items.product_name unchanged', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'LINE-0001',
      customerId: harness.customerId,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });
    expect(result).not.toBeNull();

    await db
      .update(products)
      .set({ name: 'Product Renamed', sku: 'SKU-RENAMED' })
      .where(eq(products.id, harness.productId));

    const items = await db
      .select()
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, result!.id))
      .all();
    // The SALE-time labels, not the catalog's. This assertion used to read
    // 'Product a' -- the live catalog name at emission -- which passed only
    // because the emitter fell back to the catalog when the line carried no
    // snapshot. Now the line carries one, so the document proves the stronger
    // thing: a rename before OR after emission cannot reach the document.
    expect(items[0]?.productName).toBe('Product as sold');
    expect(items[0]?.productSku).toBe('SKU-AS-SOLD');

    await db
      .update(products)
      .set({ name: 'Product a', sku: 'SKU-a' })
      .where(eq(products.id, harness.productId));
  });

  it('is idempotent by (tenantId, source, sourceId, kind)', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'IDEMP-0001',
      customerId: harness.customerId,
    });

    const first = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });
    const second = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });

    expect(first?.id).toBe(second?.id);
    expect(first?.cufe).toBe(second?.cufe);

    const rows = await db
      .select()
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.tenantId, harness.tenantId),
          eq(fiscalDocuments.sourceId, saleId),
          eq(fiscalDocuments.kind, 'DEE')
        )
      )
      .all();
    expect(rows).toHaveLength(1);

    const refreshed = await db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get();
    // The second call should NOT advance the consecutive.
    expect(refreshed?.currentNumber).toBe(1);
  });

  it('rolls back the fiscal header and line snapshots when persistence fails mid-write', async () => {
    const db = getDatabase();
    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'ROLLBACK-0001',
      customerId: harness.customerId,
    });
    await db.insert(saleItems).values({
      id: nanoid(),
      saleId,
      productId: harness.productId,
      productNameSnapshot: 'Product as sold',
      productSkuSnapshot: 'SKU-AS-SOLD',
      quantity: 1,
      unitPrice: 100,
      unitEquivalence: 1,
      discount: 0,
      taxRate: 19,
      taxAmount: 19,
      costAtSale: 50,
      total: 119,
    });
    await db
      .update(sales)
      .set({ subtotal: 200, taxAmount: 38, total: 238 })
      .where(eq(sales.id, saleId));

    await db.run(
      sql.raw(`
      CREATE TRIGGER fail_second_fiscal_item
      BEFORE INSERT ON fiscal_document_items
      WHEN NEW.line_number = 2
      BEGIN
        SELECT RAISE(ABORT, 'forced fiscal item failure');
      END
    `)
    );

    try {
      await expect(
        enqueueFiscalEmission({
          db,
          tenantId: harness.tenantId,
          userId: harness.userId,
          source: 'sale',
          sourceId: saleId,
          saleId,
          kind: 'DEE',
          log: silentLog,
        })
      ).rejects.toThrow(/forced fiscal item failure/);
    } finally {
      await db.run(sql.raw('DROP TRIGGER IF EXISTS fail_second_fiscal_item'));
    }

    const docs = await db
      .select()
      .from(fiscalDocuments)
      .where(
        and(eq(fiscalDocuments.tenantId, harness.tenantId), eq(fiscalDocuments.sourceId, saleId))
      )
      .all();
    expect(docs).toHaveLength(0);

    const items = await db.select().from(fiscalDocumentItems).all();
    expect(items).toHaveLength(0);

    const resolution = await db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get();
    expect(resolution?.currentNumber).toBe(0);
  });

  it('isolates fiscal documents across tenants', async () => {
    const db = getDatabase();
    const harnessB = await seedFiscalTenant('b', /* enableFlag */ true);

    const saleA = await seedCompletedSale({
      harness,
      saleNumber: 'TENANT-A-0001',
      customerId: harness.customerId,
    });
    const saleB = await seedCompletedSale({
      harness: harnessB,
      saleNumber: 'TENANT-B-0001',
      customerId: harnessB.customerId,
    });

    const resA = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleA,
      saleId: saleA,
      kind: 'DEE',
    });
    const resB = await emitViaOutbox({
      tenantId: harnessB.tenantId,
      userId: harnessB.userId,
      source: 'sale',
      sourceId: saleB,
      saleId: saleB,
      kind: 'DEE',
    });

    expect(resA?.cufe).not.toBe(resB?.cufe);

    const tenantARows = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.tenantId, harness.tenantId))
      .all();
    const tenantBRows = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.tenantId, harnessB.tenantId))
      .all();
    expect(tenantARows).toHaveLength(1);
    expect(tenantBRows).toHaveLength(1);
    expect(tenantARows[0]?.id).toBe(resA?.id);
    expect(tenantBRows[0]?.id).toBe(resB?.id);
  });

  it('skips emission when no active resolution is configured for the tenant', async () => {
    const db = getDatabase();
    // Disable the only resolution.
    await db
      .update(fiscalNumberingResolutions)
      .set({ isActive: false, status: 'retired' })
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId));

    const saleId = await seedCompletedSale({
      harness,
      saleNumber: 'NORES-0001',
      customerId: harness.customerId,
    });

    const result = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
    });
    expect(result).toBeNull();

    // Restore.
    await db
      .update(fiscalNumberingResolutions)
      .set({ isActive: true, status: 'active' })
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId));
  });

  it('advanceFiscalConsecutive enforces CAS and tenant/site/kind scope', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const first = db.transaction(
      tx =>
        advanceFiscalConsecutive(tx, {
          resolution: { id: harness.resolutionId, currentNumber: 0, toNumber: 1000 },
          consecutive: 1,
          tenantId: harness.tenantId,
          siteId: harness.siteId,
          kind: 'DEE',
          now,
        }),
      { behavior: 'immediate' }
    );
    expect(first).toEqual({ consecutive: 1 });

    // Stale currentNumber fails with FISCAL_SEQUENTIAL_NOT_ADVANCED.
    expect(() =>
      db.transaction(
        tx =>
          advanceFiscalConsecutive(tx, {
            resolution: { id: harness.resolutionId, currentNumber: 0, toNumber: 1000 },
            consecutive: 1,
            tenantId: harness.tenantId,
            siteId: harness.siteId,
            kind: 'DEE',
            now,
          }),
        { behavior: 'immediate' }
      )
    ).toThrow(
      expect.objectContaining({
        cause: expect.objectContaining({ errorCode: 'FISCAL_SEQUENTIAL_NOT_ADVANCED' }),
      })
    );

    // Mismatched siteId/kind fails even with the latest currentNumber.
    expect(() =>
      db.transaction(
        tx =>
          advanceFiscalConsecutive(tx, {
            resolution: { id: harness.resolutionId, currentNumber: 1, toNumber: 1000 },
            consecutive: 2,
            tenantId: harness.tenantId,
            siteId: 'other-site',
            kind: 'DEE',
            now,
          }),
        { behavior: 'immediate' }
      )
    ).toThrow(
      expect.objectContaining({
        cause: expect.objectContaining({ errorCode: 'FISCAL_SEQUENTIAL_NOT_ADVANCED' }),
      })
    );
  });

  it('advanceFiscalConsecutive refuses a consecutive outside the unissued part of the range', async () => {
    const db = getDatabase();
    const range = db
      .select()
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get()!;
    for (const consecutive of [range.currentNumber, range.toNumber + 1]) {
      expect(() =>
        db.transaction(
          tx =>
            advanceFiscalConsecutive(tx, {
              resolution: range,
              consecutive,
              tenantId: harness.tenantId,
              siteId: harness.siteId,
              kind: 'DEE',
              now: new Date().toISOString(),
            }),
          { behavior: 'immediate' }
        )
      ).toThrow(
        expect.objectContaining({
          cause: expect.objectContaining({ errorCode: 'FISCAL_SEQUENTIAL_NOT_ADVANCED' }),
        })
      );
    }
    expect(
      db
        .select({ currentNumber: fiscalNumberingResolutions.currentNumber })
        .from(fiscalNumberingResolutions)
        .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
        .get()?.currentNumber
    ).toBe(range.currentNumber);
  });

  it('produces identical CO numbering format across enqueue and durable intent paths', async () => {
    const db = getDatabase();
    const saleEnqueue = await seedCompletedSale({
      harness,
      saleNumber: 'PARITY-ENQ-0001',
      customerId: harness.customerId,
    });
    const saleIntent = await seedCompletedSale({
      harness,
      saleNumber: 'PARITY-INT-0001',
      customerId: harness.customerId,
    });

    const fromEnqueue = await emitViaOutbox({
      tenantId: harness.tenantId,
      userId: harness.userId,
      source: 'sale',
      sourceId: saleEnqueue,
      saleId: saleEnqueue,
      kind: 'DEE',
    });
    expect(fromEnqueue?.documentNumber).toBe('PFXA1');

    const prepared = await prepareSaleFiscalIntent({
      db,
      tenantId: harness.tenantId,
      userId: harness.userId,
      saleId: saleIntent,
      siteId: harness.siteId,
      customerId: harness.customerId,
      paymentMethod: 'cash',
      amounts: {
        subtotal: 100,
        taxAmount: 19,
        discountAmount: 0,
        total: 119,
      },
      lines: [
        {
          lineNumber: 1,
          productId: harness.productId,
          productName: 'Product as sold',
          productSku: 'SKU-AS-SOLD',
          quantity: 1,
          unitPrice: 100,
          discountAmount: 0,
          taxRate: 19,
          taxKind: 'iva',
          taxAmount: 19,
          lineTotal: 119,
          unitStandardCode: null,
        },
      ],
      completedAt: new Date().toISOString(),
      log: silentLog,
      kind: 'DEE',
    });
    expect(prepared).not.toBeNull();
    expect(prepared?.status, JSON.stringify(prepared?.lastError)).toBe('queued');
    db.transaction(tx => insertFiscalIntentInTransaction(tx, prepared!), { behavior: 'immediate' });
    const materialized = await materializeFiscalEmissionIntent({
      db,
      tenantId: harness.tenantId,
      intentId: prepared!.id,
      log: silentLog,
    });
    expect(materialized).toMatchObject({ documentNumber: 'PFXA2', status: 'pending' });
    const worker = createFiscalWorker({ db, resolveAdapter: () => adapter });
    await worker.tickOnce(harness.tenantId);

    const fromIntent = await db
      .select({
        documentNumber: fiscalDocuments.documentNumber,
        consecutive: fiscalDocuments.consecutive,
      })
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.sourceId, saleIntent))
      .get();
    expect(fromIntent).toEqual({ documentNumber: 'PFXA2', consecutive: 2 });

    const resolution = await db
      .select({ currentNumber: fiscalNumberingResolutions.currentNumber })
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get();
    expect(resolution?.currentNumber).toBe(2);
  });

  it('skips a number another range already issued and refuses only when the range runs out', async () => {
    const db = getDatabase();
    const original = await db
      .select({ prefix: fiscalNumberingResolutions.prefix })
      .from(fiscalNumberingResolutions)
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId))
      .get();
    // Two ranges registered before cross-prefix checks: P + 11 and P1 + 1 both read P11.
    await db
      .update(fiscalNumberingResolutions)
      .set({ prefix: 'P', currentNumber: 10 })
      .where(eq(fiscalNumberingResolutions.id, harness.resolutionId));
    const siteB = await seedSecondSiteResolution(harness, 'collide');
    await db
      .update(fiscalNumberingResolutions)
      .set({ prefix: 'P1', currentNumber: 0 })
      .where(eq(fiscalNumberingResolutions.id, siteB.resolutionId));
    try {
      const saleA = await seedCompletedSale({
        harness,
        saleNumber: 'COLLIDE-A-0001',
        customerId: harness.customerId,
      });
      const saleB = await seedCompletedSale({
        harness: siteB,
        saleNumber: 'COLLIDE-B-0001',
        customerId: harness.customerId,
      });
      const issued = await emitViaOutbox({
        tenantId: harness.tenantId,
        userId: harness.userId,
        source: 'sale',
        sourceId: saleA,
        saleId: saleA,
        kind: 'DEE',
      });
      expect(issued?.documentNumber).toBe('P11');

      const emitB = () =>
        emitViaOutbox({
          tenantId: harness.tenantId,
          userId: harness.userId,
          source: 'sale',
          sourceId: saleB,
          saleId: saleB,
          kind: 'DEE',
        });
      const siteBRange = () =>
        db
          .select({
            currentNumber: fiscalNumberingResolutions.currentNumber,
            toNumber: fiscalNumberingResolutions.toNumber,
          })
          .from(fiscalNumberingResolutions)
          .where(eq(fiscalNumberingResolutions.id, siteB.resolutionId))
          .get();
      const { toNumber } = (await siteBRange())!;
      // With P11 taken, a range ending at 1 has nothing left to issue.
      await db
        .update(fiscalNumberingResolutions)
        .set({ toNumber: 1 })
        .where(eq(fiscalNumberingResolutions.id, siteB.resolutionId));
      await expect(emitB()).rejects.toMatchObject({
        cause: {
          errorCode: 'FISCAL_DOCUMENT_NUMBER_TAKEN',
          details: { resolutionId: siteB.resolutionId },
        },
      });
      expect((await siteBRange())?.currentNumber).toBe(0);
      expect(
        await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.sourceId, saleB)).get()
      ).toBeUndefined();

      await db
        .update(fiscalNumberingResolutions)
        .set({ toNumber })
        .where(eq(fiscalNumberingResolutions.id, siteB.resolutionId));
      expect((await emitB())?.documentNumber).toBe('P12');
      expect((await siteBRange())?.currentNumber).toBe(2);
    } finally {
      await db
        .update(fiscalNumberingResolutions)
        .set({ prefix: original!.prefix })
        .where(eq(fiscalNumberingResolutions.id, harness.resolutionId));
    }
  });
});
