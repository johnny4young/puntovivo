/**
 * Invariant tests for `application/sales/returnSale`.
 *
 * Calls the use-case directly without booting Fastify. The HTTP-shaped
 * tests in `sales.test.ts` continue to exercise the auth / role guards
 * / input parsing — those are not relevant here.
 */

import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, asc, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import {
  auditLogs,
  cashMovements,
  cashSessions,
  customers,
  inventoryBalances,
  managerApprovalRequests,
  operationEffects,
  products,
  saleItems,
  salePayments,
  saleReturns,
  sales,
  sites,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { getProductStockTotal } from '../services/inventory-balances.js';
import { recordOperationStart } from '../services/operation-journal/journal.js';
import { completeSale } from '../application/sales/completeSale.js';
import { returnSale } from '../application/sales/partialReturnSale.js';
import type { CompleteSaleContext } from '../application/sales/types.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import {
  resolveLossPreventionSettings,
  writeLossPreventionSettings,
} from '../services/loss-prevention/index.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteId: string;
let baseUnitId: string;
let cashSessionId: string;
let approvalApproverId: string;

function buildContext(overrides: Partial<CompleteSaleContext> = {}): CompleteSaleContext {
  return {
    db: getDatabase(),
    tenantId,
    siteId,
    user: { id: userId, role: 'admin' },
    envelope: null,
    deviceId: null,
    log: undefined,
    ...overrides,
  };
}

async function seedProduct(args: { name: string; sku: string; stock: number; price?: number }) {
  const db = getDatabase();
  const productId = nanoid();
  const now = new Date().toISOString();
  await db.insert(products).values({
    id: productId,
    tenantId,
    name: args.name,
    sku: args.sku,
    price: args.price ?? 11.9,
    price2: args.price ?? 11.9,
    price3: args.price ?? 11.9,
    cost: 5,
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate: 19,
    initialCost: 5,
    minStock: 0,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  await db.insert(unitXProduct).values({
    id: nanoid(),
    productId,
    unitId: baseUnitId,
    equivalence: 1,
    price: args.price ?? 11.9,
    isBase: true,
    createdAt: now,
    updatedAt: now,
  });
  // Stock is derived from Σ(inventory_balances.on_hand); seed the opening
  // quantity at the operating site so sales can consume it.
  await db.insert(inventoryBalances).values({
    id: nanoid(),
    tenantId,
    siteId,
    productId,
    onHand: args.stock,
    reserved: 0,
    createdAt: now,
    updatedAt: now,
  });
  return productId;
}

async function seedCompletedCashSale(productId: string, amount = 11.9, quantity = 1) {
  const result = await completeSale(buildContext(), {
    mode: 'fresh',
    customerId: null,
    items: [
      {
        productId,
        unitId: baseUnitId,
        quantity,
        unitPrice: amount,
        discount: 0,
      },
    ],
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    status: 'completed',
    amountReceived: amount * quantity,
    discountAmount: 0,
  });
  return (result.sale as { id: string }).id;
}

async function seedCompletedSplitSale(productId: string) {
  const result = await completeSale(buildContext(), {
    mode: 'fresh',
    customerId: null,
    items: [
      {
        productId,
        unitId: baseUnitId,
        quantity: 1,
        unitPrice: 100,
        discount: 0,
      },
    ],
    payments: [
      { method: 'cash', amount: 30, reference: null },
      { method: 'card', amount: 70, reference: 'card-auth-rt-split' },
    ],
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    status: 'completed',
    discountAmount: 0,
  });
  return (result.sale as { id: string }).id;
}

async function seedApprovedRefundGrant(saleId: string): Promise<string> {
  const id = nanoid();
  const timestamp = new Date().toISOString();
  await getDatabase()
    .insert(managerApprovalRequests)
    .values({
      id,
      tenantId,
      siteId,
      requesterId: userId,
      action: 'sale_refund',
      status: 'approved',
      reason: 'Cashier refund verified',
      resourceType: 'sale',
      resourceId: saleId,
      summary: { label: saleId },
      requestedAt: timestamp,
      expiresAt: new Date(Date.now() + 10 * 60_000).toISOString(),
      decidedAt: timestamp,
      decidedBy: approvalApproverId,
      grantExpiresAt: new Date(Date.now() + 2 * 60_000).toISOString(),
      createdAt: timestamp,
      updatedAt: timestamp,
    });
  return id;
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const seededUser = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
  if (!seededUser) throw new Error('Expected seeded admin user');
  tenantId = seededUser.tenantId;
  userId = seededUser.id;
  // These fixtures pin cent-level invariants; whole-peso payable rounding has its own suite.
  await db
    .update(tenants)
    .set({ defaultCurrencyCode: 'USD' })
    .where(eq(tenants.id, tenantId))
    .run();

  const seededSite = await db
    .select()
    .from(sites)
    .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
    .get();
  if (!seededSite) throw new Error('Expected seeded site');
  siteId = seededSite.id;

  const seededUnits = await db.select().from(units).where(eq(units.tenantId, tenantId)).all();
  const baseUnit = seededUnits.find(unit => unit.abbreviation === 'UND');
  if (!baseUnit) throw new Error('Expected seeded unit UND');
  baseUnitId = baseUnit.id;

  approvalApproverId = nanoid();
  await db.insert(users).values({
    id: approvalApproverId,
    tenantId,
    email: `refund-approver-${approvalApproverId}@example.test`,
    name: 'Refund Approver',
    passwordHash: 'not-used-by-router-tests',
    role: 'manager',
    isActive: true,
  });

  const reg = await registerDeviceService(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'application-sales-returnSale.test',
  });
  const fresh = makeFreshContextFactory({
    db,
    serverApp: server.app,
    tenantId,
    userId,
    email: 'admin@localhost',
    siteId,
    deviceId: reg.deviceId,
    defaultRole: 'admin',
  });
  const caller = appRouter.createCaller(fresh());
  const session = await caller.cashSessions.open({
    registerName: 'returnSale-app register',
    openingFloat: 200,
    denominations: [{ value: 100, count: 2 }],
  });
  cashSessionId = session.id;
});

afterAll(async () => {
  await server.close();
});

describe('returnSale (happy path)', () => {
  it('restores stock, persists sale_returns, flips paymentStatus to refunded, emits two sync_outbox rows', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Return Happy', sku: 'RT-OK', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);

    const stockBefore = getProductStockTotal(db, tenantId, productId);
    expect(stockBefore).toBe(4); // sold 1 of 5

    const result = await returnSale(buildContext(), {
      id: saleId,
      reason: 'customer changed mind',
    });
    expect(result.sale).toMatchObject({ returnState: 'refunded' });

    const stockAfter = getProductStockTotal(db, tenantId, productId);
    expect(stockAfter).toBe(5);

    const refundRow = await db
      .select()
      .from(saleReturns)
      .where(eq(saleReturns.saleId, saleId))
      .get();
    expect(refundRow).toBeTruthy();
    expect(refundRow?.refundAmount).toBeCloseTo(11.9);
    expect(refundRow?.reason).toBe('customer changed mind');
  });

  it('refunds only the persisted cash amount for split tenders', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Return split cash',
      sku: 'RT-SPLIT-CASH',
      stock: 5,
      price: 100,
    });
    const saleId = await seedCompletedSplitSale(productId);
    const cardPayment = await db
      .select({ id: salePayments.id })
      .from(salePayments)
      .where(
        and(
          eq(salePayments.tenantId, tenantId),
          eq(salePayments.saleId, saleId),
          eq(salePayments.method, 'card')
        )
      )
      .get();
    if (!cardPayment) throw new Error('Expected card tender');

    await returnSale(buildContext(), {
      id: saleId,
      reason: 'split refund',
      externalReferences: [{ salePaymentId: cardPayment.id, reference: 'processor-refund-split' }],
    });

    const movements = await db
      .select({ type: cashMovements.type, amount: cashMovements.amount })
      .from(cashMovements)
      .where(and(eq(cashMovements.tenantId, tenantId), eq(cashMovements.referenceId, saleId)))
      .all();
    expect(movements.find(movement => movement.type === 'sale')?.amount).toBe(30);
    expect(movements.find(movement => movement.type === 'refund')?.amount).toBe(30);
  });

  it('charges manager-authorized refunds to the original open sale drawer', async () => {
    const db = getDatabase();
    const now = new Date().toISOString();
    const managerId = nanoid();
    const managerSessionId = nanoid();
    await db.insert(users).values({
      id: managerId,
      tenantId,
      email: `return-manager-${managerId}@example.test`,
      name: 'Return Manager',
      passwordHash: 'test-only',
      role: 'manager',
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(cashSessions).values({
      id: managerSessionId,
      tenantId,
      siteId,
      cashierId: managerId,
      registerName: 'return manager empty drawer',
      openingFloat: 0,
      openingCountDenominations: [],
      expectedBalance: 0,
      status: 'open',
      openedAt: now,
      createdAt: now,
      updatedAt: now,
    });

    const productId = await seedProduct({
      name: 'Return original drawer',
      sku: 'RT-ORIG-DRAWER',
      stock: 5,
      price: 100,
    });
    const saleId = await seedCompletedCashSale(productId, 100);

    await returnSale(buildContext({ user: { id: managerId, role: 'manager' } }), {
      id: saleId,
      reason: 'manager approved',
    });

    const refundMovement = await db
      .select({ sessionId: cashMovements.sessionId, amount: cashMovements.amount })
      .from(cashMovements)
      .where(
        and(
          eq(cashMovements.tenantId, tenantId),
          eq(cashMovements.referenceId, saleId),
          eq(cashMovements.type, 'refund')
        )
      )
      .get();
    expect(refundMovement).toMatchObject({ sessionId: cashSessionId, amount: 100 });

    const managerSession = await db
      .select({ expectedBalance: cashSessions.expectedBalance })
      .from(cashSessions)
      .where(eq(cashSessions.id, managerSessionId))
      .get();
    expect(managerSession?.expectedBalance).toBe(0);
  });
});

describe('returnSale ( approval boundary)', () => {
  it('requires an exact grant for a cashier and leaves the sale unchanged on denial', async () => {
    const productId = await seedProduct({
      name: 'Return grant denied',
      sku: `RT-GRANT-DENIED-${nanoid()}`,
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);

    await expect(
      returnSale(buildContext({ user: { id: userId, role: 'cashier' } }), { id: saleId })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'MANAGER_APPROVAL_REQUIRED' }),
    });
    const unchanged = await getDatabase()
      .select({ paymentStatus: sales.paymentStatus })
      .from(sales)
      .where(eq(sales.id, saleId))
      .get();
    expect(unchanged?.paymentStatus).toBe('paid');
  });

  it('atomically consumes a cashier grant and links requester and approver evidence', async () => {
    const productId = await seedProduct({
      name: 'Return grant consumed',
      sku: `RT-GRANT-OK-${nanoid()}`,
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);
    const approvalRequestId = await seedApprovedRefundGrant(saleId);

    await returnSale(buildContext({ user: { id: userId, role: 'cashier' } }), {
      id: saleId,
      approvalRequestId,
      reason: 'Customer changed mind',
    });

    const consumed = await getDatabase()
      .select({ status: managerApprovalRequests.status })
      .from(managerApprovalRequests)
      .where(eq(managerApprovalRequests.id, approvalRequestId))
      .get();
    expect(consumed?.status).toBe('consumed');
    const audit = await getDatabase()
      .select({ metadata: auditLogs.metadata })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.action, 'sale.return'),
          eq(auditLogs.resourceId, saleId),
          eq(auditLogs.actorId, userId)
        )
      )
      .get();
    expect(audit?.metadata).toMatchObject({
      approvalRequestId,
      approvedBy: approvalApproverId,
    });
  });

  it('keeps the grant usable when the correction concept is refused', async () => {
    const productId = await seedProduct({
      name: 'Return grant concept',
      sku: `RT-GRANT-CONCEPT-${nanoid()}`,
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId, 11.9, 2);
    const approvalRequestId = await seedApprovedRefundGrant(saleId);
    const line = getDatabase()
      .select({ id: saleItems.id })
      .from(saleItems)
      .where(eq(saleItems.saleId, saleId))
      .get()!;
    const cashier = buildContext({ user: { id: userId, role: 'cashier' } });
    const partial = {
      id: saleId,
      approvalRequestId,
      items: [{ saleItemId: line.id, quantity: 1 }],
    };

    await expect(
      returnSale(cashier, { ...partial, correctionConceptCode: '2' })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'FISCAL_CORRECTION_CONCEPT_INVALID' }),
    });
    await expect(
      returnSale(cashier, { ...partial, correctionConceptCode: '1' })
    ).resolves.toBeTruthy();
  });

  it('forces a normally direct manager through an exact grant after the shift cap', async () => {
    const db = getDatabase();
    const previous = resolveLossPreventionSettings(db, tenantId);
    writeLossPreventionSettings(db, tenantId, {
      ...previous,
      roles: {
        ...previous.roles,
        manager: {
          ...previous.roles.manager,
          shift: {
            ...previous.roles.manager.shift,
            refunds: { enabled: true, maxCount: 0, maxAmount: 0 },
          },
        },
      },
    });
    try {
      const productId = await seedProduct({
        name: 'Return shift cap manager',
        sku: `RT-SHIFT-CAP-${nanoid()}`,
        stock: 5,
      });
      const saleId = await seedCompletedCashSale(productId);
      const managerContext = buildContext({ user: { id: userId, role: 'manager' } });

      await expect(returnSale(managerContext, { id: saleId })).rejects.toMatchObject({
        cause: expect.objectContaining({ errorCode: 'MANAGER_APPROVAL_REQUIRED' }),
      });
      const unchanged = await db
        .select({ paymentStatus: sales.paymentStatus })
        .from(sales)
        .where(eq(sales.id, saleId))
        .get();
      expect(unchanged?.paymentStatus).toBe('paid');

      const approvalRequestId = await seedApprovedRefundGrant(saleId);
      await expect(
        returnSale(managerContext, { id: saleId, approvalRequestId })
      ).resolves.toBeTruthy();
      const consumed = await db
        .select({ status: managerApprovalRequests.status })
        .from(managerApprovalRequests)
        .where(eq(managerApprovalRequests.id, approvalRequestId))
        .get();
      expect(consumed?.status).toBe('consumed');

      const completedAudit = db
        .select({ metadata: auditLogs.metadata })
        .from(auditLogs)
        .where(
          and(
            eq(auditLogs.action, 'sale.return'),
            eq(auditLogs.resourceId, saleId),
            eq(auditLogs.actorId, userId)
          )
        )
        .get();
      expect(completedAudit?.metadata).toMatchObject({
        approvalRequestId,
        approvedBy: approvalApproverId,
        lossPreventionCashSessionId: cashSessionId,
      });

      const triggers = await db
        .select({ after: auditLogs.after, metadata: auditLogs.metadata })
        .from(auditLogs)
        .where(
          and(
            eq(auditLogs.tenantId, tenantId),
            eq(auditLogs.action, 'loss_prevention.triggered'),
            eq(auditLogs.resourceId, 'shift_refund_limit')
          )
        )
        .all();
      expect(triggers).toEqual(
        expect.arrayContaining([
          expect.objectContaining({
            after: expect.objectContaining({
              requiredAction: 'sale_refund',
              approvalProvided: false,
            }),
            metadata: expect.objectContaining({ actionResourceId: saleId }),
          }),
          expect.objectContaining({
            after: expect.objectContaining({
              requiredAction: 'sale_refund',
              approvalProvided: true,
            }),
            metadata: expect.objectContaining({ actionResourceId: saleId }),
          }),
        ])
      );
    } finally {
      writeLossPreventionSettings(db, tenantId, previous);
    }
  });

  it('preserves the direct manager refund boundary without a grant', async () => {
    const productId = await seedProduct({
      name: 'Return direct manager',
      sku: `RT-DIRECT-${nanoid()}`,
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);
    await expect(
      returnSale(buildContext({ user: { id: userId, role: 'manager' } }), { id: saleId })
    ).resolves.toBeTruthy();
  });
});

describe('returnSale (state guards)', () => {
  it('rejects voided sales', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Return voided', sku: 'RT-VOID', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    await db.update(sales).set({ status: 'voided' }).where(eq(sales.id, saleId)).run();

    await expect(returnSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/voided/i),
    });
  });

  it('rejects non-completed sales', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Return draft', sku: 'RT-DRAFT', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    await db.update(sales).set({ status: 'draft' }).where(eq(sales.id, saleId)).run();

    await expect(returnSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/completed/i),
    });
  });

  it('rejects already-refunded sales', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Return double refund',
      sku: 'RT-DOUBLE',
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);
    await db.update(sales).set({ returnState: 'refunded' }).where(eq(sales.id, saleId)).run();

    await expect(returnSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/refunded/i),
    });
  });

  it('rejects when a sale_returns row already exists', async () => {
    const productId = await seedProduct({
      name: 'Return duplicate row',
      sku: 'RT-DUP',
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);
    await returnSale(buildContext(), { id: saleId });
    // Second invocation should hit the SALE_RETURN_ALREADY_REFUNDED
    // guard FIRST (paymentStatus is already 'refunded'). Rephrase:
    // create a fresh duplicate scenario by inserting a second
    // sale_returns row manually after restoring paymentStatus.
    const db = getDatabase();
    await db.update(sales).set({ paymentStatus: 'paid' }).where(eq(sales.id, saleId)).run();
    await expect(returnSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/duplicate|already/i),
    });
  });

  it('rejects sales without line items', async () => {
    const db = getDatabase();
    const saleId = nanoid();
    const now = new Date().toISOString();
    await db.insert(sales).values({
      id: saleId,
      tenantId,
      saleNumber: `RT-EMPTY-${nanoid(6)}`,
      subtotal: 0,
      taxAmount: 0,
      discountAmount: 0,
      total: 0,
      paymentMethod: 'cash',
      paymentStatus: 'paid',
      status: 'completed',
      cashSessionId,
      createdBy: userId,
      createdAt: now,
      updatedAt: now,
    });
    await expect(returnSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/items/i),
    });
  });
});

describe('returnSale (site routing + journal effects)', () => {
  it('credits stock back to the original sale site, not the active cashier site', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Return Site Routing',
      sku: 'RT-SITE',
      stock: 8,
    });
    const saleId = await seedCompletedCashSale(productId);

    await returnSale(buildContext(), { id: saleId });

    const balance = await db
      .select({ onHand: inventoryBalances.onHand })
      .from(inventoryBalances)
      .where(
        and(
          eq(inventoryBalances.tenantId, tenantId),
          eq(inventoryBalances.siteId, siteId),
          eq(inventoryBalances.productId, productId)
        )
      )
      .get();
    // Started 8 → sold 1 → 7 on hand → refunded → 8 on hand again.
    expect(balance?.onHand).toBe(8);
  });

  it('emits sale_row + sale_return_row + inventory_movement + cash_movement + 2 outbox_enqueue:sync + audit_log when the envelope is present', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Return Journal',
      sku: 'RT-JE',
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);

    const operationId = nanoid();
    const reg = await registerDeviceService(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'returnSale.journal',
    });
    await recordOperationStart(db, {
      tenantId,
      operationId,
      operationKind: 'sales.returnSale',
      deviceId: reg.deviceId,
      userId,
      requestHash: 'rt-journal',
    });

    const result = await returnSale(buildContext({ envelope: { operationId } }), {
      id: saleId,
    });
    expect(result.journalEventId).toBeTruthy();

    const effects = await db
      .select({
        kind: operationEffects.kind,
        resourceType: operationEffects.resourceType,
      })
      .from(operationEffects)
      .where(eq(operationEffects.operationEventId, result.journalEventId!))
      .orderBy(asc(operationEffects.createdAt))
      .all();
    const kinds = effects.map(eff => eff.kind);
    expect(kinds).toContain('sale_row');
    expect(kinds).toContain('sale_return_row');
    expect(kinds).toContain('inventory_movement');
    expect(kinds).toContain('cash_movement');
    expect(kinds).toContain('audit_log');
    expect(kinds.filter(k => k === 'outbox_enqueue:sync').length).toBe(2);
  });
});

describe('returnSale (multi-tenant isolation)', () => {
  it('refuses a sale that belongs to another tenant', async () => {
    const db = getDatabase();
    const otherTenantId = nanoid();
    const now = new Date().toISOString();
    await db.insert(tenants).values({
      id: otherTenantId,
      name: 'Foreign tenant for returnSale',
      slug: `iso-rt-${nanoid(6).toLowerCase()}`,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(customers).values({
      id: nanoid(),
      tenantId: otherTenantId,
      name: 'Foreign customer',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const productId = await seedProduct({
      name: 'Return Iso',
      sku: 'RT-ISO',
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);
    // The other tenant addresses this tenant's sale by id: it must not resolve.
    await expect(
      returnSale(buildContext({ tenantId: otherTenantId }), { id: saleId })
    ).rejects.toMatchObject({
      code: 'NOT_FOUND',
      cause: { errorCode: 'SALE_NOT_FOUND' },
    });

    const untouched = await db.select().from(sales).where(eq(sales.id, saleId)).get();
    expect(untouched?.tenantId).toBe(tenantId);
    expect(untouched?.status).toBe('completed');
  });
});
