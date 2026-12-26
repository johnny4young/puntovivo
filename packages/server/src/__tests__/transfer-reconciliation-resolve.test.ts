import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  companies,
  inventoryBalances,
  products,
  salePayments,
  sales,
  sequentials,
  sites,
  tenantLocaleSettings,
  tenants,
  units,
  unitXProduct,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { ServerErrorWithCode } from '../lib/errorCodes.js';
import {
  accumulateSaleDeposits,
  listPendingTransfers,
  registerManualDeposit,
  transferDepositMetrics,
} from '../services/payments/transfer-reconciliation.js';
import { createCriticalCommandFixture } from './utils/criticalCommandFixture.js';
import { assertTenantDbConsistency } from './utils/tenantDbConsistency.js';

function errorCodeOf(error: unknown): string | undefined {
  if (error && typeof error === 'object' && 'cause' in error) {
    const cause = (error as { cause?: unknown }).cause;
    if (cause instanceof ServerErrorWithCode) return cause.errorCode;
  }
  return undefined;
}

describe('payments.resolveTransferReconciliation', () => {
  let server: PuntovivoServer;
  const tenantId = 'tenant-resolve-1';
  const otherTenantId = 'tenant-resolve-2';
  const siteA = 'site-resolve-a';
  const siteB = 'site-resolve-b';
  const sessionA = 'session-resolve-a';
  const managerId = 'user-resolve-mgr';
  const cashierId = 'user-resolve-cashier';
  const viewerId = 'user-resolve-viewer';
  const otherMgrId = 'user-resolve-other-mgr';

  function caller(args: {
    tenant?: string;
    userId: string;
    role: 'admin' | 'manager' | 'cashier' | 'viewer';
    siteId?: string | null;
  }) {
    const ctx: Context = {
      req: { headers: {} } as Context['req'],
      res: {} as Context['res'],
      db: getDatabase(),
      tenantId: args.tenant ?? tenantId,
      siteId: args.siteId ?? siteA,
      user: {
        id: args.userId,
        email: `${args.role}@resolve.test`,
        role: args.role,
        tenantId: args.tenant ?? tenantId,
      },
    };
    return appRouter.createCaller(ctx);
  }

  function seedTransferSale(
    id: string,
    amount: number,
    status:
      | 'pending'
      | 'customer_reported'
      | 'manual_confirmed'
      | 'provider_confirmed'
      | 'rejected'
      | 'cancelled'
      | null = 'pending'
  ) {
    const db = getDatabase();
    const now = new Date().toISOString();
    const saleId = `sale-${id}`;
    const paymentId = `pay-${id}`;
    db.insert(sales)
      .values({
        id: saleId,
        tenantId,
        saleNumber: `VTA-${id}`,
        subtotal: amount,
        taxAmount: 0,
        discountAmount: 0,
        total: amount,
        paymentMethod: 'transfer',
        status: 'completed',
        cashSessionId: sessionA,
        createdBy: managerId,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(salePayments)
      .values({
        id: paymentId,
        tenantId,
        saleId,
        method: 'transfer',
        amount,
        reference: status === 'pending' ? null : `REF-${id}`,
        confirmationStatus: status,
        ...(status === 'manual_confirmed'
          ? { confirmationSource: 'operator' as const, confirmedBy: managerId, confirmedAt: now }
          : status === 'provider_confirmed'
            ? { confirmationSource: 'provider_api' as const, confirmedBy: null, confirmedAt: now }
            : {}),
        createdAt: now,
      })
      .run();
    return { saleId, paymentId };
  }

  async function createTransferSaleViaRouter(args: {
    price: number;
    reference?: string;
    productSuffix: string;
  }) {
    const db = getDatabase();
    const now = new Date().toISOString();
    const unitId = `unit-${args.productSuffix}`;
    const productId = `prod-${args.productSuffix}`;

    db.insert(tenantLocaleSettings)
      .values({ tenantId, countryCode: 'CO' })
      .onConflictDoNothing()
      .run();
    db.insert(sequentials)
      .values({
        id: `seq-sale-${siteA}`,
        tenantId,
        siteId: siteA,
        documentType: 'sale',
        prefix: 'VTA-A-',
        currentValue: 0,
        createdAt: now,
        updatedAt: now,
      })
      .onConflictDoNothing()
      .run();
    db.insert(units)
      .values({
        id: unitId,
        tenantId,
        name: 'Unidad',
        abbreviation: `U${args.productSuffix}`,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(products)
      .values({
        id: productId,
        tenantId,
        name: `Producto ${args.productSuffix}`,
        sku: `sku-${args.productSuffix}`,
        price: args.price,
        price2: args.price,
        price3: args.price,
        cost: Math.round(args.price / 2),
        marginPercent1: 0,
        marginPercent2: 0,
        marginPercent3: 0,
        marginAmount1: 0,
        marginAmount2: 0,
        marginAmount3: 0,
        taxRate: 0,
        initialCost: Math.round(args.price / 2),
        minStock: 0,
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(unitXProduct)
      .values({
        id: `uxp-${args.productSuffix}`,
        productId,
        unitId,
        equivalence: 1,
        price: args.price,
        isBase: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(inventoryBalances)
      .values({
        id: `inv-${args.productSuffix}`,
        tenantId,
        siteId: siteA,
        productId,
        onHand: 10,
        reserved: 0,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    const fixture = await createCriticalCommandFixture({
      db,
      serverApp: server.app,
      tenantId,
      userId: managerId,
      email: 'mgr@resolve.test',
      role: 'manager',
      siteId: siteA,
    });
    const criticalCaller = appRouter.createCaller(fixture.context);
    const created = await criticalCaller.sales.create({
      items: [
        {
          productId,
          unitId,
          quantity: 1,
          unitPrice: args.price,
          discount: 0,
          taxRate: 0,
        },
      ],
      paymentMethod: 'transfer',
      paymentStatus: 'paid',
      status: 'completed',
      discountAmount: 0,
      payments: [
        {
          method: 'transfer',
          amount: args.price,
          ...(args.reference ? { reference: args.reference } : {}),
        },
      ],
    });
    const paymentRow = db
      .select()
      .from(salePayments)
      .where(and(eq(salePayments.tenantId, tenantId), eq(salePayments.saleId, created.id)))
      .get();
    if (!paymentRow) throw new Error('Expected created transfer payment');
    return { saleId: created.id, paymentId: paymentRow.id, productId };
  }

  function todayBogotaDate(): string {
    return new Intl.DateTimeFormat('en-CA', { timeZone: 'America/Bogota' }).format(new Date());
  }

  beforeEach(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const now = new Date().toISOString();

    db.insert(tenants)
      .values([
        {
          id: tenantId,
          name: 'Tenant Resolve',
          slug: 'tenant-resolve',
          settings: { country: 'CO', currency: 'COP', timezone: 'America/Bogota' },
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: otherTenantId,
          name: 'Other Tenant',
          slug: 'tenant-resolve-other',
          settings: { country: 'CO', currency: 'COP', timezone: 'America/Bogota' },
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    db.insert(companies)
      .values([
        {
          id: 'company-resolve-1',
          tenantId,
          name: 'Resolve SAS',
          taxId: '900111222-1',
          createdAt: now,
          updatedAt: now,
        },
        {
          id: 'company-resolve-2',
          tenantId: otherTenantId,
          name: 'Other SAS',
          taxId: '900333444-2',
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    db.insert(sites)
      .values([
        {
          id: siteA,
          tenantId,
          companyId: 'company-resolve-1',
          name: 'Sede A',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: siteB,
          tenantId,
          companyId: 'company-resolve-1',
          name: 'Sede B',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: 'site-other',
          tenantId: otherTenantId,
          companyId: 'company-resolve-2',
          name: 'Sede Otro',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    db.insert(users)
      .values([
        {
          id: managerId,
          tenantId,
          email: 'mgr@resolve.test',
          name: 'Manager',
          passwordHash: 'hash',
          role: 'manager',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: cashierId,
          tenantId,
          email: 'cashier@resolve.test',
          name: 'Cashier',
          passwordHash: 'hash',
          role: 'cashier',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: viewerId,
          tenantId,
          email: 'viewer@resolve.test',
          name: 'Viewer',
          passwordHash: 'hash',
          role: 'viewer',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: otherMgrId,
          tenantId: otherTenantId,
          email: 'mgr@other.test',
          name: 'Other Manager',
          passwordHash: 'hash',
          role: 'manager',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    db.insert(cashSessions)
      .values({
        id: sessionA,
        tenantId,
        siteId: siteA,
        cashierId: managerId,
        registerName: 'Caja 1',
        openingFloat: 0,
        openingCountDenominations: [],
        expectedBalance: 0,
        status: 'open',
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  });

  afterEach(async () => {
    await server.close();
  });

  it('resolves surplus_refunded and surplus_kept, clearing excessTenders and unappliedAmount without altering sales.total', async () => {
    const db = getDatabase();
    const { saleId: s1, paymentId: p1 } = seedTransferSale('surplus-1', 100_000);
    const { saleId: s2, paymentId: p2 } = seedTransferSale('surplus-2', 80_000);

    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId: s1,
      salePaymentId: p1,
      verifiedAmount: 115_000,
      reference: 'DEP-1',
      valueDate: null,
      note: 'Surplus 15k',
      idempotencyKey: 'dep-s1',
    });
    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId: s2,
      salePaymentId: p2,
      verifiedAmount: 90_000,
      reference: 'DEP-2',
      valueDate: null,
      note: 'Surplus 10k',
      idempotencyKey: 'dep-s2',
    });

    expect(transferDepositMetrics(db, tenantId, siteA)).toMatchObject({
      excessTenders: 2,
      unappliedAmount: 25_000,
    });

    const mgr = caller({ userId: managerId, role: 'manager' });
    const res1 = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId: s1,
      salePaymentId: p1,
      resolution: 'surplus_refunded',
      note: 'Devuelto $15.000 al cliente en efectivo con soporte',
      idempotencyKey: 'res-s1',
    });
    expect(res1).toMatchObject({
      status: 'manual_confirmed',
      appliedAmount: 100_000,
      surplusAmount: 0,
      replayed: false,
    });

    const res2 = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId: s2,
      salePaymentId: p2,
      resolution: 'surplus_kept',
      note: 'Cliente autorizó dejar excedente de $10.000 como propina',
      idempotencyKey: 'res-s2',
    });
    expect(res2.status).toBe('manual_confirmed');

    // Both left pending list, surplus metrics drop to 0, and sales.total is untouched.
    expect(listPendingTransfers(db, { tenantId, siteId: siteA })).toHaveLength(0);
    expect(transferDepositMetrics(db, tenantId, siteA)).toMatchObject({
      excessTenders: 0,
      unappliedAmount: 0,
    });
    expect(db.select({ total: sales.total }).from(sales).where(eq(sales.id, s1)).get()?.total).toBe(
      100_000
    );
    await assertTenantDbConsistency(db, tenantId);
  });

  it('resolves accept_shortfall and reject cleanly', async () => {
    const db = getDatabase();
    const { saleId: s1, paymentId: p1 } = seedTransferSale('short-1', 100_000);
    const { saleId: s2, paymentId: p2 } = seedTransferSale('rej-1', 60_000);

    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId: s1,
      salePaymentId: p1,
      verifiedAmount: 95_000,
      reference: 'DEP-SHORT',
      valueDate: null,
      note: null,
      idempotencyKey: 'dep-short',
    });
    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId: s2,
      salePaymentId: p2,
      verifiedAmount: 20_000,
      reference: 'DEP-REJ',
      valueDate: null,
      note: null,
      idempotencyKey: 'dep-rej',
    });

    const mgr = caller({ userId: managerId, role: 'manager' });
    const accepted = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId: s1,
      salePaymentId: p1,
      resolution: 'accept_shortfall',
      note: 'Se asume faltante de $5.000 por comisión bancaria',
      idempotencyKey: 'res-short',
    });
    expect(accepted).toMatchObject({
      status: 'manual_confirmed',
      appliedAmount: 95_000,
      remainingAmount: 0,
    });
    // The tender stays confirmed for its full amount, but only what arrived is received.
    const confirmedRow = listPendingTransfers(db, {
      tenantId,
      siteId: siteA,
      status: 'manual_confirmed',
    }).find(row => row.salePaymentId === p1);
    expect(confirmedRow).toMatchObject({ amount: 100_000, appliedAmount: 95_000 });
    expect(
      accumulateSaleDeposits(db, {
        tenantId,
        saleId: s1,
        tenders: [{ id: p1, amount: 100_000, confirmationStatus: 'manual_confirmed' }],
      }).get(p1)
    ).toMatchObject({ appliedAmount: 95_000, remainingAmount: 0 });

    // Received money must be voided before the tender can be rejected.
    await expect(
      mgr.payments.resolveTransferReconciliation({
        siteId: siteA,
        saleId: s2,
        salePaymentId: p2,
        resolution: 'reject',
        note: 'Comprobante inválido, se cobrará por otro medio',
        idempotencyKey: 'res-rej-with-deposit',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    // A tender parked for review with no money received.
    const { saleId: s3, paymentId: p3 } = seedTransferSale('rej-empty', 40_000);
    db.update(salePayments)
      .set({ confirmationStatus: 'needs_reconciliation' })
      .where(eq(salePayments.id, p3))
      .run();
    await expect(
      mgr.payments.resolveTransferReconciliation({
        siteId: siteA,
        saleId: s3,
        salePaymentId: p3,
        resolution: 'accept_shortfall',
        note: 'Sin abono recibido',
        idempotencyKey: 'res-short-empty',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
    const rejected = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId: s3,
      salePaymentId: p3,
      resolution: 'reject',
      note: 'Comprobante inválido, se cobrará por otro medio',
      idempotencyKey: 'res-rej',
    });
    expect(rejected).toMatchObject({
      status: 'rejected',
      appliedAmount: 0,
    });
    expect(
      listPendingTransfers(db, { tenantId, siteId: siteA }).map(row => row.salePaymentId)
    ).toEqual([p2]);
  });

  it('voids a mistyped deposit via compensating audit row without mutating original audit_logs', async () => {
    const db = getDatabase();
    const { saleId, paymentId } = seedTransferSale('void-dep', 40_000);

    // Operator mistyped $400.000 instead of $40.000
    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId,
      salePaymentId: paymentId,
      verifiedAmount: 400_000,
      reference: 'TYPO-1',
      valueDate: null,
      note: null,
      idempotencyKey: 'dep-typo-400k',
    });

    expect(transferDepositMetrics(db, tenantId, siteA)).toMatchObject({
      excessTenders: 1,
      unappliedAmount: 360_000,
    });

    const mgr = caller({ userId: managerId, role: 'manager' });
    const voided = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'void_deposit',
      voidDepositKey: 'dep-typo-400k',
      note: 'Se digitó $400.000 en lugar de $40.000',
      idempotencyKey: 'res-void-typo',
    });

    expect(voided).toMatchObject({
      status: 'pending',
      appliedAmount: 0,
      remainingAmount: 40_000,
      surplusAmount: 0,
    });
    expect(transferDepositMetrics(db, tenantId, siteA)).toMatchObject({
      excessTenders: 0,
      unappliedAmount: 0,
    });

    // Original audit row stays intact (append-only) and compensating row was appended.
    const depositRows = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed')
        )
      )
      .all();
    expect(depositRows).toHaveLength(1);
    expect(depositRows[0]?.after).toMatchObject({
      verifiedAmount: 400_000,
      idempotencyKey: 'dep-typo-400k',
    });

    // Now the operator records the real $40.000 deposit and the tender confirms cleanly.
    const realDeposit = registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId,
      salePaymentId: paymentId,
      verifiedAmount: 40_000,
      reference: 'REAL-40K',
      valueDate: null,
      note: null,
      idempotencyKey: 'dep-real-40k',
    });
    expect(realDeposit).toEqual({
      appliedAmount: 40_000,
      surplusAmount: 0,
      status: 'manual_confirmed',
    });
  });

  it('shows deposit details to managers only, without idempotency keys', async () => {
    const db = getDatabase();
    const { saleId, paymentId } = seedTransferSale('privacy', 100_000);
    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId,
      salePaymentId: paymentId,
      verifiedAmount: 60_000,
      reference: 'BANK-REF-1',
      valueDate: null,
      note: null,
      idempotencyKey: 'dep-privacy-1',
    });

    const asCashier = await caller({
      userId: cashierId,
      role: 'cashier',
    }).payments.pendingTransfers({ siteId: siteA });
    const cashierRow = asCashier.find(row => row.salePaymentId === paymentId);
    expect(cashierRow).toBeDefined();
    expect(cashierRow).not.toHaveProperty('deposits');

    const asManager = await caller({
      userId: managerId,
      role: 'manager',
    }).payments.pendingTransfers({ siteId: siteA });
    const deposits = asManager.find(row => row.salePaymentId === paymentId)?.deposits ?? [];
    expect(deposits).toHaveLength(1);
    expect(deposits[0]).toMatchObject({ verifiedAmount: 60_000, reference: 'BANK-REF-1' });
    expect(deposits[0]).not.toHaveProperty('idempotencyKey');
  });

  it('enforces role guards, tenant isolation, site isolation, idempotency replay, and invalid-state conflict', async () => {
    const db = getDatabase();
    const { saleId, paymentId } = seedTransferSale('guards', 50_000);
    registerManualDeposit(db, {
      tenantId,
      siteId: siteA,
      actorId: managerId,
      saleId,
      salePaymentId: paymentId,
      verifiedAmount: 60_000,
      reference: 'G-1',
      valueDate: null,
      note: null,
      idempotencyKey: 'dep-guard-1',
    });

    const payload = {
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'surplus_refunded' as const,
      note: 'Devuelto al cliente',
      idempotencyKey: 'res-guard-1',
    };

    // Cashier & viewer -> FORBIDDEN
    await expect(
      caller({ userId: cashierId, role: 'cashier' }).payments.resolveTransferReconciliation(payload)
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      caller({ userId: viewerId, role: 'viewer' }).payments.resolveTransferReconciliation(payload)
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    // Other tenant -> NOT_FOUND (ensureTenantSite rejects foreign siteId)
    await expect(
      caller({
        tenant: otherTenantId,
        userId: otherMgrId,
        role: 'manager',
        siteId: 'site-other',
      }).payments.resolveTransferReconciliation({ ...payload, siteId: 'site-other' })
    ).rejects.toMatchObject({ code: 'NOT_FOUND' });

    // Wrong site in same tenant -> CONFLICT
    await expect(
      caller({
        userId: managerId,
        role: 'manager',
        siteId: siteB,
      }).payments.resolveTransferReconciliation({
        ...payload,
        siteId: siteB,
      })
    ).rejects.toMatchObject({ code: 'CONFLICT' });

    // First valid call commits; replay with same key returns replayed=true without duplicate audit row
    const mgr = caller({ userId: managerId, role: 'manager' });
    const first = await mgr.payments.resolveTransferReconciliation(payload);
    expect(first.replayed).toBe(false);
    const replay = await mgr.payments.resolveTransferReconciliation(payload);
    expect(replay).toMatchObject({ ...first, replayed: true });
    // A replay from another site of the same tenant is still a site mismatch.
    await expect(
      caller({
        userId: managerId,
        role: 'manager',
        siteId: siteB,
      }).payments.resolveTransferReconciliation({ ...payload, siteId: siteB })
    ).rejects.toMatchObject({ code: 'CONFLICT' });

    const resolutionRows = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_reconciliation_resolved')
        )
      )
      .all();
    expect(resolutionRows).toHaveLength(1);

    // Resolving an already manual_confirmed tender with a NEW key -> CONFLICT with stable error code
    let caught: unknown;
    try {
      await mgr.payments.resolveTransferReconciliation({
        ...payload,
        idempotencyKey: 'res-guard-2',
      });
    } catch (err) {
      caught = err;
    }
    expect(caught).toMatchObject({ code: 'CONFLICT' });
    expect(errorCodeOf(caught)).toBe('TRANSFER_RECONCILIATION_INVALID_STATE');
  });

  it('rechaza directamente una transferencia pendiente creada por sales.create sin alterar total, stock ni caja y la refleja en cierre del día', async () => {
    const db = getDatabase();
    const amount = 50_000;
    const { saleId, paymentId, productId } = await createTransferSaleViaRouter({
      price: amount,
      productSuffix: 'pend-rej',
    });

    const mgr = caller({ userId: managerId, role: 'manager' });
    const stockBefore = db
      .select({ onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(eq(inventoryBalances.tenantId, tenantId), eq(inventoryBalances.productId, productId))
      )
      .get()?.onHand;
    const cashBefore = db
      .select({ expectedBalance: cashSessions.expectedBalance })
      .from(cashSessions)
      .where(eq(cashSessions.id, sessionA))
      .get()?.expectedBalance;

    const note = 'Transferencia nunca acreditada en extracto bancario';
    const result = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'reject',
      note,
      idempotencyKey: 'rechazo-directo-pendiente',
    });

    expect(result).toEqual({
      salePaymentId: paymentId,
      resolution: 'reject',
      status: 'rejected',
      appliedAmount: 0,
      remainingAmount: amount,
      surplusAmount: 0,
      replayed: false,
    });

    // Reintento idempotente con la misma clave devuelve replayed=true sin duplicar auditoría.
    const replay = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'reject',
      note,
      idempotencyKey: 'rechazo-directo-pendiente',
    });
    expect(replay).toEqual({ ...result, replayed: true });

    const pendingAfter = await mgr.payments.pendingTransfers({ siteId: siteA });
    expect(pendingAfter.map(row => row.salePaymentId)).not.toContain(paymentId);

    const recon = await mgr.payments.transferReconciliation({ siteId: siteA });
    expect(recon.counters.rejected).toBe(1);
    expect(recon.counters.pending ?? 0).toBe(0);

    const auditRows = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_reconciliation_resolved')
        )
      )
      .all();
    expect(auditRows).toHaveLength(1);
    expect(auditRows[0]?.after).toMatchObject({
      salePaymentId: paymentId,
      resolution: 'reject',
      previousStatus: 'pending',
      newStatus: 'rejected',
      note,
    });

    const saleAfter = db.select().from(sales).where(eq(sales.id, saleId)).get();
    const stockAfter = db
      .select({ onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(eq(inventoryBalances.tenantId, tenantId), eq(inventoryBalances.productId, productId))
      )
      .get()?.onHand;
    const cashAfter = db
      .select({ expectedBalance: cashSessions.expectedBalance })
      .from(cashSessions)
      .where(eq(cashSessions.id, sessionA))
      .get()?.expectedBalance;
    expect(saleAfter?.total).toBe(amount);
    expect(stockAfter).toBe(stockBefore);
    expect(cashAfter).toBe(cashBefore);

    const preview = await mgr.reports.dayClose.preview({ date: todayBogotaDate() });
    expect(preview.transferConfirmations).toMatchObject({
      rejected: amount,
      pending: 0,
      confirmed: 0,
    });
    expect(preview.transferConfirmations?.byStatus.rejected).toBe(1);
    expect(preview.readiness.warnings).toContain('transfers_rejected');
    expect(preview.readiness.warnings).not.toContain('transfers_pending');
  });

  it('rechaza directamente una transferencia reportada por el cliente sin abonos', async () => {
    const db = getDatabase();
    // Ningún procedimiento público mueve un cobro a customer_reported todavía; se siembra en ese estado inicial.
    const { saleId, paymentId } = seedTransferSale(
      'reportada-cliente',
      35_000,
      'customer_reported'
    );
    const mgr = caller({ userId: managerId, role: 'manager' });

    const result = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'reject',
      note: 'Comprobante enviado por el cliente no corresponde a la cuenta',
      idempotencyKey: 'rechazo-directo-reportada',
    });

    expect(result).toMatchObject({
      salePaymentId: paymentId,
      resolution: 'reject',
      status: 'rejected',
      appliedAmount: 0,
      remainingAmount: 35_000,
      surplusAmount: 0,
      replayed: false,
    });

    const auditRows = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_reconciliation_resolved')
        )
      )
      .all();
    expect(auditRows).toHaveLength(1);
    expect(auditRows[0]?.after).toMatchObject({
      previousStatus: 'customer_reported',
      newStatus: 'rejected',
    });
  });

  it('permite rechazar tras anular un abono parcial registrado por comandos públicos y cuadra el cierre del día', async () => {
    const amount = 60_000;
    const { saleId, paymentId } = await createTransferSaleViaRouter({
      price: amount,
      productSuffix: 'abono-anula-rechaza',
    });
    const mgr = caller({ userId: managerId, role: 'manager' });

    const partial = await mgr.payments.registerManualDeposit({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      verifiedAmount: 10_000,
      reference: 'abono-parcial-error',
      idempotencyKey: 'clave-abono-parcial',
    });
    expect(partial.status).toBe('needs_reconciliation');

    await expect(
      mgr.payments.resolveTransferReconciliation({
        siteId: siteA,
        saleId,
        salePaymentId: paymentId,
        resolution: 'reject',
        note: 'Intento de rechazo mientras existe abono activo',
        idempotencyKey: 'rechazo-con-abono-activo',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    const voided = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'void_deposit',
      voidDepositKey: 'clave-abono-parcial',
      note: 'Abono registrado por error en la venta incorrecta',
      idempotencyKey: 'anular-abono-parcial',
    });
    expect(voided).toMatchObject({
      status: 'pending',
      appliedAmount: 0,
      remainingAmount: amount,
      surplusAmount: 0,
    });

    const rejected = await mgr.payments.resolveTransferReconciliation({
      siteId: siteA,
      saleId,
      salePaymentId: paymentId,
      resolution: 'reject',
      note: 'Transferencia confirmada como no recibida tras anular el abono erróneo',
      idempotencyKey: 'rechazo-tras-anular-abono',
    });
    expect(rejected).toMatchObject({
      status: 'rejected',
      appliedAmount: 0,
      remainingAmount: amount,
      surplusAmount: 0,
    });

    const preview = await mgr.reports.dayClose.preview({ date: todayBogotaDate() });
    expect(preview.transferConfirmations).toMatchObject({
      rejected: amount,
      pending: 0,
      confirmed: 0,
      unapplied: 0,
    });
    expect(preview.transferConfirmations?.notApplied?.count).toBe(0);
  });

  it('bloquea resoluciones no permitidas en pending/customer_reported, rechazo en estados cerrados o heredados y notas cortas', async () => {
    const mgr = caller({ userId: managerId, role: 'manager' });

    const { saleId: pendingSaleId, paymentId: pendingPayId } = seedTransferSale(
      'matriz-pendiente',
      45_000,
      'pending'
    );
    const { saleId: reportedSaleId, paymentId: reportedPayId } = seedTransferSale(
      'matriz-reportada',
      45_000,
      'customer_reported'
    );

    const nonRejectCases: Array<{
      resolution: 'accept_shortfall' | 'surplus_refunded' | 'surplus_kept' | 'void_deposit';
      voidDepositKey?: string;
    }> = [
      { resolution: 'accept_shortfall' },
      { resolution: 'surplus_refunded' },
      { resolution: 'surplus_kept' },
      { resolution: 'void_deposit', voidDepositKey: 'clave-inexistente' },
    ];

    for (const [label, target] of [
      ['pending', { saleId: pendingSaleId, paymentId: pendingPayId }],
      ['customer_reported', { saleId: reportedSaleId, paymentId: reportedPayId }],
    ] as const) {
      for (const item of nonRejectCases) {
        let caught: unknown;
        try {
          await mgr.payments.resolveTransferReconciliation({
            siteId: siteA,
            saleId: target.saleId,
            salePaymentId: target.paymentId,
            resolution: item.resolution,
            ...(item.voidDepositKey ? { voidDepositKey: item.voidDepositKey } : {}),
            note: 'Resolución improcedente para este estado',
            idempotencyKey: `invalida-${label}-${item.resolution}`,
          });
        } catch (err) {
          caught = err;
        }
        expect(caught).toMatchObject({ code: 'CONFLICT' });
        expect(errorCodeOf(caught)).toBe('TRANSFER_RECONCILIATION_INVALID_STATE');
      }
    }

    // Nota menor a 3 caracteres -> BAD_REQUEST por esquema Zod.
    await expect(
      mgr.payments.resolveTransferReconciliation({
        siteId: siteA,
        saleId: pendingSaleId,
        salePaymentId: pendingPayId,
        resolution: 'reject',
        note: 'no',
        idempotencyKey: 'nota-muy-corta',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    // Confirmada manualmente por sales.create con referencia -> reject debe devolver CONFLICT.
    const confirmedViaRouter = await createTransferSaleViaRouter({
      price: 30_000,
      reference: 'comprobante-confirmado-caja',
      productSuffix: 'confirmada-caja',
    });
    const providerConfirmed = seedTransferSale('matriz-proveedor', 30_000, 'provider_confirmed');
    const alreadyRejected = seedTransferSale('matriz-rechazada', 30_000, 'rejected');
    const cancelled = seedTransferSale('matriz-cancelada', 30_000, 'cancelled');
    const legacyNull = seedTransferSale('matriz-heredada', 30_000, null);

    for (const [label, target] of [
      ['manual_confirmed', confirmedViaRouter],
      ['provider_confirmed', providerConfirmed],
      ['rejected', alreadyRejected],
      ['cancelled', cancelled],
      ['null', legacyNull],
    ] as const) {
      let caught: unknown;
      try {
        await mgr.payments.resolveTransferReconciliation({
          siteId: siteA,
          saleId: target.saleId,
          salePaymentId: target.paymentId,
          resolution: 'reject',
          note: 'No debe permitirse rechazar un cobro en este estado',
          idempotencyKey: `rechazo-invalido-${label}`,
        });
      } catch (err) {
        caught = err;
      }
      expect(caught).toMatchObject({ code: 'CONFLICT' });
      expect(errorCodeOf(caught)).toBe('TRANSFER_RECONCILIATION_INVALID_STATE');
    }
  });
});
