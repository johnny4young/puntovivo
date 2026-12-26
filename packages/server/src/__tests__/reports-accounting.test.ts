/**
 * `reports.accounting.vouchers` integration tests.
 *
 * The accountant hand-off surface: completed sales of a range with
 * lines (frozen tax kind), tenders and fiscal references. Coverage:
 *
 * - range filter + orderBy; drafts excluded; a void inside the range cancels
 *   its sale, a void in a later range reverses it on the void date.
 * - IVA/INC split from frozen line kinds.
 * - payments grouped per sale; fiscal document reference joined.
 * - site filter via the sale's cash session.
 * - cross-tenant isolation; admin-only gate.
 * - truncated flag past the limit.
 */

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  cashSessions,
  companies,
  customers,
  fiscalDocuments,
  fiscalNumberingResolutions,
  products,
  saleItemTaxComponents,
  saleReturnItemTaxComponents,
  saleReturnItems,
  saleReturnPaymentAllocations,
  saleReturns,
  salePayments,
  saleItems,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { issueStoreCreditForVoid } from '../services/store-credit.js';
import { redactAuditLogPayloads, writeAuditLog } from '../services/audit-logs.js';
import { runDataRetentionSweep } from '../services/data-retention.js';
import { registerManualDeposit } from '../services/payments/transfer-reconciliation.js';
import { computeComprehensiveDayCloseReport } from '../services/reports/comprehensive-day-close.js';
import { calendarDayInTimeZone } from '../services/reports/day-window.js';
import type { TransferReconciliationResolution } from '../trpc/schemas/payments.js';
import type { AccountingVoucher } from '../trpc/routers/reports/accounting.js';
import type { Context } from '../trpc/context.js';

let server: PuntovivoServer;

function buildCtx(tenantId: string, userId: string, role: 'admin' | 'cashier'): Context {
  const db = getDatabase();
  const mockReq = {
    server: server.app,
    headers: {},
    user: { userId, email: `${userId}@example.com`, role, tenantId },
    jwtVerify: async () => {},
  } as unknown as Context['req'];
  return {
    req: mockReq,
    res: {} as unknown as Context['res'],
    db,
    user: { id: userId, email: `${userId}@example.com`, role, tenantId },
    tenantId,
    siteId: null,
  };
}

interface Harness {
  tenantId: string;
  adminId: string;
  cashierId: string;
  siteAId: string;
  siteBId: string;
  sessionAId: string;
  sessionBId: string;
  resolutionId: string;
}

async function seedHarness(suffix: string): Promise<Harness> {
  const db = getDatabase();
  const now = new Date().toISOString();
  const tenantId = `racc-tenant-${suffix}`;
  const companyId = `racc-co-${suffix}`;
  const adminId = `racc-admin-${suffix}`;
  const cashierId = `racc-csh-${suffix}`;
  const siteAId = `racc-site-a-${suffix}`;
  const siteBId = `racc-site-b-${suffix}`;
  const sessionAId = `racc-cs-a-${suffix}`;
  const sessionBId = `racc-cs-b-${suffix}`;

  await db.insert(tenants).values({
    id: tenantId,
    name: `Acc Tenant ${suffix}`,
    slug: `racc-${suffix}`,
    settings: {},
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  // Colombia: the accounting export resolves its range in the tenant
  // timezone (America/Bogota, UTC-5), not in UTC.
  await db.insert(tenantLocaleSettings).values({ tenantId, countryCode: 'CO' });
  await db
    .insert(companies)
    .values({ id: companyId, tenantId, name: `Co ${suffix}`, createdAt: now, updatedAt: now });
  await db.insert(sites).values([
    {
      id: siteAId,
      tenantId,
      companyId,
      name: `Sede A ${suffix}`,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    },
    {
      id: siteBId,
      tenantId,
      companyId,
      name: `Sede B ${suffix}`,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    },
  ]);
  await db.insert(users).values([
    {
      id: adminId,
      tenantId,
      email: `racc-admin-${suffix}@example.com`,
      name: `Admin ${suffix}`,
      passwordHash: 'x',
      sessionVersion: 1,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    },
    {
      id: cashierId,
      tenantId,
      email: `racc-csh-${suffix}@example.com`,
      name: `Cashier ${suffix}`,
      passwordHash: 'x',
      sessionVersion: 1,
      role: 'cashier',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    },
  ]);
  for (const [sessionId, siteId] of [
    [sessionAId, siteAId],
    [sessionBId, siteBId],
  ] as const) {
    await db.insert(cashSessions).values({
      id: sessionId,
      tenantId,
      siteId,
      cashierId,
      registerName: 'Caja 1',
      openingCountDenominations: [],
      openingBalance: 0,
      expectedBalance: 0,
      status: 'open',
      openedAt: now,
      createdAt: now,
      updatedAt: now,
    });
  }
  await db.insert(products).values({
    id: `racc-prod-${suffix}`,
    tenantId,
    name: 'Producto',
    sku: `RACC-${suffix}`,
    createdAt: now,
    updatedAt: now,
  });
  const resolutionId = `racc-res-${suffix}`;
  await db.insert(fiscalNumberingResolutions).values({
    id: resolutionId,
    tenantId,
    siteId: siteAId,
    kind: 'DEE',
    resolutionNumber: '18760000001',
    prefix: `RA${suffix.slice(0, 3).toUpperCase()}`,
    fromNumber: 1,
    toNumber: 1000,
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
    adminId,
    cashierId,
    siteAId,
    siteBId,
    sessionAId,
    sessionBId,
    resolutionId,
  };
}

interface SaleSeed {
  id: string;
  saleNumber: string;
  createdAt: string;
  checkoutCompletedAt?: string;
  cashSessionId: string;
  status?: 'completed' | 'voided' | 'draft';
  subtotal: number;
  taxAmount: number;
  total: number;
  lines: Array<{
    id: string;
    taxKind: 'iva' | 'inc';
    taxRate: number;
    taxAmount: number;
    total: number;
  }>;
  payments?: Array<{ id: string; method: string; amount: number; confirmationStatus?: 'pending' }>;
}

async function insertSale(harness: Harness, seed: SaleSeed): Promise<void> {
  const db = getDatabase();
  await db.insert(sales).values({
    id: seed.id,
    tenantId: harness.tenantId,
    saleNumber: seed.saleNumber,
    customerNameSnapshot: 'Cliente Prueba',
    customerTaxIdSnapshot: '900123456',
    siteNameSnapshot: 'Sede A',
    subtotal: seed.subtotal,
    taxAmount: seed.taxAmount,
    discountAmount: 0,
    total: seed.total,
    status: seed.status ?? 'completed',
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    cashSessionId: seed.cashSessionId,
    createdBy: harness.cashierId,
    createdAt: seed.createdAt,
    ...(seed.checkoutCompletedAt !== undefined
      ? { checkoutCompletedAt: seed.checkoutCompletedAt }
      : {}),
    updatedAt: seed.createdAt,
  });
  for (const line of seed.lines) {
    await db.insert(saleItems).values({
      id: line.id,
      saleId: seed.id,
      productId: `racc-prod-${harness.tenantId.replace('racc-tenant-', '')}`,
      productNameSnapshot: 'Producto',
      productSkuSnapshot: 'SKU-1',
      quantity: 1,
      unitPrice: line.total - line.taxAmount,
      discount: 0,
      taxRate: line.taxRate,
      taxKind: line.taxKind,
      taxAmount: line.taxAmount,
      total: line.total,
      createdAt: seed.createdAt,
    });
  }
  for (const payment of seed.payments ?? []) {
    await db.insert(salePayments).values({
      id: payment.id,
      tenantId: harness.tenantId,
      saleId: seed.id,
      method: payment.method as 'cash',
      amount: payment.amount,
      ...(payment.confirmationStatus ? { confirmationStatus: payment.confirmationStatus } : {}),
      createdAt: seed.createdAt,
    });
  }
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
});

afterAll(async () => {
  await server.close();
});

describe('reports.accounting settings', () => {
  const customAccounts = {
    paymentMethods: {
      cash: '110510',
      card: '111010',
      transfer: '111015',
      credit: '130510',
      other: '110515',
    },
    income: '413596',
    iva: '240803',
    inc: '246206',
    tips: '238096',
    receivable: '130506',
    storeCredit: '280506',
    loyalty: '280507',
    refunds: '417596',
    rounding: '429582',
    transferShortfall: '539596',
    transferSurplus: '429506',
  };

  it('round-trips versioned PUC accounts and the tenant-owned site preference', async () => {
    const harness = await seedHarness('settings');
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));

    const defaults = await caller.reports.accounting.settings();
    expect(defaults).toMatchObject({
      schemaVersion: 3,
      pucDefaultsVersion: 3,
      lastSiteId: null,
      accounts: {
        income: '413595',
        iva: '240802',
        storeCredit: '280505',
        loyalty: '280505',
        transferShortfall: '539595',
        transferSurplus: '429505',
      },
    });

    // Independent settings writes may originate from adjacent controls. The
    // JSON-path merge must preserve both even when they overlap in flight.
    await Promise.all([
      caller.reports.accounting.updateAccounts(customAccounts),
      caller.reports.accounting.rememberSite({ siteId: harness.siteBId }),
    ]);

    const persisted = await caller.reports.accounting.settings();
    expect(persisted.accounts).toEqual(customAccounts);
    expect(persisted.lastSiteId).toBe(harness.siteBId);
  });

  it('keeps the stored rounding account when a save omits it', async () => {
    const harness = await seedHarness('settings-rounding');
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    await caller.reports.accounting.updateAccounts(customAccounts);

    const { rounding: _omitted, ...withoutRounding } = customAccounts;
    await caller.reports.accounting.updateAccounts(withoutRounding);

    expect((await caller.reports.accounting.settings()).accounts.rounding).toBe('429582');
  });

  it('conserva las cuentas de diferencias de transferencia cuando un guardado las omite', async () => {
    const harness = await seedHarness('settings-transfer');
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    await caller.reports.accounting.updateAccounts(customAccounts);

    const { transferShortfall: _shortfall, transferSurplus: _surplus, ...older } = customAccounts;
    await caller.reports.accounting.updateAccounts({ ...older, income: '413597' });

    expect((await caller.reports.accounting.settings()).accounts).toEqual({
      ...customAccounts,
      income: '413597',
    });
    await expect(
      caller.reports.accounting.updateAccounts({ ...customAccounts, transferShortfall: '0539' })
    ).rejects.toThrow(/starting from 1 to 9/);
  });

  it('rejects malformed accounts, foreign sites and non-admin access', async () => {
    const harness = await seedHarness('settings-guard');
    const other = await seedHarness('settings-foreign');
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));

    await expect(
      caller.reports.accounting.updateAccounts({ ...customAccounts, income: '41-3596' })
    ).rejects.toThrow(/4 to 12 digits/);
    await expect(
      caller.reports.accounting.updateAccounts({ ...customAccounts, income: '0000' })
    ).rejects.toThrow(/starting from 1 to 9/);
    await expect(
      caller.reports.accounting.rememberSite({ siteId: other.siteAId })
    ).rejects.toThrow();

    const cashierCaller = appRouter.createCaller(
      buildCtx(harness.tenantId, harness.cashierId, 'cashier')
    );
    await expect(cashierCaller.reports.accounting.settings()).rejects.toThrow();
  });

  it('returns the multi-site default for a stale stored site without mutating on read', async () => {
    const harness = await seedHarness('settings-stale');
    const db = getDatabase();
    await db
      .update(tenants)
      .set({
        settings: {
          accountingExport: {
            schemaVersion: 1,
            pucDefaultsVersion: 1,
            accounts: customAccounts,
            lastSiteId: 'deleted-site',
          },
        },
      })
      .where(eq(tenants.id, harness.tenantId));
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    expect((await caller.reports.accounting.settings()).lastSiteId).toBeNull();
    const raw = await db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, harness.tenantId))
      .get();
    expect(
      (raw?.settings as { accountingExport?: { lastSiteId?: string } }).accountingExport?.lastSiteId
    ).toBe('deleted-site');
  });
});

describe('reports.accounting.vouchers', () => {
  it('returns completed sales with tax split, payments and fiscal refs', async () => {
    const harness = await seedHarness('main');
    await insertSale(harness, {
      id: 'racc-sale-1',
      saleNumber: 'VTA-000001',
      createdAt: '2026-07-10T14:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      taxAmount: 27,
      total: 127,
      lines: [
        { id: 'racc-li-1a', taxKind: 'iva', taxRate: 19, taxAmount: 19, total: 119 },
        { id: 'racc-li-1b', taxKind: 'inc', taxRate: 8, taxAmount: 8, total: 108 },
      ],
      payments: [
        { id: 'racc-pay-1a', method: 'cash', amount: 100 },
        { id: 'racc-pay-1b', method: 'card', amount: 27 },
      ],
    });
    await insertSale(harness, {
      id: 'racc-sale-void',
      saleNumber: 'VTA-000002',
      createdAt: '2026-07-11T14:00:00.000Z',
      cashSessionId: harness.sessionAId,
      status: 'voided',
      subtotal: 50,
      taxAmount: 0,
      total: 50,
      lines: [{ id: 'racc-li-v', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 50 }],
    });
    const db = getDatabase();
    await db.insert(fiscalDocuments).values({
      id: 'racc-fd-1',
      tenantId: harness.tenantId,
      source: 'sale',
      sourceId: 'racc-sale-1',
      kind: 'DEE',
      resolutionId: harness.resolutionId,
      consecutive: 1,
      documentNumber: 'POS-1',
      cufe: `racc-cufe-main`,
      status: 'accepted',
      buyerTaxId: '900123456',
      buyerTaxIdTypeCode: '31',
      buyerCountryCode: 'CO',
      buyerName: 'Cliente Prueba',
      subtotal: 100,
      taxAmount: 27,
      discountAmount: 0,
      totalAmount: 127,
      currencyCode: 'COP',
      localeCode: 'es-CO',
      providerId: 'mock',
      emittedByUserId: harness.adminId,
      createdAt: '2026-07-10T14:00:05.000Z',
      updatedAt: '2026-07-10T14:00:05.000Z',
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });

    expect(result.truncated).toBe(false);
    expect(result.vouchers).toHaveLength(1);
    const voucher = result.vouchers[0]!;
    expect(voucher.kind).toBe('sale');
    expect(voucher.saleNumber).toBe('VTA-000001');
    expect(voucher.ivaAmount).toBe(19);
    expect(voucher.incAmount).toBe(8);
    expect(voucher.lines).toHaveLength(2);
    expect(voucher.payments).toEqual([
      { method: 'cash', amount: 100, destination: null },
      { method: 'card', amount: 27, destination: null },
    ]);
    expect(voucher.fiscalDocumentNumber).toBe('POS-1');
    expect(voucher.fiscalCufe).toBe('racc-cufe-main');
    expect(voucher.fiscalStatus).toBe('accepted');
    expect(voucher.paymentReconciled).toBe(true);
    // Dated in the tenant timezone (Bogota), not UTC: 14:00Z is 09:00
    // local on the same day here, but the field must come from the
    // server so a foreign-timezone workstation cannot shift it.
    expect(voucher.localDate).toBe('2026-07-10');
  });

  it('withholds the placeholder CUFE of an unconfirmed document', async () => {
    const harness = await seedHarness('pend');
    await insertSale(harness, {
      id: 'racc-sale-pend',
      saleNumber: 'VTA-400001',
      createdAt: '2026-07-12T10:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 10,
      taxAmount: 0,
      total: 10,
      lines: [{ id: 'racc-li-pend', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 10 }],
    });
    const db = getDatabase();
    await db.insert(fiscalDocuments).values({
      id: 'racc-fd-pend',
      tenantId: harness.tenantId,
      source: 'sale',
      sourceId: 'racc-sale-pend',
      kind: 'DEE',
      resolutionId: harness.resolutionId,
      consecutive: 2,
      documentNumber: 'POS-2',
      // The orchestrator reserves the consecutive with this shape
      // BEFORE emission; it is not a real CUFE.
      cufe: 'pending-racc-placeholder-0000000000',
      status: 'pending',
      buyerTaxId: '900123456',
      buyerTaxIdTypeCode: '31',
      buyerCountryCode: 'CO',
      buyerName: 'Cliente Prueba',
      subtotal: 10,
      taxAmount: 0,
      discountAmount: 0,
      totalAmount: 10,
      currencyCode: 'COP',
      localeCode: 'es-CO',
      providerId: 'mock',
      emittedByUserId: harness.adminId,
      createdAt: '2026-07-12T10:00:05.000Z',
      updatedAt: '2026-07-12T10:00:05.000Z',
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    const voucher = result.vouchers.find(v => v.saleNumber === 'VTA-400001')!;
    expect(voucher.fiscalDocumentNumber).toBe('POS-2');
    expect(voucher.fiscalCufe).toBeNull();
    expect(voucher.fiscalStatus).toBe('pending');
  });

  it('filters by site through the cash session', async () => {
    const harness = await seedHarness('site');
    await insertSale(harness, {
      id: 'racc-sale-sa',
      saleNumber: 'VTA-100001',
      createdAt: '2026-07-10T10:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 10,
      taxAmount: 0,
      total: 10,
      lines: [{ id: 'racc-li-sa', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 10 }],
    });
    await insertSale(harness, {
      id: 'racc-sale-sb',
      saleNumber: 'VTA-100002',
      createdAt: '2026-07-10T11:00:00.000Z',
      cashSessionId: harness.sessionBId,
      subtotal: 20,
      taxAmount: 0,
      total: 20,
      lines: [{ id: 'racc-li-sb', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 20 }],
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
      siteId: harness.siteBId,
    });
    expect(result.vouchers.map(v => v.saleNumber)).toEqual(['VTA-100002']);
  });

  it('rejects a site from another tenant', async () => {
    const harness = await seedHarness('xsite');
    const other = await seedHarness('xsite2');
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    await expect(
      caller.reports.accounting.vouchers({
        from: '2026-07-01',
        to: '2026-07-31',
        siteId: other.siteAId,
      })
    ).rejects.toThrow();
  });

  it('never leaks another tenant and gates on admin', async () => {
    const harnessA = await seedHarness('isoA');
    const harnessB = await seedHarness('isoB');
    await insertSale(harnessB, {
      id: 'racc-sale-b',
      saleNumber: 'VTA-200001',
      createdAt: '2026-07-10T10:00:00.000Z',
      cashSessionId: harnessB.sessionAId,
      subtotal: 99,
      taxAmount: 0,
      total: 99,
      lines: [{ id: 'racc-li-b', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 99 }],
    });

    const callerA = appRouter.createCaller(buildCtx(harnessA.tenantId, harnessA.adminId, 'admin'));
    const resultA = await callerA.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    expect(resultA.vouchers).toHaveLength(0);

    const cashierCaller = appRouter.createCaller(
      buildCtx(harnessA.tenantId, harnessA.cashierId, 'cashier')
    );
    await expect(
      cashierCaller.reports.accounting.vouchers({
        from: '2026-07-01',
        to: '2026-07-31',
      })
    ).rejects.toThrow();
  });

  it('resolves the range in the tenant timezone, not UTC', async () => {
    const harness = await seedHarness('tz');
    // 2026-07-31 23:30 in Bogota (UTC-5) is 2026-08-01T04:30Z. A
    // UTC-built window would push this dinner sale out of July.
    await insertSale(harness, {
      id: 'racc-sale-tz-late',
      saleNumber: 'VTA-500001',
      createdAt: '2026-08-01T04:30:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      taxAmount: 0,
      total: 100,
      lines: [{ id: 'racc-li-tz1', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 100 }],
    });
    // 2026-06-30 20:00 Bogota is 2026-07-01T01:00Z — a UTC window
    // would wrongly pull this June sale into July.
    await insertSale(harness, {
      id: 'racc-sale-tz-june',
      saleNumber: 'VTA-500002',
      createdAt: '2026-07-01T01:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 200,
      taxAmount: 0,
      total: 200,
      lines: [{ id: 'racc-li-tz2', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 200 }],
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const july = await caller.reports.accounting.vouchers({ from: '2026-07-01', to: '2026-07-31' });
    const numbers = july.vouchers.map(v => v.saleNumber);
    expect(numbers).toContain('VTA-500001');
    expect(numbers).not.toContain('VTA-500002');
  });

  it('dates parked drafts by completion instead of when they were opened', async () => {
    const harness = await seedHarness('completion');
    await insertSale(harness, {
      id: 'racc-sale-completed-july',
      saleNumber: 'VTA-510001',
      createdAt: '2026-06-30T14:00:00.000Z',
      checkoutCompletedAt: '2026-07-15T15:30:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 40,
      taxAmount: 0,
      total: 40,
      lines: [{ id: 'racc-li-completion-1', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 40 }],
    });
    await insertSale(harness, {
      id: 'racc-sale-completed-august',
      saleNumber: 'VTA-510002',
      createdAt: '2026-07-15T14:00:00.000Z',
      checkoutCompletedAt: '2026-08-01T15:30:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 50,
      taxAmount: 0,
      total: 50,
      lines: [{ id: 'racc-li-completion-2', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 50 }],
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const july = await caller.reports.accounting.vouchers({ from: '2026-07-01', to: '2026-07-31' });
    expect(july.vouchers.map(voucher => voucher.saleNumber)).toEqual(['VTA-510001']);
    expect(july.vouchers[0]?.createdAt).toBe('2026-07-15T15:30:00.000Z');
    expect(july.vouchers[0]?.localDate).toBe('2026-07-15');
  });

  it('reports a refund as a separate event dated in its own period', async () => {
    const harness = await seedHarness('refund');
    await insertSale(harness, {
      id: 'racc-sale-ref',
      saleNumber: 'VTA-600001',
      createdAt: '2026-07-15T15:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      taxAmount: 19,
      total: 119,
      lines: [{ id: 'racc-li-ref', taxKind: 'iva', taxRate: 19, taxAmount: 19, total: 119 }],
      payments: [{ id: 'racc-pay-ref', method: 'cash', amount: 119 }],
    });
    const db = getDatabase();
    await db.insert(saleItemTaxComponents).values([
      {
        id: 'racc-tax-ref-iva',
        tenantId: harness.tenantId,
        saleItemId: 'racc-li-ref',
        componentKey: 'iva-10',
        taxKind: 'iva',
        taxRate: 10,
        taxableAmount: 100,
        taxAmount: 10,
        position: 0,
        createdAt: '2026-07-15T15:00:00.000Z',
      },
      {
        id: 'racc-tax-ref-inc',
        tenantId: harness.tenantId,
        saleItemId: 'racc-li-ref',
        componentKey: 'inc-9',
        taxKind: 'inc',
        taxRate: 9,
        taxableAmount: 100,
        taxAmount: 9,
        position: 1,
        createdAt: '2026-07-15T15:00:00.000Z',
      },
    ]);
    await db.insert(saleReturns).values({
      id: 'racc-ret-1',
      tenantId: harness.tenantId,
      saleId: 'racc-sale-ref',
      subtotal: 50,
      taxAmount: 9.5,
      refundAmount: 59.5,
      createdBy: harness.adminId,
      createdAt: '2026-07-16T10:00:00.000Z',
      updatedAt: '2026-07-16T10:00:00.000Z',
    });
    await db.insert(saleReturnItems).values({
      id: 'racc-ret-item-1',
      tenantId: harness.tenantId,
      saleReturnId: 'racc-ret-1',
      saleItemId: 'racc-li-ref',
      productId: `racc-prod-refund`,
      productNameSnapshot: 'Producto devuelto',
      productSkuSnapshot: 'SKU-DEV',
      quantity: 0.5,
      baseQuantity: 0.5,
      unitPrice: 100,
      unitEquivalence: 1,
      discountRate: 0,
      taxKind: 'iva',
      taxRate: 19,
      subtotal: 50,
      taxAmount: 9.5,
      total: 59.5,
      costAmount: 0,
      currencyCode: 'COP',
      createdAt: '2026-07-16T10:00:00.000Z',
    });
    await db.insert(saleReturnItemTaxComponents).values([
      {
        id: 'racc-return-tax-ref-iva',
        tenantId: harness.tenantId,
        saleReturnItemId: 'racc-ret-item-1',
        componentKey: 'iva-10',
        taxKind: 'iva',
        taxRate: 10,
        taxableAmount: 50,
        taxAmount: 5,
        position: 0,
        createdAt: '2026-07-16T10:00:00.000Z',
      },
      {
        id: 'racc-return-tax-ref-inc',
        tenantId: harness.tenantId,
        saleReturnItemId: 'racc-ret-item-1',
        componentKey: 'inc-9',
        taxKind: 'inc',
        taxRate: 9,
        taxableAmount: 50,
        taxAmount: 4.5,
        position: 1,
        createdAt: '2026-07-16T10:00:00.000Z',
      },
    ]);
    await db.insert(saleReturnPaymentAllocations).values({
      id: 'racc-ret-payment-1',
      tenantId: harness.tenantId,
      saleReturnId: 'racc-ret-1',
      salePaymentId: 'racc-pay-ref',
      originalMethod: 'cash',
      destination: 'cash',
      amount: 59.5,
      createdAt: '2026-07-16T10:00:00.000Z',
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    const saleVoucher = result.vouchers.find(v => v.kind === 'sale')!;
    const refundVoucher = result.vouchers.find(v => v.kind === 'refund')!;
    expect(saleVoucher.refundAmount).toBe(0);
    expect(saleVoucher).toMatchObject({ ivaAmount: 10, incAmount: 9, taxReconciled: true });
    expect(refundVoucher).toMatchObject({
      eventId: 'racc-ret-1',
      saleNumber: 'VTA-600001',
      subtotal: 50,
      taxAmount: 9.5,
      total: 59.5,
      refundAmount: 59.5,
      createdAt: '2026-07-16T10:00:00.000Z',
      localDate: '2026-07-16',
      ivaAmount: 5,
      incAmount: 4.5,
      taxReconciled: true,
      paymentReconciled: true,
      lines: [
        {
          productNameSnapshot: 'Producto devuelto',
          quantity: 0.5,
          taxAmount: 9.5,
          total: 59.5,
        },
      ],
      payments: [{ method: 'cash', destination: 'cash', amount: 59.5 }],
    });
  });

  it('derives the legacy receivable side of a partially paid refund without masking new rows', async () => {
    const harness = await seedHarness('legacy-partial-payment');
    await insertSale(harness, {
      id: 'racc-sale-legacy-partial',
      saleNumber: 'VTA-605001',
      createdAt: '2026-07-17T14:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      taxAmount: 0,
      total: 100,
      lines: [
        {
          id: 'racc-li-legacy-partial',
          taxKind: 'iva',
          taxRate: 0,
          taxAmount: 0,
          total: 100,
        },
      ],
      payments: [{ id: 'racc-pay-legacy-partial', method: 'cash', amount: 40 }],
    });

    const db = getDatabase();
    await db.insert(saleReturns).values([
      {
        id: 'racc-ret-legacy-partial',
        tenantId: harness.tenantId,
        saleId: 'racc-sale-legacy-partial',
        subtotal: 100,
        taxAmount: 0,
        refundAmount: 100,
        createdBy: harness.adminId,
        createdAt: '2026-07-18T10:00:00.000Z',
        updatedAt: '2026-07-18T10:00:00.000Z',
      },
      {
        id: 'racc-ret-new-short-allocation',
        tenantId: harness.tenantId,
        saleId: 'racc-sale-legacy-partial',
        subtotal: 100,
        taxAmount: 0,
        refundAmount: 100,
        createdBy: harness.adminId,
        createdAt: '2026-07-19T10:00:00.000Z',
        updatedAt: '2026-07-19T10:00:00.000Z',
      },
    ]);
    await db.insert(saleReturnItems).values([
      {
        id: 'legacy-return-item:racc-ret-legacy-partial:racc-li-legacy-partial',
        tenantId: harness.tenantId,
        saleReturnId: 'racc-ret-legacy-partial',
        saleItemId: 'racc-li-legacy-partial',
        productId: 'racc-prod-legacy-partial-payment',
        productNameSnapshot: 'Producto legado',
        productSkuSnapshot: 'SKU-LEGACY',
        quantity: 1,
        baseQuantity: 1,
        unitPrice: 100,
        unitEquivalence: 1,
        taxKind: 'iva',
        taxRate: 0,
        subtotal: 100,
        taxAmount: 0,
        total: 100,
        costAmount: 0,
        createdAt: '2026-07-18T10:00:00.000Z',
      },
      {
        id: 'racc-ret-new-short-item',
        tenantId: harness.tenantId,
        saleReturnId: 'racc-ret-new-short-allocation',
        saleItemId: 'racc-li-legacy-partial',
        productId: 'racc-prod-legacy-partial-payment',
        productNameSnapshot: 'Producto nuevo',
        productSkuSnapshot: 'SKU-NEW',
        quantity: 1,
        baseQuantity: 1,
        unitPrice: 100,
        unitEquivalence: 1,
        taxKind: 'iva',
        taxRate: 0,
        subtotal: 100,
        taxAmount: 0,
        total: 100,
        costAmount: 0,
        createdAt: '2026-07-19T10:00:00.000Z',
      },
    ]);
    await db.insert(saleReturnPaymentAllocations).values([
      {
        id: 'racc-ret-legacy-partial-payment',
        tenantId: harness.tenantId,
        saleReturnId: 'racc-ret-legacy-partial',
        salePaymentId: 'racc-pay-legacy-partial',
        originalMethod: 'cash',
        destination: 'cash',
        amount: 40,
        createdAt: '2026-07-18T10:00:00.000Z',
      },
      {
        id: 'racc-ret-new-short-payment',
        tenantId: harness.tenantId,
        saleReturnId: 'racc-ret-new-short-allocation',
        salePaymentId: 'racc-pay-legacy-partial',
        originalMethod: 'cash',
        destination: 'cash',
        amount: 40,
        createdAt: '2026-07-19T10:00:00.000Z',
      },
    ]);

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });

    const legacyVoucher = result.vouchers.find(v => v.eventId === 'racc-ret-legacy-partial');
    const corruptModernVoucher = result.vouchers.find(
      v => v.eventId === 'racc-ret-new-short-allocation'
    );
    expect(legacyVoucher?.payments).toEqual([
      { method: 'cash', destination: 'cash', amount: 40 },
      { method: 'credit', destination: 'receivable', amount: 60 },
    ]);
    expect(legacyVoucher?.paymentReconciled).toBe(true);
    expect(corruptModernVoucher?.payments).toEqual([
      { method: 'cash', destination: 'cash', amount: 40 },
    ]);
    expect(corruptModernVoucher?.paymentReconciled).toBe(false);
  });

  it('includes a current-period refund for a sale completed in a previous period', async () => {
    const harness = await seedHarness('refund-cutoff');
    await insertSale(harness, {
      id: 'racc-sale-ref-old',
      saleNumber: 'VTA-610001',
      createdAt: '2026-06-15T15:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      taxAmount: 19,
      total: 119,
      lines: [{ id: 'racc-li-ref-old', taxKind: 'iva', taxRate: 19, taxAmount: 19, total: 119 }],
      payments: [{ id: 'racc-pay-ref-old', method: 'cash', amount: 119 }],
    });
    const db = getDatabase();
    await db.insert(saleReturns).values({
      id: 'racc-ret-current',
      tenantId: harness.tenantId,
      saleId: 'racc-sale-ref-old',
      subtotal: 100,
      taxAmount: 19,
      refundAmount: 119,
      createdBy: harness.adminId,
      createdAt: '2026-07-20T10:00:00.000Z',
      updatedAt: '2026-07-20T10:00:00.000Z',
    });
    await db.insert(saleReturnItems).values({
      id: 'racc-ret-current-item',
      tenantId: harness.tenantId,
      saleReturnId: 'racc-ret-current',
      saleItemId: 'racc-li-ref-old',
      productId: `racc-prod-refund-cutoff`,
      productNameSnapshot: 'Producto',
      productSkuSnapshot: 'SKU-1',
      quantity: 1,
      baseQuantity: 1,
      unitPrice: 100,
      unitEquivalence: 1,
      taxKind: 'iva',
      taxRate: 19,
      subtotal: 100,
      taxAmount: 19,
      total: 119,
      costAmount: 0,
      createdAt: '2026-07-20T10:00:00.000Z',
    });
    await db.insert(saleReturnPaymentAllocations).values({
      id: 'racc-ret-current-payment',
      tenantId: harness.tenantId,
      saleReturnId: 'racc-ret-current',
      salePaymentId: 'racc-pay-ref-old',
      originalMethod: 'cash',
      destination: 'cash',
      amount: 119,
      createdAt: '2026-07-20T10:00:00.000Z',
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const june = await caller.reports.accounting.vouchers({
      from: '2026-06-01',
      to: '2026-06-30',
    });
    expect(june.vouchers.map(voucher => voucher.kind)).toEqual(['sale']);

    const july = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    expect(july.vouchers).toHaveLength(1);
    expect(july.vouchers[0]).toMatchObject({
      kind: 'refund',
      eventId: 'racc-ret-current',
      saleNumber: 'VTA-610001',
      refundAmount: 119,
      localDate: '2026-07-20',
      payments: [{ method: 'cash', destination: 'cash', amount: 119 }],
    });
  });

  it('reports store credit issued by a void as its own event while the voided sale stays out', async () => {
    const harness = await seedHarness('voidcredit');
    const db = getDatabase();
    const customerId = 'racc-cust-voidcredit';
    await db.insert(customers).values({
      id: customerId,
      tenantId: harness.tenantId,
      name: 'Cliente Prueba',
    });
    await insertSale(harness, {
      id: 'racc-sale-voidcredit',
      saleNumber: 'VTA-700001',
      createdAt: '2026-07-10T14:00:00.000Z',
      cashSessionId: harness.sessionAId,
      status: 'voided',
      subtotal: 10_000,
      taxAmount: 0,
      total: 10_000,
      lines: [{ id: 'racc-li-vc', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 10_000 }],
    });
    db.transaction(tx => {
      issueStoreCreditForVoid(tx, {
        tenantId: harness.tenantId,
        customerId,
        saleId: 'racc-sale-voidcredit',
        amount: 6_000,
        currencyCode: 'COP',
        createdBy: harness.adminId,
        note: 'Voided sale VTA-700001',
        now: '2026-07-12T15:00:00.000Z',
      });
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    expect(result.vouchers).toHaveLength(1);
    expect(result.vouchers[0]).toMatchObject({
      kind: 'void_store_credit',
      saleNumber: 'VTA-700001',
      localDate: '2026-07-12',
      customerTaxIdSnapshot: '900123456',
      total: 0,
      refundAmount: 0,
      lines: [],
      payments: [{ method: 'credit', destination: 'store_credit', amount: 6_000 }],
      paymentReconciled: true,
      taxReconciled: true,
    });

    const otherSite = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
      siteId: harness.siteBId,
    });
    expect(otherSite.vouchers).toEqual([]);
  });

  it('keeps a sale voided in a later period in its own period and reverses it on the void date', async () => {
    const harness = await seedHarness('void-later');
    const db = getDatabase();
    const customerId = 'racc-cust-void-later';
    await db.insert(customers).values({
      id: customerId,
      tenantId: harness.tenantId,
      name: 'Cliente Prueba',
    });
    await insertSale(harness, {
      id: 'racc-sale-void-later',
      saleNumber: 'VTA-810001',
      createdAt: '2026-06-15T15:00:00.000Z',
      cashSessionId: harness.sessionAId,
      status: 'voided',
      subtotal: 100,
      taxAmount: 27,
      total: 127,
      lines: [
        { id: 'racc-li-vl-a', taxKind: 'iva', taxRate: 19, taxAmount: 19, total: 119 },
        { id: 'racc-li-vl-b', taxKind: 'inc', taxRate: 8, taxAmount: 8, total: 108 },
      ],
      payments: [{ id: 'racc-pay-vl', method: 'cash', amount: 27 }],
    });
    const voidedAt = '2026-07-20T15:00:00.000Z';
    // The audited void is the event date; a later touch of the row must not move it.
    await db
      .update(sales)
      .set({ updatedAt: '2026-08-02T15:00:00.000Z' })
      .where(eq(sales.id, 'racc-sale-void-later'));
    db.transaction(tx => {
      writeAuditLog({
        tx: tx as unknown as typeof db,
        tenantId: harness.tenantId,
        actorId: harness.adminId,
        action: 'sale.void',
        resourceType: 'sale',
        resourceId: 'racc-sale-void-later',
        createdAt: voidedAt,
      });
      issueStoreCreditForVoid(tx, {
        tenantId: harness.tenantId,
        customerId,
        saleId: 'racc-sale-void-later',
        amount: 40,
        currencyCode: 'COP',
        createdBy: harness.adminId,
        note: 'Voided sale VTA-810001',
        now: voidedAt,
      });
    });
    await db.insert(fiscalDocuments).values({
      id: 'racc-fd-void-later',
      tenantId: harness.tenantId,
      source: 'void',
      sourceId: 'racc-sale-void-later',
      kind: 'NC',
      resolutionId: harness.resolutionId,
      consecutive: 2,
      documentNumber: 'NC-2',
      cufe: 'racc-cude-void-later',
      status: 'accepted',
      buyerTaxId: '900123456',
      buyerTaxIdTypeCode: '31',
      buyerCountryCode: 'CO',
      buyerName: 'Cliente Prueba',
      subtotal: 100,
      taxAmount: 27,
      discountAmount: 0,
      totalAmount: 127,
      currencyCode: 'COP',
      localeCode: 'es-CO',
      providerId: 'mock',
      emittedByUserId: harness.adminId,
      emittedAt: voidedAt,
      updatedAt: voidedAt,
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const june = await caller.reports.accounting.vouchers({ from: '2026-06-01', to: '2026-06-30' });
    expect(june.vouchers).toHaveLength(1);
    expect(june.vouchers[0]).toMatchObject({
      kind: 'sale',
      eventId: 'racc-sale-void-later',
      localDate: '2026-06-15',
      total: 127,
    });

    const july = await caller.reports.accounting.vouchers({ from: '2026-07-01', to: '2026-07-31' });
    expect(july.vouchers.map(voucher => voucher.kind)).toEqual(['void', 'void_store_credit']);
    const reversal = july.vouchers[0]!;
    const {
      kind: _saleKind,
      createdAt: _saleAt,
      localDate: _saleDay,
      ...saleBody
    } = june.vouchers[0]!;
    // The reversal carries the original sale's figures; the exporters flip the signs.
    expect(reversal).toMatchObject({
      ...saleBody,
      kind: 'void',
      createdAt: voidedAt,
      localDate: '2026-07-20',
      fiscalDocumentNumber: 'NC-2',
      fiscalCufe: 'racc-cude-void-later',
      fiscalStatus: 'accepted',
      taxReconciled: true,
      paymentReconciled: true,
    });
    expect(reversal.ivaAmount).toBe(19);
    expect(reversal.incAmount).toBe(8);
    expect(reversal.payments).toEqual([{ method: 'cash', amount: 27, destination: null }]);

    // Sale and void in one range cancel out: neither is exported, only the credit move.
    const both = await caller.reports.accounting.vouchers({ from: '2026-06-01', to: '2026-07-31' });
    expect(both.vouchers.map(voucher => voucher.kind)).toEqual(['void_store_credit']);

    const otherSite = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
      siteId: harness.siteBId,
    });
    expect(otherSite.vouchers).toEqual([]);
  });

  it('treats a void without its audit entry as same-day instead of trusting the row timestamp', async () => {
    const harness = await seedHarness('void-fallback');
    await insertSale(harness, {
      id: 'racc-sale-void-fallback',
      saleNumber: 'VTA-820001',
      createdAt: '2026-06-15T15:00:00.000Z',
      cashSessionId: harness.sessionAId,
      status: 'voided',
      subtotal: 50,
      taxAmount: 0,
      total: 50,
      lines: [{ id: 'racc-li-vf', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 50 }],
      payments: [{ id: 'racc-pay-vf', method: 'card', amount: 50 }],
    });
    // A reprint bumps updated_at long after the void; it must not date one.
    await getDatabase()
      .update(sales)
      .set({ updatedAt: '2026-07-05T15:00:00.000Z' })
      .where(eq(sales.id, 'racc-sale-void-fallback'));

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    for (const [from, to] of [
      ['2026-06-01', '2026-06-30'],
      ['2026-07-01', '2026-07-31'],
    ] as const) {
      expect((await caller.reports.accounting.vouchers({ from, to })).vouchers).toEqual([]);
    }
  });

  it('flags a header whose tax does not match its lines', async () => {
    const harness = await seedHarness('drift');
    await insertSale(harness, {
      id: 'racc-sale-drift',
      saleNumber: 'VTA-700001',
      createdAt: '2026-07-15T15:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      // Header claims 19 of tax while the single line carries none —
      // the sync-arrival / data-repair shape.
      taxAmount: 19,
      total: 119,
      lines: [{ id: 'racc-li-drift', taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 119 }],
    });

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    const voucher = result.vouchers.find(v => v.saleNumber === 'VTA-700001')!;
    expect(voucher.taxReconciled).toBe(false);
  });

  it('flags truncation past the limit without failing', async () => {
    const harness = await seedHarness('trunc');
    for (let index = 0; index < 3; index += 1) {
      await insertSale(harness, {
        id: `racc-sale-t${index}`,
        saleNumber: `VTA-30000${index}`,
        createdAt: `2026-07-1${index}T10:00:00.000Z`,
        cashSessionId: harness.sessionAId,
        subtotal: 10,
        taxAmount: 0,
        total: 10,
        lines: [{ id: `racc-li-t${index}`, taxKind: 'iva', taxRate: 0, taxAmount: 0, total: 10 }],
      });
    }
    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
      limit: 2,
    });
    expect(result.truncated).toBe(true);
    expect(result.vouchers).toHaveLength(2);
  });

  it('exposes roundingAdjustment on vouchers and defaults the PUC rounding account to 429581', async () => {
    const harness = await seedHarness('round-puc');
    const db = getDatabase();
    await insertSale(harness, {
      id: 'racc-sale-round',
      saleNumber: 'VTA-800001',
      createdAt: '2026-07-15T15:00:00.000Z',
      cashSessionId: harness.sessionAId,
      subtotal: 100,
      taxAmount: 19,
      total: 125,
      lines: [{ id: 'racc-li-round', taxKind: 'iva', taxRate: 19, taxAmount: 19, total: 119 }],
      payments: [{ id: 'racc-pay-round', method: 'cash', amount: 125 }],
    });
    await db
      .update(sales)
      .set({ roundingAdjustment: 6 })
      .where(eq(sales.id, 'racc-sale-round'))
      .run();

    const caller = appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));
    const accounts = await caller.reports.accounting.settings();
    expect(accounts.accounts.rounding).toBe('429581');

    const result = await caller.reports.accounting.vouchers({
      from: '2026-07-01',
      to: '2026-07-31',
    });
    const voucher = result.vouchers.find(v => v.saleNumber === 'VTA-800001');
    expect(voucher?.roundingAdjustment).toBe(6);
  });
});

describe('reports.accounting.vouchers con diferencias de transferencia', () => {
  type DifferenceKind = Extract<AccountingVoucher['kind'], `transfer_${string}`>;
  const BANK_DIRECTION: Record<DifferenceKind, 1 | -1> = {
    transfer_shortfall: -1,
    transfer_surplus: 1,
    transfer_shortfall_void: 1,
  };
  const includeTransferDifferences = true;
  const JUNE = { from: '2026-06-01', to: '2026-06-30', includeTransferDifferences };
  const JULY = { from: '2026-07-01', to: '2026-07-31', includeTransferDifferences };
  const AUGUST = { from: '2026-08-01', to: '2026-08-31', includeTransferDifferences };

  const adminCaller = (harness: Harness) =>
    appRouter.createCaller(buildCtx(harness.tenantId, harness.adminId, 'admin'));

  const isDifference = (
    voucher: AccountingVoucher
  ): voucher is AccountingVoucher & { kind: DifferenceKind } =>
    voucher.kind.startsWith('transfer_');

  /** Net transfer money the vouchers book, with each kind's bank direction applied. */
  const netTransfer = (vouchers: AccountingVoucher[]): number =>
    vouchers.reduce((sum, voucher) => {
      const direction = isDifference(voucher)
        ? BANK_DIRECTION[voucher.kind]
        : voucher.kind === 'sale'
          ? 1
          : -1;
      return voucher.payments
        .filter(payment => payment.method === 'transfer')
        .reduce((total, payment) => total + payment.amount * direction, sum);
    }, 0);

  async function insertTransferSale(
    harness: Harness,
    seed: {
      id: string;
      tenders: number[];
      createdAt?: string;
      status?: SaleSeed['status'];
      cashSessionId?: string;
    }
  ): Promise<{ saleId: string; saleNumber: string; tenderIds: string[] }> {
    const saleId = `racc-ts-${seed.id}`;
    const total = seed.tenders.reduce((sum, amount) => sum + amount, 0);
    const tenderIds = seed.tenders.map((_, index) => `racc-tp-${seed.id}-${index}`);
    await insertSale(harness, {
      id: saleId,
      saleNumber: `VTA-T-${seed.id}`,
      createdAt: seed.createdAt ?? '2026-06-15T15:00:00.000Z',
      cashSessionId: seed.cashSessionId ?? harness.sessionAId,
      status: seed.status ?? 'completed',
      subtotal: total,
      taxAmount: 0,
      total,
      lines: [{ id: `racc-tl-${seed.id}`, taxKind: 'iva', taxRate: 0, taxAmount: 0, total }],
      payments: seed.tenders.map((amount, index) => ({
        id: tenderIds[index]!,
        method: 'transfer',
        amount,
        confirmationStatus: 'pending',
      })),
    });
    return { saleId, saleNumber: `VTA-T-${seed.id}`, tenderIds };
  }

  function writeSaleAudit(
    harness: Harness,
    row: {
      id?: string;
      saleId: string;
      createdAt: string;
      action?: 'sale.void' | 'sale_payment.transfer_reconciliation_resolved';
      after?: Record<string, unknown>;
    }
  ): string {
    return getDatabase().transaction(tx =>
      writeAuditLog({
        tx: tx as unknown as ReturnType<typeof getDatabase>,
        ...(row.id ? { id: row.id } : {}),
        tenantId: harness.tenantId,
        actorId: harness.adminId,
        action: row.action ?? 'sale_payment.transfer_reconciliation_resolved',
        resourceType: 'sale',
        resourceId: row.saleId,
        ...(row.after ? { after: row.after } : {}),
        createdAt: row.createdAt,
      })
    );
  }

  const shortfall = (salePaymentId: string, amount: unknown) => ({
    salePaymentId,
    resolution: 'accept_shortfall',
    newStatus: 'manual_confirmed',
    shortfallAcceptedAmount: amount,
    surplusResolvedAmount: 0,
  });
  const surplusKept = (salePaymentId: string, amount: unknown) => ({
    salePaymentId,
    resolution: 'surplus_kept',
    newStatus: 'manual_confirmed',
    shortfallAcceptedAmount: 0,
    surplusResolvedAmount: amount,
  });

  /** What each resolution books. A new resolution does not compile until it is decided here. */
  const ACCOUNTING_BY_RESOLUTION: Record<
    TransferReconciliationResolution,
    {
      tender: number;
      deposit: number | null;
      event: { kind: DifferenceKind; amount: number } | null;
      /** Null when no money was confirmed, so the export makes no promise about the bank. */
      netBank: number | null;
    }
  > = {
    accept_shortfall: {
      tender: 200_000,
      deposit: 150_000,
      event: { kind: 'transfer_shortfall', amount: 50_000 },
      netBank: 150_000,
    },
    surplus_kept: {
      tender: 100_000,
      deposit: 110_000,
      event: { kind: 'transfer_surplus', amount: 10_000 },
      netBank: 110_000,
    },
    surplus_refunded: { tender: 100_000, deposit: 110_000, event: null, netBank: 100_000 },
    reject: { tender: 40_000, deposit: null, event: null, netBank: null },
    void_deposit: { tender: 60_000, deposit: 30_000, event: null, netBank: null },
  };

  /** Runs the real services, so the test reads the payload production writes. */
  async function depositAndResolve(
    harness: Harness,
    args: {
      saleId: string;
      tenderId: string;
      deposit: number | null;
      resolution: TransferReconciliationResolution;
    }
  ): Promise<void> {
    const db = getDatabase();
    if (args.deposit === null) {
      await db
        .update(salePayments)
        .set({ confirmationStatus: 'needs_reconciliation' })
        .where(eq(salePayments.id, args.tenderId));
    } else {
      registerManualDeposit(db, {
        tenantId: harness.tenantId,
        siteId: harness.siteAId,
        actorId: harness.adminId,
        saleId: args.saleId,
        salePaymentId: args.tenderId,
        verifiedAmount: args.deposit,
        reference: null,
        valueDate: null,
        note: null,
        idempotencyKey: `dep-${args.tenderId}`,
      });
    }
    await adminCaller(harness).payments.resolveTransferReconciliation({
      siteId: harness.siteAId,
      saleId: args.saleId,
      salePaymentId: args.tenderId,
      resolution: args.resolution,
      note: 'Resolución de prueba',
      idempotencyKey: `res-${args.tenderId}`,
      ...(args.resolution === 'void_deposit' ? { voidDepositKey: `dep-${args.tenderId}` } : {}),
    });
  }

  it.each(Object.entries(ACCOUNTING_BY_RESOLUTION))(
    'contabiliza la resolución %s sin tocar el comprobante de la venta',
    async (resolution, expected) => {
      const harness = await seedHarness(`tr-${resolution}`);
      const from = calendarDayInTimeZone(new Date(), 'America/Bogota');
      const { saleId, tenderIds } = await insertTransferSale(harness, {
        id: resolution,
        tenders: [expected.tender],
        createdAt: new Date().toISOString(),
      });
      const caller = adminCaller(harness);
      const range = () => ({
        from,
        to: calendarDayInTimeZone(new Date(), 'America/Bogota'),
        includeTransferDifferences,
      });
      const before = await caller.reports.accounting.vouchers(range());

      await depositAndResolve(harness, {
        saleId,
        tenderId: tenderIds[0]!,
        deposit: expected.deposit,
        resolution: resolution as TransferReconciliationResolution,
      });

      const { vouchers } = await caller.reports.accounting.vouchers(range());
      expect(vouchers.filter(voucher => voucher.kind === 'sale')).toEqual(before.vouchers);
      expect(
        vouchers
          .filter(isDifference)
          .map(({ kind, payments }) => ({ kind, amount: payments[0]?.amount }))
      ).toEqual(expected.event ? [expected.event] : []);
      if (expected.netBank !== null) expect(netTransfer(vouchers)).toBe(expected.netBank);
    }
  );

  it('coincide con lo confirmado en el cierre del día cuando se acepta un faltante', async () => {
    const harness = await seedHarness('tr-close');
    const { saleId, tenderIds } = await insertTransferSale(harness, {
      id: 'close',
      tenders: [200_000],
      createdAt: new Date().toISOString(),
    });
    const date = calendarDayInTimeZone(new Date(), 'America/Bogota');
    await depositAndResolve(harness, {
      saleId,
      tenderId: tenderIds[0]!,
      deposit: 150_000,
      resolution: 'accept_shortfall',
    });

    const close = await computeComprehensiveDayCloseReport(getDatabase(), {
      tenantId: harness.tenantId,
      date,
    });
    const { vouchers } = await adminCaller(harness).reports.accounting.vouchers({
      from: date,
      to: date,
      includeTransferDifferences,
    });
    expect(close.transferConfirmations?.confirmed).toBe(150_000);
    expect(netTransfer(vouchers)).toBe(close.transferConfirmations?.confirmed);
  });

  it('fecha la diferencia en la resolución y no cambia el mes de la venta', async () => {
    const harness = await seedHarness('tr-period');
    const { saleId, saleNumber, tenderIds } = await insertTransferSale(harness, {
      id: 'period',
      tenders: [200_000],
    });
    const caller = adminCaller(harness);
    const juneBefore = await caller.reports.accounting.vouchers(JUNE);
    expect(juneBefore.vouchers).toHaveLength(1);

    // Bogotá is UTC-5: already 1 August in UTC, still 31 July for the tenant.
    const resolvedAt = '2026-08-01T03:30:00.000Z';
    const eventId = writeSaleAudit(harness, {
      saleId,
      createdAt: resolvedAt,
      after: shortfall(tenderIds[0]!, 50_000),
    });

    expect(await caller.reports.accounting.vouchers(JUNE)).toEqual(juneBefore);
    expect((await caller.reports.accounting.vouchers(AUGUST)).vouchers).toEqual([]);
    const july = await caller.reports.accounting.vouchers(JULY);
    expect(july.vouchers).toEqual([
      {
        kind: 'transfer_shortfall',
        eventId,
        saleNumber,
        createdAt: resolvedAt,
        localDate: '2026-07-31',
        siteNameSnapshot: 'Sede A',
        customerNameSnapshot: 'Cliente Prueba',
        customerTaxIdSnapshot: '900123456',
        currencyCode: 'COP',
        subtotal: 0,
        discountAmount: 0,
        taxAmount: 0,
        tipAmount: 0,
        serviceChargeAmount: 0,
        roundingAdjustment: 0,
        total: 0,
        ivaAmount: 0,
        incAmount: 0,
        lines: [],
        payments: [{ method: 'transfer', destination: null, amount: 50_000 }],
        fiscalDocumentNumber: null,
        fiscalCufe: null,
        fiscalStatus: null,
        refundAmount: 0,
        taxReconciled: true,
        paymentReconciled: true,
      },
    ]);
  });

  it('revierte el faltante al anular la venta y conserva el sobrante', async () => {
    const harness = await seedHarness('tr-void');
    const { saleId, tenderIds } = await insertTransferSale(harness, {
      id: 'void',
      tenders: [200_000, 100_000, 80_000],
      status: 'voided',
    });
    const [first, second, third] = tenderIds as [string, string, string];
    const resolvedAt = '2026-07-10T15:00:00.000Z';
    const voidedAt = '2026-08-20T15:00:00.000Z';
    // Written against id order to prove one void sorts its reversals by event id.
    writeSaleAudit(harness, {
      id: 'racc-tv-b',
      saleId,
      createdAt: resolvedAt,
      after: shortfall(second, 30_000.555),
    });
    writeSaleAudit(harness, {
      id: 'racc-tv-a',
      saleId,
      createdAt: resolvedAt,
      after: shortfall(first, 50_000),
    });
    writeSaleAudit(harness, {
      id: 'racc-tv-c',
      saleId,
      createdAt: resolvedAt,
      after: surplusKept(third, 7_000),
    });
    writeSaleAudit(harness, { saleId, createdAt: voidedAt, action: 'sale.void' });

    const caller = adminCaller(harness);
    const events = async (range: { from: string; to: string }) =>
      (await caller.reports.accounting.vouchers(range)).vouchers.map(voucher => [
        voucher.kind,
        voucher.eventId,
        voucher.localDate,
        voucher.payments.reduce((sum, payment) => sum + payment.amount, 0),
      ]);

    expect(await events(JULY)).toEqual([
      ['transfer_shortfall', 'racc-tv-a', '2026-07-10', 50_000],
      ['transfer_shortfall', 'racc-tv-b', '2026-07-10', 30_000.56],
      ['transfer_surplus', 'racc-tv-c', '2026-07-10', 7_000],
    ]);
    expect(await events(AUGUST)).toEqual([
      ['transfer_shortfall_void', 'racc-tv-a', '2026-08-20', 50_000],
      ['transfer_shortfall_void', 'racc-tv-b', '2026-08-20', 30_000.56],
      ['void', saleId, '2026-08-20', 380_000],
    ]);

    // Resolved and voided in one range: the shortfalls cancel out, the kept surplus stays.
    expect(await events({ ...JULY, to: AUGUST.to })).toEqual([
      ['transfer_surplus', 'racc-tv-c', '2026-07-10', 7_000],
      ['void', saleId, '2026-08-20', 380_000],
    ]);

    const everyMonth = (
      await Promise.all(
        [JUNE, JULY, AUGUST].map(range => caller.reports.accounting.vouchers(range))
      )
    ).flatMap(result => result.vouchers);
    expect(netTransfer(everyMonth)).toBe(7_000);
  });

  it('ignora resoluciones de otra empresa, de otra sede o de pagos que la venta ya no tiene', async () => {
    const harness = await seedHarness('tr-scope');
    const other = await seedHarness('tr-foreign');
    const { saleId, tenderIds } = await insertTransferSale(harness, {
      id: 'scope',
      tenders: [200_000],
    });
    const parked = await insertTransferSale(harness, {
      id: 'parked',
      tenders: [90_000],
      status: 'draft',
    });
    const resolvedAt = '2026-07-10T15:00:00.000Z';
    // Completing a draft replaces its tenders, so an earlier resolution names a dead one.
    writeSaleAudit(harness, {
      saleId,
      createdAt: resolvedAt,
      after: shortfall('racc-tp-replaced', 40_000),
    });
    writeSaleAudit(harness, {
      saleId: parked.saleId,
      createdAt: resolvedAt,
      after: shortfall(parked.tenderIds[0]!, 10_000),
    });
    writeSaleAudit(other, {
      saleId,
      createdAt: resolvedAt,
      after: shortfall(tenderIds[0]!, 60_000),
    });
    const caller = adminCaller(harness);
    expect((await caller.reports.accounting.vouchers(JULY)).vouchers).toEqual([]);
    expect((await adminCaller(other).reports.accounting.vouchers(JULY)).vouchers).toEqual([]);

    writeSaleAudit(harness, {
      saleId,
      createdAt: resolvedAt,
      after: surplusKept(tenderIds[0]!, 5_000),
    });
    const bySite = async (siteId: string) =>
      (await caller.reports.accounting.vouchers({ ...JULY, siteId })).vouchers.map(
        voucher => voucher.kind
      );
    expect(await bySite(harness.siteAId)).toEqual(['transfer_surplus']);
    expect(await bySite(harness.siteBId)).toEqual([]);
  });

  it('descarta evidencia borrada o ilegible sin ocultar las diferencias válidas', async () => {
    const harness = await seedHarness('tr-corrupt');
    const { saleId, tenderIds } = await insertTransferSale(harness, {
      id: 'corrupt',
      tenders: [200_000, 100_000],
    });
    const [first, second] = tenderIds as [string, string];
    const { shortfallAcceptedAmount: _missing, ...withoutAmount } = shortfall(first, 0);
    [
      withoutAmount,
      shortfall(first, '50000'),
      shortfall(first, -5),
      surplusKept(first, null),
      { ...shortfall(first, 5), resolution: 'desconocida' },
    ].forEach((after, index) =>
      writeSaleAudit(harness, { saleId, createdAt: `2026-07-0${index + 1}T15:00:00.000Z`, after })
    );
    const redacted = writeSaleAudit(harness, {
      saleId,
      createdAt: '2026-07-07T15:00:00.000Z',
      after: shortfall(first, 50_000),
    });
    getDatabase().transaction(tx =>
      redactAuditLogPayloads({
        tx: tx as unknown as ReturnType<typeof getDatabase>,
        tenantId: harness.tenantId,
        ids: [redacted],
        redactedAt: '2026-07-08T15:00:00.000Z',
      })
    );
    writeSaleAudit(harness, {
      id: 'racc-tc-1',
      saleId,
      createdAt: '2026-07-20T15:00:00.000Z',
      after: shortfall(first, 50_000),
    });
    writeSaleAudit(harness, {
      id: 'racc-tc-2',
      saleId,
      createdAt: '2026-07-21T15:00:00.000Z',
      after: surplusKept(second, 9_000),
    });

    const read = async (limit: number) => {
      const result = await adminCaller(harness).reports.accounting.vouchers({ ...JULY, limit });
      return { truncated: result.truncated, ids: result.vouchers.map(voucher => voucher.eventId) };
    };
    expect(await read(2)).toEqual({ truncated: false, ids: ['racc-tc-1', 'racc-tc-2'] });
    expect(await read(1)).toEqual({ truncated: true, ids: ['racc-tc-1'] });
  });

  it('avisa qué ventas perdieron el detalle de su resolución por la retención de auditoría', async () => {
    const harness = await seedHarness('tr-retention');
    const other = await seedHarness('tr-retention-b');
    const db = getDatabase();
    for (const { tenantId } of [harness, other]) {
      await db
        .update(tenants)
        .set({ settings: { dataRetention: { operationalAuditDays: 365 } } })
        .where(eq(tenants.id, tenantId));
    }
    const resolvedAt = '2025-07-10T15:00:00.000Z';
    const seed = async (owner: Harness, id: string, status: SaleSeed['status']) => {
      const sale = await insertTransferSale(owner, {
        id,
        tenders: [200_000, 100_000],
        createdAt: '2025-06-15T15:00:00.000Z',
        status,
      });
      writeSaleAudit(owner, {
        saleId: sale.saleId,
        createdAt: resolvedAt,
        after: shortfall(sale.tenderIds[0]!, 50_000),
      });
      return sale;
    };
    await seed(harness, 'ret-kept', 'completed');
    const voided = await seed(harness, 'ret-void', 'voided');
    await seed(other, 'ret-foreign', 'completed');
    writeSaleAudit(harness, {
      saleId: voided.saleId,
      createdAt: '2026-08-20T15:00:00.000Z',
      action: 'sale.void',
    });

    const caller = adminCaller(harness);
    const RESOLVED = { from: '2025-07-01', to: '2025-07-31', includeTransferDifferences };
    const read = async (range: typeof RESOLVED & { siteId?: string }) => {
      const result = await caller.reports.accounting.vouchers(range);
      return {
        kinds: result.vouchers.map(voucher => voucher.kind),
        erased: result.erasedTransferResolutions,
      };
    };
    expect(await read(RESOLVED)).toEqual({
      kinds: ['transfer_shortfall', 'transfer_shortfall'],
      erased: [],
    });
    expect(await read(AUGUST)).toEqual({ kinds: ['transfer_shortfall_void', 'void'], erased: [] });

    for (const { tenantId } of [harness, other]) {
      await runDataRetentionSweep(db, tenantId, new Date('2026-08-15T00:00:00.000Z'));
    }

    expect(await read(RESOLVED)).toEqual({
      kinds: [],
      erased: ['VTA-T-ret-kept', 'VTA-T-ret-void'],
    });
    // The void still credits the full tender, so its missing reversal must be announced.
    expect(await read(AUGUST)).toEqual({ kinds: ['void'], erased: ['VTA-T-ret-void'] });
    expect(await read({ ...RESOLVED, siteId: harness.siteBId })).toEqual({ kinds: [], erased: [] });
    expect(await read(JUNE)).toEqual({ kinds: [], erased: [] });
  });

  it('no entrega diferencias a un cliente que no las pide', async () => {
    const harness = await seedHarness('tr-client');
    const { saleId, tenderIds } = await insertTransferSale(harness, {
      id: 'client',
      tenders: [200_000],
      createdAt: '2026-07-05T15:00:00.000Z',
    });
    writeSaleAudit(harness, {
      saleId,
      createdAt: '2026-07-10T15:00:00.000Z',
      after: shortfall(tenderIds[0]!, 50_000),
    });
    const caller = adminCaller(harness);
    const kinds = async (range: { from: string; to: string }) =>
      (await caller.reports.accounting.vouchers(range)).vouchers.map(voucher => voucher.kind);

    expect(await kinds({ from: JULY.from, to: JULY.to })).toEqual(['sale']);
    expect(await kinds(JULY)).toEqual(['sale', 'transfer_shortfall']);
  });
});
