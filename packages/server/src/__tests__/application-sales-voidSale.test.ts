/**
 * Invariant tests for `application/sales/voidSale`.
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
  customerLedgerEntries,
  customers,
  inventoryBalances,
  managerApprovalRequests,
  operationEffects,
  products,
  sales,
  sites,
  storeCreditAccounts,
  storeCreditMovements,
  syncOutbox,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { addCustomerLedgerPayment } from '../application/customers/addCustomerLedgerPayment.js';
import { readCustomerBalance } from '../services/credit-limit.js';
import { appRouter } from '../trpc/router.js';
import { getProductStockTotal } from '../services/inventory-balances.js';
import {
  resolveLossPreventionSettings,
  writeLossPreventionSettings,
} from '../services/loss-prevention/settings.js';
import { recordOperationStart } from '../services/operation-journal/journal.js';
import { completeSale } from '../application/sales/completeSale.js';
import { voidSale } from '../application/sales/voidSale.js';
import type { CompleteSaleContext } from '../application/sales/types.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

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
  const price = args.price ?? 11.9;
  const now = new Date().toISOString();
  await db.insert(products).values({
    id: productId,
    tenantId,
    name: args.name,
    sku: args.sku,
    price,
    price2: price,
    price3: price,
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
    price,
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

async function seedCompletedCashSale(productId: string) {
  const result = await completeSale(buildContext(), {
    mode: 'fresh',
    customerId: null,
    items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 11.9, discount: 0 }],
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    status: 'completed',
    amountReceived: 11.9,
    discountAmount: 0,
  });
  return (result.sale as { id: string }).id;
}

async function seedCompletedSplitSale(productId: string) {
  const result = await completeSale(buildContext(), {
    mode: 'fresh',
    customerId: null,
    items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 100, discount: 0 }],
    payments: [
      { method: 'cash', amount: 30, reference: null },
      { method: 'card', amount: 70, reference: 'card-auth-vd-split' },
    ],
    paymentMethod: 'cash',
    paymentStatus: 'paid',
    status: 'completed',
    discountAmount: 0,
  });
  return (result.sale as { id: string }).id;
}

async function seedApprovedVoidGrant(saleId: string): Promise<string> {
  const id = nanoid();
  const timestamp = new Date().toISOString();
  await getDatabase()
    .insert(managerApprovalRequests)
    .values({
      id,
      tenantId,
      siteId,
      requesterId: userId,
      action: 'sale_void',
      status: 'approved',
      reason: 'Administrator verified the void',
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
    email: `void-approver-${approvalApproverId}@example.test`,
    name: 'Void Approver',
    passwordHash: 'not-used-by-router-tests',
    role: 'admin',
    isActive: true,
  });

  const reg = await registerDeviceService(db, {
    tenantId,
    userId,
    kind: 'web',
    name: 'application-sales-voidSale.test',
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
    registerName: 'voidSale-app register',
    openingFloat: 200,
    denominations: [{ value: 100, count: 2 }],
  });
  cashSessionId = session.id;
});

afterAll(async () => {
  await server.close();
});

describe('voidSale (open session)', () => {
  it('reverses stock, flips status to voided, and inserts a refund cash movement against the original session', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void open', sku: 'VD-OPEN', stock: 10 });
    const saleId = await seedCompletedCashSale(productId);

    const cashMovementsBefore = await db
      .select()
      .from(cashMovements)
      .where(eq(cashMovements.referenceId, saleId))
      .all();
    expect(cashMovementsBefore.length).toBe(1); // sale movement only

    await voidSale(buildContext(), { id: saleId, reason: 'wrong customer' });

    const after = await db
      .select({ status: sales.status })
      .from(sales)
      .where(eq(sales.id, saleId))
      .get();
    expect(after?.status).toBe('voided');

    const stock = getProductStockTotal(db, tenantId, productId);
    expect(stock).toBe(10);

    const cashMovementsAfter = await db
      .select({ type: cashMovements.type, amount: cashMovements.amount })
      .from(cashMovements)
      .where(eq(cashMovements.referenceId, saleId))
      .orderBy(asc(cashMovements.createdAt))
      .all();
    expect(cashMovementsAfter.length).toBe(2);
    expect(cashMovementsAfter[1]?.type).toBe('refund');
  });

  it('reverses only the persisted cash amount for split tenders', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Void split cash',
      sku: 'VD-SPLIT-CASH',
      stock: 10,
      price: 100,
    });
    const saleId = await seedCompletedSplitSale(productId);

    await voidSale(buildContext(), { id: saleId, reason: 'split void' });

    const movements = await db
      .select({ type: cashMovements.type, amount: cashMovements.amount })
      .from(cashMovements)
      .where(and(eq(cashMovements.tenantId, tenantId), eq(cashMovements.referenceId, saleId)))
      .all();
    expect(movements.find(movement => movement.type === 'sale')?.amount).toBe(30);
    expect(movements.find(movement => movement.type === 'refund')?.amount).toBe(30);
  });
});

describe('voidSale ( approval boundary)', () => {
  it('requires an admin grant from a manager and leaves the sale unchanged on denial', async () => {
    const productId = await seedProduct({
      name: 'Void grant denied',
      sku: `VD-GRANT-DENIED-${nanoid()}`,
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);

    await expect(
      voidSale(buildContext({ user: { id: userId, role: 'manager' } }), { id: saleId })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'MANAGER_APPROVAL_REQUIRED' }),
    });
    const unchanged = await getDatabase()
      .select({ status: sales.status })
      .from(sales)
      .where(eq(sales.id, saleId))
      .get();
    expect(unchanged?.status).toBe('completed');
  });

  it('atomically consumes the manager grant and links requester and approver evidence', async () => {
    const productId = await seedProduct({
      name: 'Void grant consumed',
      sku: `VD-GRANT-OK-${nanoid()}`,
      stock: 5,
    });
    const saleId = await seedCompletedCashSale(productId);
    const approvalRequestId = await seedApprovedVoidGrant(saleId);

    await voidSale(buildContext({ user: { id: userId, role: 'manager' } }), {
      id: saleId,
      approvalRequestId,
      reason: 'Wrong customer',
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
          eq(auditLogs.action, 'sale.void'),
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

  it('forces a manager through the shift void cap and tags the completed audit session', async () => {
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
            voids: { enabled: true, maxCount: 0, maxAmount: 0 },
          },
        },
      },
    });
    try {
      const productId = await seedProduct({
        name: 'Void shift cap manager',
        sku: `VD-SHIFT-CAP-${nanoid()}`,
        stock: 5,
      });
      const saleId = await seedCompletedCashSale(productId);
      const managerContext = buildContext({ user: { id: userId, role: 'manager' } });

      await expect(voidSale(managerContext, { id: saleId })).rejects.toMatchObject({
        cause: expect.objectContaining({ errorCode: 'MANAGER_APPROVAL_REQUIRED' }),
      });

      const approvalRequestId = await seedApprovedVoidGrant(saleId);
      await voidSale(managerContext, { id: saleId, approvalRequestId });

      const audit = db
        .select({ metadata: auditLogs.metadata })
        .from(auditLogs)
        .where(
          and(
            eq(auditLogs.action, 'sale.void'),
            eq(auditLogs.resourceId, saleId),
            eq(auditLogs.actorId, userId)
          )
        )
        .get();
      expect(audit?.metadata).toMatchObject({
        approvalRequestId,
        approvedBy: approvalApproverId,
        lossPreventionCashSessionId: cashSessionId,
      });
    } finally {
      writeLossPreventionSettings(db, tenantId, previous);
    }
  });
});

describe('voidSale (closed session)', () => {
  it('records the cash refund in the active open shift when the original session is closed', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Void closed active',
      sku: 'VD-CLOSED-ACT',
      stock: 10,
    });
    const saleId = await seedCompletedCashSale(productId);

    // Close the original session and open a fresh active shift for the operator.
    await db
      .update(cashSessions)
      .set({ status: 'closed' })
      .where(eq(cashSessions.id, cashSessionId))
      .run();

    const activeSessionId = nanoid();
    const now = new Date().toISOString();

    try {
      await db.insert(cashSessions).values({
        id: activeSessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Actual',
        status: 'open',
        openingFloat: 100,
        expectedBalance: 100,
        openingCountDenominations: [],
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      });

      await voidSale(buildContext(), { id: saleId });

      const after = await db
        .select({ status: sales.status })
        .from(sales)
        .where(eq(sales.id, saleId))
        .get();
      expect(after?.status).toBe('voided');

      const stock = getProductStockTotal(db, tenantId, productId);
      expect(stock).toBe(10);

      const refundMovements = await db
        .select()
        .from(cashMovements)
        .where(and(eq(cashMovements.referenceId, saleId), eq(cashMovements.type, 'refund')))
        .all();
      expect(refundMovements).toHaveLength(1);
      expect(refundMovements[0]?.sessionId).toBe(activeSessionId);
      expect(refundMovements[0]?.amount).toBe(11.9);

      const activeAfter = await db
        .select({ expectedBalance: cashSessions.expectedBalance })
        .from(cashSessions)
        .where(eq(cashSessions.id, activeSessionId))
        .get();
      expect(activeAfter?.expectedBalance).toBe(88.1);

      const audit = await db
        .select({ metadata: auditLogs.metadata })
        .from(auditLogs)
        .where(and(eq(auditLogs.resourceId, saleId), eq(auditLogs.action, 'sale.void')))
        .get();
      expect(audit?.metadata).toMatchObject({ reversedCashSessionId: activeSessionId });
    } finally {
      await db
        .update(cashSessions)
        .set({ status: 'closed' })
        .where(eq(cashSessions.id, activeSessionId))
        .run();
      await db
        .update(cashSessions)
        .set({ status: 'open' })
        .where(eq(cashSessions.id, cashSessionId))
        .run();
    }
  });

  it('rejects voiding a cash sale from a closed shift when no active cash session is open', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Void closed none',
      sku: 'VD-CLOSED-NONE',
      stock: 10,
    });
    const saleId = await seedCompletedCashSale(productId);

    await db
      .update(cashSessions)
      .set({ status: 'closed' })
      .where(eq(cashSessions.id, cashSessionId))
      .run();

    try {
      await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
        cause: { errorCode: 'CASH_SESSION_REQUIRED' },
      });

      const after = await db
        .select({ status: sales.status })
        .from(sales)
        .where(eq(sales.id, saleId))
        .get();
      expect(after?.status).toBe('completed');
      expect(getProductStockTotal(db, tenantId, productId)).toBe(9);
    } finally {
      await db
        .update(cashSessions)
        .set({ status: 'open' })
        .where(eq(cashSessions.id, cashSessionId))
        .run();
    }
  });

  it('allows voiding a non-cash sale from a closed shift without an active cash session', async () => {
    const db = getDatabase();
    const productId = await seedProduct({
      name: 'Void closed card',
      sku: 'VD-CLOSED-CARD',
      stock: 10,
    });
    const cardSale = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId: null,
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 11.9, discount: 0 }],
      paymentMethod: 'card',
      paymentStatus: 'paid',
      status: 'completed',
      discountAmount: 0,
    });
    const saleId = cardSale.sale.id;

    await db
      .update(cashSessions)
      .set({ status: 'closed' })
      .where(eq(cashSessions.id, cashSessionId))
      .run();

    try {
      await voidSale(buildContext(), { id: saleId });

      const after = await db
        .select({ status: sales.status })
        .from(sales)
        .where(eq(sales.id, saleId))
        .get();
      expect(after?.status).toBe('voided');
      expect(getProductStockTotal(db, tenantId, productId)).toBe(10);

      const refundMovements = await db
        .select()
        .from(cashMovements)
        .where(and(eq(cashMovements.referenceId, saleId), eq(cashMovements.type, 'refund')))
        .all();
      expect(refundMovements).toHaveLength(0);
    } finally {
      await db
        .update(cashSessions)
        .set({ status: 'open' })
        .where(eq(cashSessions.id, cashSessionId))
        .run();
    }
  });

  it('rejects voiding a closed-shift cash sale when the active drawer lacks sufficient balance', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void low cash', sku: 'VD-LOW-CASH', stock: 10 });
    const saleId = await seedCompletedCashSale(productId);

    await db
      .update(cashSessions)
      .set({ status: 'closed' })
      .where(eq(cashSessions.id, cashSessionId))
      .run();

    const lowBalanceSessionId = nanoid();
    const now = new Date().toISOString();
    try {
      await db.insert(cashSessions).values({
        id: lowBalanceSessionId,
        tenantId,
        siteId,
        cashierId: userId,
        registerName: 'Caja Sin Fondo',
        status: 'open',
        openingFloat: 5,
        expectedBalance: 5,
        openingCountDenominations: [],
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      });

      await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
        cause: { errorCode: 'CASH_SESSION_INSUFFICIENT_BALANCE' },
      });
      expect(
        await db.select({ status: sales.status }).from(sales).where(eq(sales.id, saleId)).get()
      ).toEqual({ status: 'completed' });
      expect(getProductStockTotal(db, tenantId, productId)).toBe(9);
    } finally {
      await db
        .update(cashSessions)
        .set({ status: 'closed' })
        .where(eq(cashSessions.id, lowBalanceSessionId))
        .run();
      await db
        .update(cashSessions)
        .set({ status: 'open' })
        .where(eq(cashSessions.id, cashSessionId))
        .run();
    }
  });

  it('rejects voiding a closed-shift cash sale from a different site', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void cross site', sku: 'VD-XSITE', stock: 10 });
    const saleId = await seedCompletedCashSale(productId);

    await db
      .update(cashSessions)
      .set({ status: 'closed' })
      .where(eq(cashSessions.id, cashSessionId))
      .run();

    try {
      await expect(
        voidSale(buildContext({ siteId: 'other-site-id' }), { id: saleId })
      ).rejects.toMatchObject({
        cause: { errorCode: 'SALE_VOID_SITE_MISMATCH' },
      });
      expect(
        await db.select({ status: sales.status }).from(sales).where(eq(sales.id, saleId)).get()
      ).toEqual({ status: 'completed' });
    } finally {
      await db
        .update(cashSessions)
        .set({ status: 'open' })
        .where(eq(cashSessions.id, cashSessionId))
        .run();
    }
  });
});

describe('voidSale (state guards)', () => {
  it('rejects already-voided sales', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void double', sku: 'VD-2X', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    await db.update(sales).set({ status: 'voided' }).where(eq(sales.id, saleId)).run();

    await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/voided/i),
    });
  });

  it('rejects refunded sales', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void refunded', sku: 'VD-REF', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    await db.update(sales).set({ returnState: 'refunded' }).where(eq(sales.id, saleId)).run();

    await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/refunded/i),
    });
  });

  it('rejects partially refunded sales so the original ticket cannot be reversed twice', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void partial refund', sku: 'VD-PREF', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    await db
      .update(sales)
      .set({ returnState: 'partially_refunded' })
      .where(eq(sales.id, saleId))
      .run();

    await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/refunded/i),
    });
    expect(
      await db.select({ status: sales.status }).from(sales).where(eq(sales.id, saleId)).get()
    ).toEqual({ status: 'completed' });
  });

  it('rejects non-completed (draft) sales', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void draft', sku: 'VD-DRFT', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    await db.update(sales).set({ status: 'draft' }).where(eq(sales.id, saleId)).run();

    await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/completed/i),
    });
  });

  it('rejects sales without line items', async () => {
    const db = getDatabase();
    const saleId = nanoid();
    const now = new Date().toISOString();
    await db.insert(sales).values({
      id: saleId,
      tenantId,
      saleNumber: `VD-EMPTY-${nanoid(6)}`,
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

    await expect(voidSale(buildContext(), { id: saleId })).rejects.toMatchObject({
      message: expect.stringMatching(/items/i),
    });
  });
});

describe('voidSale (independent of caller cash session)', () => {
  it('voids against the original open session without requiring the caller to hold their own session', async () => {
    const productId = await seedProduct({ name: 'Void no-active', sku: 'VD-NOACT', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);

    // A different admin (with no open cash session of their own) can still void
    // the sale because the original cash session is open.
    await expect(
      voidSale(buildContext({ user: { id: approvalApproverId, role: 'admin' } }), { id: saleId })
    ).resolves.toBeTruthy();
  });
});

describe('voidSale (journal effects)', () => {
  it('emits sale_row + inventory_movement + cash_movement (when session open) + outbox_enqueue:sync + audit_log when the envelope is present', async () => {
    const db = getDatabase();
    const productId = await seedProduct({ name: 'Void journal', sku: 'VD-JE', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);

    const operationId = nanoid();
    const reg = await registerDeviceService(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'voidSale.journal',
    });
    await recordOperationStart(db, {
      tenantId,
      operationId,
      operationKind: 'sales.void',
      deviceId: reg.deviceId,
      userId,
      requestHash: 'vd-journal',
    });

    const result = await voidSale(buildContext({ envelope: { operationId } }), {
      id: saleId,
    });
    expect(result.journalEventId).toBeTruthy();

    const effects = await db
      .select({
        kind: operationEffects.kind,
      })
      .from(operationEffects)
      .where(eq(operationEffects.operationEventId, result.journalEventId!))
      .all();
    const kinds = effects.map(eff => eff.kind);
    expect(kinds).toContain('sale_row');
    expect(kinds).toContain('inventory_movement');
    expect(kinds).toContain('cash_movement');
    expect(kinds).toContain('outbox_enqueue:sync');
    expect(kinds).toContain('audit_log');
  });

  it('caps credit-sale debt reversal at remaining owed balance and issues store credit for collected excess without touching drawer cash', async () => {
    const db = getDatabase();
    const customerId = nanoid();
    const now = new Date().toISOString();
    await db.insert(customers).values({
      id: customerId,
      tenantId,
      name: 'Cliente Anulación Abonada',
      creditLimit: 100_000,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const productId = await seedProduct({
      name: 'Producto Crédito Anulado',
      sku: `VD-CR-${nanoid(6)}`,
      stock: 5,
      price: 40_000,
    });
    const completed = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId,
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 40_000, discount: 0 }],
      payments: [{ method: 'credit', amount: 40_000, reference: null }],
      paymentMethod: 'credit',
      paymentStatus: 'pending',
      status: 'completed',
      discountAmount: 0,
    });
    const saleId = (completed.sale as { id: string }).id;
    expect(readCustomerBalance(db, tenantId, customerId)).toBe(40_000);

    await addCustomerLedgerPayment(
      { db, tenantId, siteId, user: { id: userId } },
      { customerId, amount: 35_000, paymentMethod: 'transfer', note: 'Abono transferencia' }
    );
    expect(readCustomerBalance(db, tenantId, customerId)).toBe(5_000);

    const operationId = nanoid();
    const reg = await registerDeviceService(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'voidSale.creditCollected',
    });
    await recordOperationStart(db, {
      tenantId,
      operationId,
      operationKind: 'sales.void',
      deviceId: reg.deviceId,
      userId,
      requestHash: `vd-cr-${saleId}`,
    });
    const voidResult = await voidSale(buildContext({ envelope: { operationId } }), {
      id: saleId,
      reason: 'Error de digitación',
    });

    expect(readCustomerBalance(db, tenantId, customerId)).toBe(0);
    const effects = await db
      .select({ kind: operationEffects.kind })
      .from(operationEffects)
      .where(eq(operationEffects.operationEventId, voidResult.journalEventId!))
      .all();
    expect(effects.map(effect => effect.kind)).toEqual(
      expect.arrayContaining(['customer_ledger_entry', 'store_credit_movement'])
    );
    const storeAccount = await db
      .select({ id: storeCreditAccounts.id, balance: storeCreditAccounts.balance })
      .from(storeCreditAccounts)
      .where(
        and(
          eq(storeCreditAccounts.tenantId, tenantId),
          eq(storeCreditAccounts.customerId, customerId)
        )
      )
      .get();
    expect(storeAccount).toMatchObject({ balance: 35_000 });

    const issueMovement = await db
      .select()
      .from(storeCreditMovements)
      .where(
        and(
          eq(storeCreditMovements.tenantId, tenantId),
          eq(storeCreditMovements.saleId, saleId),
          eq(storeCreditMovements.kind, 'issue')
        )
      )
      .get();
    expect(issueMovement).toMatchObject({
      saleReturnId: null,
      amount: 35_000,
      balanceAfter: 35_000,
    });

    const cashRefunds = await db
      .select()
      .from(cashMovements)
      .where(
        and(
          eq(cashMovements.tenantId, tenantId),
          eq(cashMovements.referenceId, saleId),
          eq(cashMovements.type, 'refund')
        )
      )
      .all();
    expect(cashRefunds).toEqual([]);

    const outboxAccountRows = await db
      .select({ operation: syncOutbox.operation })
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, tenantId),
          eq(syncOutbox.entityType, 'store_credit_accounts'),
          eq(syncOutbox.entityId, storeAccount!.id)
        )
      )
      .all();
    expect(outboxAccountRows).toEqual([{ operation: 'create' }]);
  });

  it('issues whole-unit store credit when voiding a credit sale with a fractional customer balance', async () => {
    const db = getDatabase();
    const customerId = nanoid();
    const now = new Date().toISOString();
    await db.insert(customers).values({
      id: customerId,
      tenantId,
      name: 'Cliente Saldo Fraccionado',
      creditLimit: 100_000,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const productId = await seedProduct({
      name: 'Producto Saldo Fraccionado',
      sku: `VD-FR-${nanoid(6)}`,
      stock: 5,
      price: 40_000,
    });
    const completed = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId,
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 40_000, discount: 0 }],
      payments: [{ method: 'credit', amount: 40_000, reference: null }],
      paymentMethod: 'credit',
      paymentStatus: 'pending',
      status: 'completed',
      discountAmount: 0,
    });
    const saleId = (completed.sale as { id: string }).id;
    // The fixture tenant defaults to a two-decimal currency; pesos have no cents.
    await db.update(sales).set({ currencyCode: 'COP' }).where(eq(sales.id, saleId)).run();
    await addCustomerLedgerPayment(
      { db, tenantId, siteId, user: { id: userId } },
      { customerId, amount: 35_000.5, paymentMethod: 'transfer', note: 'Abono con centavos' }
    );
    expect(readCustomerBalance(db, tenantId, customerId)).toBe(4_999.5);

    await voidSale(buildContext(), { id: saleId, reason: 'Error de digitación' });

    const issued = await db
      .select({ amount: storeCreditMovements.amount })
      .from(storeCreditMovements)
      .where(
        and(eq(storeCreditMovements.tenantId, tenantId), eq(storeCreditMovements.saleId, saleId))
      )
      .all();
    expect(issued).toEqual([{ amount: 35_001 }]);
    expect(readCustomerBalance(db, tenantId, customerId)).toBe(0.5);
  });

  it('does not mint store credit when voiding a legacy credit sale with no ledger booking', async () => {
    const db = getDatabase();
    const customerId = nanoid();
    const now = new Date().toISOString();
    await db.insert(customers).values({
      id: customerId,
      tenantId,
      name: 'Cliente Crédito Heredado',
      creditLimit: 100_000,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const productId = await seedProduct({
      name: 'Producto Crédito Heredado',
      sku: `VD-LG-${nanoid(6)}`,
      stock: 5,
      price: 15_000,
    });
    const completed = await completeSale(buildContext(), {
      mode: 'fresh',
      customerId,
      items: [{ productId, unitId: baseUnitId, quantity: 1, unitPrice: 15_000, discount: 0 }],
      payments: [{ method: 'credit', amount: 15_000, reference: null }],
      paymentMethod: 'credit',
      paymentStatus: 'pending',
      status: 'completed',
      discountAmount: 0,
    });
    const saleId = (completed.sale as { id: string }).id;
    await db
      .delete(customerLedgerEntries)
      .where(
        and(
          eq(customerLedgerEntries.tenantId, tenantId),
          eq(customerLedgerEntries.referenceSaleId, saleId)
        )
      )
      .run();
    expect(readCustomerBalance(db, tenantId, customerId)).toBe(0);

    await voidSale(buildContext(), { id: saleId, reason: 'Venta heredada' });

    const issued = await db
      .select({ id: storeCreditMovements.id })
      .from(storeCreditMovements)
      .where(
        and(eq(storeCreditMovements.tenantId, tenantId), eq(storeCreditMovements.saleId, saleId))
      )
      .all();
    expect(issued).toEqual([]);
    expect(readCustomerBalance(db, tenantId, customerId)).toBe(0);
  });
});

describe('voidSale (multi-tenant isolation)', () => {
  it('refuses a sale that belongs to another tenant', async () => {
    const db = getDatabase();
    const otherTenantId = nanoid();
    const now = new Date().toISOString();
    await db.insert(tenants).values({
      id: otherTenantId,
      name: 'Foreign tenant for voidSale',
      slug: `iso-vd-${nanoid(6).toLowerCase()}`,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const productId = await seedProduct({ name: 'Void Iso', sku: 'VD-ISO', stock: 5 });
    const saleId = await seedCompletedCashSale(productId);
    // The other tenant addresses this tenant's sale by id: it must not resolve.
    await expect(
      voidSale(buildContext({ tenantId: otherTenantId }), { id: saleId })
    ).rejects.toMatchObject({
      code: 'NOT_FOUND',
      cause: { errorCode: 'SALE_NOT_FOUND' },
    });

    const untouched = await db.select().from(sales).where(eq(sales.id, saleId)).get();
    expect(untouched?.tenantId).toBe(tenantId);
    expect(untouched?.status).toBe('completed');
  });
});
