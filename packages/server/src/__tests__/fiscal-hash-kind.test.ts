import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  cashSessions,
  companies,
  customers,
  fiscalDocuments,
  fiscalNumberingResolutions,
  fiscalOutbox,
  products,
  saleItems,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import type { FiscalAdapter, FiscalAdapterIssueResult } from '../services/fiscal/adapter.js';
import { createFiscalWorker } from '../services/fiscal/fiscal-worker.js';
import { resolveFiscalDocumentHashKind } from '../services/fiscal/hash-kind.js';
import { enqueueFiscalEmission } from '../services/fiscal/orchestrator.js';

describe('resolveFiscalDocumentHashKind', () => {
  it('maps Colombian providers by kind and contingency type', () => {
    expect(resolveFiscalDocumentHashKind({ providerId: 'dian-co-direct', kind: 'FEV' })).toBe(
      'CUFE'
    );
    expect(
      resolveFiscalDocumentHashKind({
        providerId: 'dian-co-direct',
        kind: 'FEV',
        providerResponse: { contingencyType: '04' },
      })
    ).toBe('CUFE');
    expect(
      resolveFiscalDocumentHashKind({
        providerId: 'dian-co-direct',
        kind: 'FEV',
        providerResponse: { contingencyType: '03' },
      })
    ).toBe('CUDE');
    expect(resolveFiscalDocumentHashKind({ providerId: 'mock-co', kind: 'DEE' })).toBe('CUDE');
    expect(resolveFiscalDocumentHashKind({ providerId: 'mock', kind: 'FEV' })).toBe('CUFE');
    expect(resolveFiscalDocumentHashKind({ providerId: 'dian-co-direct', kind: 'DSE' })).toBe(
      'CUDS'
    );
  });

  it('returns null for non-Colombia providers', () => {
    expect(resolveFiscalDocumentHashKind({ providerId: 'cfdi-mx', kind: 'FEV' })).toBeNull();
    expect(resolveFiscalDocumentHashKind({ providerId: 'sii-cl', kind: 'DEE' })).toBeNull();
  });
});

describe('fiscal_documents.hash_kind worker transition round-trip', () => {
  let server: PuntovivoServer;

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
  });

  afterAll(async () => {
    await server.close();
  });

  it('switches FEV hash_kind to CUDE on type 03 contingency and restores CUFE on ordinary reissue', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const tenantId = `hk-tenant-${nanoid(6)}`;
    const userId = `hk-user-${nanoid(6)}`;
    const companyId = `hk-comp-${nanoid(6)}`;
    const siteId = `hk-site-${nanoid(6)}`;
    const cashSessionId = `hk-cash-${nanoid(6)}`;
    const productId = `hk-prod-${nanoid(6)}`;
    const customerId = `hk-cust-${nanoid(6)}`;
    const resolutionId = `hk-res-${nanoid(6)}`;
    const saleId = `hk-sale-${nanoid(6)}`;

    await db.insert(tenants).values({
      id: tenantId,
      name: 'HashKind Tenant',
      slug: tenantId,
      settings: {
        fiscal_dian_enabled: true,
        fiscal: { co: { nit: '900373115-3', softwareId: 'sw-hk', softwarePin: '12301' } },
      },
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(tenantLocaleSettings).values({ tenantId, countryCode: 'CO', updatedAt: now });
    await db.insert(users).values({
      id: userId,
      tenantId,
      email: `${userId}@example.com`,
      name: 'Admin',
      passwordHash: 'x',
      sessionVersion: 1,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db
      .insert(companies)
      .values({ id: companyId, tenantId, name: 'Co', createdAt: now, updatedAt: now });
    await db.insert(sites).values({
      id: siteId,
      tenantId,
      companyId,
      name: 'Site',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(cashSessions).values({
      id: cashSessionId,
      tenantId,
      siteId,
      cashierId: userId,
      registerName: 'Reg 1',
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
      name: 'Prod',
      sku: 'SKU-HK',
      price: 100,
      cost: 50,
      taxRate: 19,
      minStock: 0,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(customers).values({
      id: customerId,
      tenantId,
      name: 'Buyer',
      taxId: '800123456',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(fiscalNumberingResolutions).values({
      id: resolutionId,
      tenantId,
      siteId,
      kind: 'FEV',
      resolutionNumber: '18760001',
      prefix: 'FE',
      fromNumber: 1,
      toNumber: 1000,
      currentNumber: 0,
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      validFrom: new Date(Date.parse(now) - 86_400_000).toISOString(),
      validUntil: new Date(Date.parse(now) + 365 * 86_400_000).toISOString(),
      status: 'active',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(sales).values({
      id: saleId,
      tenantId,
      saleNumber: 'HK-SALE-1',
      customerId,
      subtotal: 100,
      taxAmount: 19,
      discountAmount: 0,
      total: 119,
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      cashSessionId,
      createdBy: userId,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(saleItems).values({
      id: nanoid(),
      saleId,
      productId,
      productNameSnapshot: 'Prod',
      productSkuSnapshot: 'SKU-HK',
      quantity: 1,
      unitPrice: 100,
      unitEquivalence: 1,
      discount: 0,
      taxRate: 19,
      taxAmount: 19,
      costAtSale: 50,
      total: 119,
    });

    const queued = await enqueueFiscalEmission({
      db,
      tenantId,
      userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'FEV',
      log: {
        debug: () => undefined,
        info: () => undefined,
        warn: () => undefined,
        error: () => undefined,
      },
    });
    expect(queued).not.toBeNull();
    expect(
      db
        .select({ hashKind: fiscalDocuments.hashKind })
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, queued!.id))
        .get()
    ).toEqual({ hashKind: 'CUFE' });

    // 1) Worker persists type 03 contingency -> hashKind switches to CUDE.
    const contingencyAdapter: FiscalAdapter = {
      providerId: 'mock-co',
      countryCode: 'CO',
      maturity: 'draft',
      capabilities: {
        transmits: true,
        supportsFetchStatus: false,
        supportsDebitNote: true,
        supportsVoid: true,
      },
      validateConfig: async () => ({ ok: true, issues: [] }),
      issue: async (): Promise<FiscalAdapterIssueResult> => ({
        status: 'contingency',
        cufe: 'a'.repeat(96),
        providerId: 'mock-co',
        xmlRef: '<Invoice/>',
        providerResponse: {
          contingencyType: '03',
          contingencyCause: 'issuer_outage',
          contingencyDocumentNumber: 'CONT1',
          contingencyConsecutive: 1,
        },
      }),
      voidDocument: async () => ({
        cufe: 'v'.repeat(96),
        status: 'voided',
        providerId: 'mock-co',
        providerResponse: null,
        xmlRef: null,
      }),
      fetchStatus: async () => 'accepted',
    };

    const worker1 = createFiscalWorker({ db, resolveAdapter: () => contingencyAdapter });
    await worker1.tickOnce(tenantId);
    expect(
      db
        .select({ hashKind: fiscalDocuments.hashKind, status: fiscalDocuments.status })
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, queued!.id))
        .get()
    ).toEqual({ hashKind: 'CUDE', status: 'contingency' });

    // 2) Reverted/reissued as ordinary FEV -> hashKind restores to CUFE.
    db.update(fiscalDocuments)
      .set({ status: 'pending', providerResponse: null, xmlRef: null })
      .where(eq(fiscalDocuments.id, queued!.id))
      .run();
    db.update(fiscalOutbox)
      .set({ status: 'queued', nextRetryAt: now })
      .where(eq(fiscalOutbox.fiscalDocumentId, queued!.id))
      .run();

    const ordinaryAdapter: FiscalAdapter = {
      ...contingencyAdapter,
      issue: async (): Promise<FiscalAdapterIssueResult> => ({
        status: 'accepted',
        cufe: 'b'.repeat(96),
        providerId: 'mock-co',
        xmlRef: '<Invoice/>',
        providerResponse: { isValid: true },
      }),
    };
    const worker2 = createFiscalWorker({ db, resolveAdapter: () => ordinaryAdapter });
    await worker2.tickOnce(tenantId);
    expect(
      db
        .select({ hashKind: fiscalDocuments.hashKind, status: fiscalDocuments.status })
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, queued!.id))
        .get()
    ).toEqual({ hashKind: 'CUFE', status: 'accepted' });
  });
});
