import { and, eq, inArray } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  companies,
  paymentOutbox,
  salePayments,
  sales,
  sites,
  tenants,
  users,
} from '../db/schema.js';
import { createServer, type PuntovivoServer } from '../index.js';
import { countPaymentOutboxFailures } from '../services/operations/attention.js';
import {
  accumulateSaleDeposits,
  listPendingTransfers,
} from '../services/payments/transfer-reconciliation.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';

let server: PuntovivoServer;
let tenantId: string;
let otherTenantId: string;
let userId: string;
let siteId: string;
let otherTenantSiteId: string;
let cashSessionId: string;
let destinationId: string;

type Role = 'admin' | 'manager' | 'cashier' | 'viewer';

function ctxFor(role: Role, tenant = tenantId, site = siteId): Context {
  const user = { id: userId, email: 'admin@localhost', role, tenantId: tenant };
  return {
    req: { server: server.app, headers: {}, user: { userId, ...user } } as never,
    res: {} as Context['res'],
    db: getDatabase(),
    user,
    tenantId: tenant,
    siteId: site,
  } as Context;
}

const as = (role: Role, tenant?: string, site?: string) =>
  appRouter.createCaller(ctxFor(role, tenant, site));

function seedSaleWithTransfer(
  opts: {
    amount?: number;
    saleStatus?: 'completed' | 'voided' | 'cancelled';
    confirmationStatus?:
      | 'pending'
      | 'customer_reported'
      | 'needs_reconciliation'
      | 'manual_confirmed'
      | 'provider_confirmed';
    reference?: string | null;
  } = {}
) {
  const db = getDatabase();
  const now = new Date().toISOString();
  const amount = opts.amount ?? 100_000;
  const saleId = nanoid();
  const salePaymentId = nanoid();
  db.insert(sales)
    .values({
      id: saleId,
      tenantId,
      cashSessionId,
      saleNumber: `TR-${nanoid(6)}`,
      status: opts.saleStatus ?? 'completed',
      paymentStatus: 'paid',
      subtotal: amount,
      total: amount,
      createdBy: userId,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  db.insert(salePayments)
    .values({
      id: salePaymentId,
      tenantId,
      saleId,
      method: 'transfer',
      amount,
      reference: opts.reference ?? 'REG-REF-1',
      confirmationStatus: opts.confirmationStatus ?? 'customer_reported',
      createdAt: now,
    })
    .run();
  return { saleId, salePaymentId };
}

/** Move the recorded deposits of these sales to one instant, isolating a window. */
function pinDeposits(saleIds: string[], at: string) {
  getDatabase()
    .update(auditLogs)
    .set({ createdAt: at })
    .where(
      and(
        eq(auditLogs.tenantId, tenantId),
        eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed'),
        inArray(auditLogs.resourceId, saleIds)
      )
    )
    .run();
}

describe('payments transfer reconciliation router procedures', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const user = db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!user) throw new Error('Expected seeded administrator');
    tenantId = user.tenantId;
    userId = user.id;

    const site = db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!site) throw new Error('Expected active site');
    siteId = site.id;

    const now = new Date().toISOString();
    cashSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: cashSessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja 1',
        status: 'open',
        openingFloat: 0,
        openingCountDenominations: [],
        expectedBalance: 0,
        openedAt: now,
      })
      .run();

    const destinations = await as('admin').transferDestinations.set({
      siteId,
      kind: 'nequi',
      account: '+57 310 555 0199',
    });
    destinationId = destinations[0]!.id;

    otherTenantId = nanoid();
    const otherCompanyId = nanoid();
    otherTenantSiteId = nanoid();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Other Tenant',
        slug: `other-${nanoid(6)}`,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(companies)
      .values({
        id: otherCompanyId,
        tenantId: otherTenantId,
        name: 'Other Co',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(sites)
      .values({
        id: otherTenantSiteId,
        tenantId: otherTenantId,
        companyId: otherCompanyId,
        name: 'Other Site',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  });

  afterAll(async () => {
    await server.close();
  });

  it('enforces role gates across pendingTransfers, transferReconciliation and registerManualDeposit', async () => {
    const { saleId, salePaymentId } = seedSaleWithTransfer();

    await expect(as('viewer').payments.pendingTransfers({ siteId })).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
    await expect(as('viewer').payments.transferReconciliation({ siteId })).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
    await expect(
      as('viewer').payments.registerManualDeposit({
        siteId,
        saleId,
        salePaymentId,
        verifiedAmount: 100_000,
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    await expect(as('cashier').payments.pendingTransfers({ siteId })).resolves.toEqual(
      expect.arrayContaining([expect.objectContaining({ salePaymentId })])
    );
    await expect(as('cashier').payments.transferReconciliation({ siteId })).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
    await expect(
      as('cashier').payments.registerManualDeposit({
        siteId,
        saleId,
        salePaymentId,
        verifiedAmount: 100_000,
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    const managerRead = await as('manager').payments.transferReconciliation({ siteId });
    expect(managerRead.rows.some(row => row.salePaymentId === salePaymentId)).toBe(true);

    const depositResult = await as('manager').payments.registerManualDeposit({
      siteId,
      saleId,
      salePaymentId,
      verifiedAmount: 100_000,
      reference: 'BANK-MGR-1',
    });
    expect(depositResult).toEqual({
      appliedAmount: 100_000,
      surplusAmount: 0,
      status: 'manual_confirmed',
    });

    // Overwriting reference must preserve the previous reference in audit_logs.before.
    const auditRow = getDatabase()
      .select({ before: auditLogs.before })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceType, 'sale'),
          eq(auditLogs.resourceId, saleId)
        )
      )
      .get();
    expect(auditRow?.before).toMatchObject({ reference: 'REG-REF-1' });
  });

  it('enforces tenant and site isolation on all three procedures', async () => {
    const { saleId, salePaymentId } = seedSaleWithTransfer();

    await expect(
      as('admin').payments.pendingTransfers({ siteId: otherTenantSiteId })
    ).rejects.toThrow(/site|not found/i);
    await expect(
      as('admin').payments.transferReconciliation({ siteId: otherTenantSiteId })
    ).rejects.toThrow(/site|not found/i);
    await expect(
      as('admin').payments.registerManualDeposit({
        siteId: otherTenantSiteId,
        saleId,
        salePaymentId,
        verifiedAmount: 50_000,
      })
    ).rejects.toThrow(/site|not found/i);

    const otherTenantRows = await as(
      'admin',
      otherTenantId,
      otherTenantSiteId
    ).payments.pendingTransfers({ siteId: otherTenantSiteId });
    expect(otherTenantRows).toEqual([]);
  });

  it('returns linked presentationId on rows and exact server presentationCounters past 20 outbox rows', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const { saleId, salePaymentId } = seedSaleWithTransfer({ amount: 45_000 });
    const unlinkedSale = seedSaleWithTransfer({ amount: 55_000 });

    const presentation = await as('cashier').payments.startPresentation({
      siteId,
      destinationId,
      amount: 45_000,
      idempotencyKey: nanoid(),
    });
    await as('cashier').payments.linkPresentation({
      presentationId: presentation.id,
      siteId,
      amount: 45_000,
      saleId,
      salePaymentId,
    });

    // Seed 25 charge rows so a 20-row peekOutbox window would truncate.
    for (let i = 0; i < 25; i += 1) {
      db.insert(paymentOutbox)
        .values({
          id: nanoid(),
          tenantId,
          railId: 'wompi',
          kind: 'charge',
          status: 'settled',
          amount: 10_000,
          currencyCode: 'COP',
          reference: `CHG-${i}`,
          payload: { source: 'worker' },
          createdAt: now,
          updatedAt: now,
        })
        .run();
    }

    // Seed an expired unlinked presentation and an admin-closed unlinked presentation.
    const expiredId = nanoid();
    const closedId = nanoid();
    db.insert(paymentOutbox)
      .values([
        {
          id: expiredId,
          tenantId,
          railId: 'static_qr',
          kind: 'presentation',
          status: 'timeout',
          salePaymentId: null,
          amount: 20_000,
          currencyCode: 'COP',
          reference: `EXP-${nanoid(4)}`,
          payload: { source: 'register', siteId },
          createdAt: now,
          updatedAt: now,
        },
        {
          id: closedId,
          tenantId,
          railId: 'static_qr',
          kind: 'presentation',
          status: 'closed_admin',
          salePaymentId: null,
          amount: 25_000,
          currencyCode: 'COP',
          reference: `CLS-${nanoid(4)}`,
          payload: { source: 'register', siteId },
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    const recon = await as('admin').payments.transferReconciliation({ siteId });
    const linkedRow = recon.rows.find(row => row.salePaymentId === salePaymentId);
    const unlinkedRow = recon.rows.find(row => row.salePaymentId === unlinkedSale.salePaymentId);
    expect(linkedRow?.presentationId).toBe(presentation.id);
    expect(unlinkedRow?.presentationId).toBeNull();
    expect(recon.presentationCounters.expired).toBeGreaterThanOrEqual(1);
    expect(recon.presentationCounters.unlinked).toBeGreaterThanOrEqual(2);
  });

  it('excludes voided and cancelled sales from queues, counters, deposits and presentation links', async () => {
    const voided = seedSaleWithTransfer({ saleStatus: 'voided', amount: 30_000 });
    const cancelled = seedSaleWithTransfer({ saleStatus: 'cancelled', amount: 30_000 });

    const recon = await as('admin').payments.transferReconciliation({ siteId });
    expect(recon.rows.some(row => row.salePaymentId === voided.salePaymentId)).toBe(false);
    expect(recon.rows.some(row => row.salePaymentId === cancelled.salePaymentId)).toBe(false);

    await expect(
      as('admin').payments.registerManualDeposit({
        siteId,
        saleId: voided.saleId,
        salePaymentId: voided.salePaymentId,
        verifiedAmount: 30_000,
      })
    ).rejects.toThrow(/voided or cancelled/i);

    await expect(
      as('admin').payments.registerManualDeposit({
        siteId,
        saleId: cancelled.saleId,
        salePaymentId: cancelled.salePaymentId,
        verifiedAmount: 30_000,
      })
    ).rejects.toThrow(/voided or cancelled/i);

    const presentation = await as('cashier').payments.startPresentation({
      siteId,
      destinationId,
      amount: 30_000,
      idempotencyKey: nanoid(),
    });
    await expect(
      as('cashier').payments.linkPresentation({
        presentationId: presentation.id,
        siteId,
        amount: 30_000,
        saleId: voided.saleId,
        salePaymentId: voided.salePaymentId,
      })
    ).rejects.toThrow(/voided or cancelled/i);
  });

  it('keeps accumulateSaleDeposits aligned with listPendingTransfers after provider confirmation', async () => {
    const db = getDatabase();
    const { saleId, salePaymentId } = seedSaleWithTransfer({ amount: 100_000 });

    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId,
      salePaymentId,
      verifiedAmount: 40_000,
      reference: 'PARTIAL-1',
    });

    db.update(salePayments)
      .set({ confirmationStatus: 'provider_confirmed', confirmationSource: 'provider_api' })
      .where(and(eq(salePayments.id, salePaymentId), eq(salePayments.tenantId, tenantId)))
      .run();

    const pendingView = listPendingTransfers(db, {
      tenantId,
      siteId,
      status: 'provider_confirmed',
    }).find(row => row.salePaymentId === salePaymentId);
    const saleView = accumulateSaleDeposits(db, {
      tenantId,
      saleId,
      tenders: [{ id: salePaymentId, amount: 100_000, confirmationStatus: 'provider_confirmed' }],
    }).get(salePaymentId);

    expect(pendingView?.appliedAmount).toBe(100_000);
    expect(saleView?.appliedAmount).toBe(100_000);
    expect(saleView?.surplusAmount).toBe(0);
    expect(saleView?.remainingAmount).toBe(0);
  });

  it('keeps refund outbox rows visible to attention, retryOutbox and markSettled while excluding presentations', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const refundId = nanoid();
    const presentationId = nanoid();

    db.insert(paymentOutbox)
      .values([
        {
          id: refundId,
          tenantId,
          railId: 'wompi',
          kind: 'refund',
          status: 'dead_letter',
          amount: 15_000,
          currencyCode: 'COP',
          reference: `REF-${nanoid(4)}`,
          payload: { source: 'worker' },
          createdAt: now,
          updatedAt: now,
        },
        {
          id: presentationId,
          tenantId,
          railId: 'static_qr',
          kind: 'presentation',
          status: 'timeout',
          amount: 15_000,
          currencyCode: 'COP',
          reference: `PRES-${nanoid(4)}`,
          payload: { source: 'register', siteId },
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    const failures = await countPaymentOutboxFailures(db, tenantId);
    expect(failures).toBeGreaterThanOrEqual(1);

    await expect(as('admin').payments.retryOutbox({ outboxId: refundId })).resolves.toMatchObject({
      outboxId: refundId,
      status: 'queued',
    });
    await expect(
      as('admin').payments.markSettled({ outboxId: refundId, providerTransactionId: 'ref-tx-1' })
    ).resolves.toMatchObject({ outboxId: refundId, status: 'settled' });

    await expect(as('admin').payments.retryOutbox({ outboxId: presentationId })).rejects.toThrow(
      /retried|not retriable/i
    );
    await expect(as('admin').payments.markSettled({ outboxId: presentationId })).rejects.toThrow(
      /not found/i
    );
  });

  it('computes exact server depositMetrics separating multi-deposit tenders from single overpayments and counting dead-tender money', async () => {
    const windowStart = new Date(Date.now() + 60_000).toISOString();
    const db = getDatabase();

    // 1) Two deposits that settle a 100k tender -> counts in partialOrMultipleDeposits only.
    const multi = seedSaleWithTransfer({ amount: 100_000 });
    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId: multi.saleId,
      salePaymentId: multi.salePaymentId,
      verifiedAmount: 40_000,
    });
    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId: multi.saleId,
      salePaymentId: multi.salePaymentId,
      verifiedAmount: 60_000,
    });

    // 2) Single overpayment (115k on 100k) -> counts in excessTenders + 15k unapplied, NOT partialOrMultipleDeposits.
    const over = seedSaleWithTransfer({ amount: 100_000 });
    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId: over.saleId,
      salePaymentId: over.salePaymentId,
      verifiedAmount: 115_000,
    });

    // 3) Deposit recorded against a rejected dead tender -> counts in excessTenders + 25k unapplied.
    const dead = seedSaleWithTransfer({ amount: 25_000 });
    db.update(salePayments)
      .set({ confirmationStatus: 'rejected' })
      .where(and(eq(salePayments.id, dead.salePaymentId), eq(salePayments.tenantId, tenantId)))
      .run();
    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId: dead.saleId,
      salePaymentId: dead.salePaymentId,
      verifiedAmount: 25_000,
    });

    // Pin the deposits of the three sales into a clean isolated time window.
    pinDeposits([multi.saleId, over.saleId, dead.saleId], windowStart);

    const recon = await as('admin').payments.transferReconciliation({
      siteId,
      countersFrom: windowStart,
      countersTo: windowStart,
    });
    expect(recon.depositMetrics).toEqual({
      partialOrMultipleDeposits: 1,
      excessTenders: 2,
      unappliedAmount: 40_000,
    });
  });

  it('bounds the header counters by countersFrom while the rows keep older pending tenders', async () => {
    const db = getDatabase();
    const windowStart = new Date(Date.now() + 10 * 60_000).toISOString();
    const older = seedSaleWithTransfer({ confirmationStatus: 'pending' });
    const today = seedSaleWithTransfer({ confirmationStatus: 'customer_reported' });
    db.update(salePayments)
      .set({ createdAt: '2020-01-01T00:00:00.000Z' })
      .where(and(eq(salePayments.id, older.salePaymentId), eq(salePayments.tenantId, tenantId)))
      .run();
    db.update(salePayments)
      .set({ createdAt: windowStart })
      .where(and(eq(salePayments.id, today.salePaymentId), eq(salePayments.tenantId, tenantId)))
      .run();

    const before = await as('admin').payments.transferReconciliation({
      siteId,
      countersFrom: windowStart,
    });
    await as('cashier').payments.startPresentation({
      siteId,
      destinationId,
      amount: 12_000,
      idempotencyKey: nanoid(),
    });

    const recon = await as('admin').payments.transferReconciliation({
      siteId,
      countersFrom: windowStart,
      limit: 200,
    });

    expect(recon.counters).toEqual({ customer_reported: 1 });
    expect(recon.rows.map(row => row.salePaymentId)).toContain(older.salePaymentId);
    // A QR shown before the window is still on screen, so it counts as open.
    expect(recon.presentationCounters.open).toBe(before.presentationCounters.open + 1);
    expect(recon.presentationCounters.open).toBe(
      (await as('cashier').payments.openPresentations({ siteId })).length
    );
  });

  it('windows depositMetrics by when the deposit was recorded and skips provider-confirmed tenders', async () => {
    const db = getDatabase();
    const windowStart = new Date(Date.now() + 20 * 60_000).toISOString();

    // A sale from long ago whose partial deposit arrives inside the window.
    const older = seedSaleWithTransfer({ amount: 100_000 });
    db.update(salePayments)
      .set({ createdAt: '2020-01-01T00:00:00.000Z' })
      .where(and(eq(salePayments.id, older.salePaymentId), eq(salePayments.tenantId, tenantId)))
      .run();
    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId: older.saleId,
      salePaymentId: older.salePaymentId,
      verifiedAmount: 40_000,
    });

    // An overpaid tender the provider later confirmed: settled in full, no surplus.
    const provider = seedSaleWithTransfer({ amount: 100_000 });
    await as('admin').payments.registerManualDeposit({
      siteId,
      saleId: provider.saleId,
      salePaymentId: provider.salePaymentId,
      verifiedAmount: 115_000,
    });
    db.update(salePayments)
      .set({ confirmationStatus: 'provider_confirmed' })
      .where(and(eq(salePayments.id, provider.salePaymentId), eq(salePayments.tenantId, tenantId)))
      .run();

    pinDeposits([older.saleId, provider.saleId], windowStart);

    const recon = await as('admin').payments.transferReconciliation({
      siteId,
      countersFrom: windowStart,
      countersTo: windowStart,
    });
    expect(recon.depositMetrics).toEqual({
      partialOrMultipleDeposits: 1,
      excessTenders: 0,
      unappliedAmount: 0,
    });
  });
});
