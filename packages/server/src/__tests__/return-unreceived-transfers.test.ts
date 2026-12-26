import { randomUUID } from 'node:crypto';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  customers,
  inventoryBalances,
  products,
  saleItems,
  salePayments,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
  sites,
  storeCreditAccounts,
  tenants,
  unitXProduct,
  units,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { completeSale } from '../application/sales/completeSale.js';
import { getSaleRecord } from '../application/sales/sale-read.js';
import { previewSaleReturn, returnSale } from '../application/sales/partialReturnSale.js';
import type { CompleteSaleContext } from '../application/sales/types.js';
import {
  listPendingTransfers,
  registerManualDeposit,
  resolveTransferReconciliation,
} from '../services/payments/transfer-reconciliation.js';
import { computeComprehensiveDayCloseReport } from '../services/reports/comprehensive-day-close.js';
import { calendarDayInTimeZone } from '../services/reports/day-window.js';
import { resolveTenantLocale } from '../services/tenant-locale.js';
import { readCustomerBalance } from '../services/credit-limit.js';
import { ServerErrorWithCode } from '../lib/errorCodes.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

function errorCodeOf(error: unknown): string | undefined {
  if (error && typeof error === 'object' && 'cause' in error) {
    const cause = (error as { cause?: unknown }).cause;
    if (cause instanceof ServerErrorWithCode) return cause.errorCode;
  }
  return undefined;
}

describe('devoluciones con transferencias no recibidas o parciales', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let userId: string;
  let siteId: string;
  let unitId: string;
  let customerId: string;
  let callerContext: ReturnType<typeof makeFreshContextFactory>;

  function context(overrides: Partial<CompleteSaleContext> = {}): CompleteSaleContext {
    return {
      db: getDatabase(),
      tenantId,
      siteId,
      user: { id: userId, role: 'admin' },
      envelope: null,
      deviceId: null,
      ...overrides,
    };
  }

  async function seedProduct(name: string, price: number, stock = 20) {
    const db = getDatabase();
    const id = nanoid();
    const now = new Date().toISOString();
    await db.insert(products).values({
      id,
      tenantId,
      name,
      sku: `sku-${randomUUID()}`,
      price,
      price2: price,
      price3: price,
      cost: Math.round(price * 0.5),
      marginPercent1: 0,
      marginPercent2: 0,
      marginPercent3: 0,
      marginAmount1: 0,
      marginAmount2: 0,
      marginAmount3: 0,
      taxRate: 0,
      initialCost: Math.round(price * 0.5),
      minStock: 0,
      tracksLots: false,
      tracksSerials: false,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(unitXProduct).values({
      id: nanoid(),
      productId: id,
      unitId,
      equivalence: 1,
      price,
      isBase: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(inventoryBalances).values({
      id: nanoid(),
      tenantId,
      siteId,
      productId: id,
      onHand: stock,
      reserved: 0,
      createdAt: now,
      updatedAt: now,
    });
    return id;
  }

  async function seedCustomer(name: string, creditLimit?: number) {
    const db = getDatabase();
    const id = nanoid();
    const now = new Date().toISOString();
    await db.insert(customers).values({
      id,
      tenantId,
      name,
      email: `${id}@ejemplo.local`,
      ...(creditLimit !== undefined ? { creditLimit } : {}),
      createdAt: now,
      updatedAt: now,
    });
    return id;
  }

  function firstSaleItem(saleId: string) {
    const row = getDatabase().select().from(saleItems).where(eq(saleItems.saleId, saleId)).get();
    if (!row) throw new Error('Se esperaba línea de venta');
    return row;
  }

  async function createSale(args: {
    customerId?: string | null;
    productId: string;
    quantity: number;
    unitPrice: number;
    payments: Array<{
      method: 'cash' | 'transfer' | 'credit';
      amount: number;
      reference?: string;
    }>;
    paymentStatus?: 'paid' | 'partial' | 'pending';
  }) {
    const completed = await completeSale(context(), {
      mode: 'fresh',
      customerId: args.customerId ?? null,
      items: [
        {
          productId: args.productId,
          unitId,
          quantity: args.quantity,
          unitPrice: args.unitPrice,
          discount: 0,
        },
      ],
      paymentMethod: args.payments[0]?.method ?? 'transfer',
      paymentStatus: args.paymentStatus ?? 'paid',
      status: 'completed',
      discountAmount: 0,
      payments: args.payments,
    });
    return completed.sale as { id: string; saleNumber: string };
  }

  function transferPaymentRow(saleId: string) {
    const row = getDatabase()
      .select()
      .from(salePayments)
      .where(
        and(
          eq(salePayments.tenantId, tenantId),
          eq(salePayments.saleId, saleId),
          eq(salePayments.method, 'transfer')
        )
      )
      .get();
    if (!row) throw new Error('Se esperaba pago por transferencia');
    return row;
  }

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const user = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!user) throw new Error('Se esperaba usuario administrador');
    tenantId = user.tenantId;
    userId = user.id;
    const site = await db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!site) throw new Error('Se esperaba sede activa');
    siteId = site.id;
    const unit = await db
      .select()
      .from(units)
      .where(and(eq(units.tenantId, tenantId), eq(units.abbreviation, 'UND')))
      .get();
    if (!unit) throw new Error('Se esperaba unidad UND');
    unitId = unit.id;
    customerId = await seedCustomer('Cliente de prueba');
    const device = await registerDevice(db, {
      tenantId,
      userId,
      kind: 'web',
      name: 'return-unreceived-transfers.test',
    });
    callerContext = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: user.email,
      defaultRole: 'admin',
      siteId,
      deviceId: device.deviceId,
    });
    await appRouter.createCaller(callerContext()).cashSessions.open({
      registerName: 'Caja transferencias',
      openingFloat: 500000,
      denominations: [{ value: 100000, count: 5 }],
    });
  });

  afterAll(async () => server.close());

  it('limita el saldo a favor al efectivo recibido y cancela la transferencia pendiente en pago mixto', async () => {
    const db = getDatabase();
    const freshCustomer = await seedCustomer('Cliente pago mixto');
    const productId = await seedProduct('Camisa lino', 100000);
    const sale = await createSale({
      customerId: freshCustomer,
      productId,
      quantity: 1,
      unitPrice: 100000,
      payments: [
        { method: 'transfer', amount: 60000 },
        { method: 'cash', amount: 40000 },
      ],
    });
    const saleId = sale.id;
    const transferPayment = transferPaymentRow(saleId);
    expect(transferPayment.confirmationStatus).toBe('pending');

    const preview = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      destination: 'store_credit',
    });
    expect(preview.refundAmount).toBe(100000);
    expect(preview.cancelledTransferAmount).toBe(60000);
    expect(preview.transferReceivedAmount).toBe(0);
    expect(preview.storeCreditIssueAmount).toBe(40000);
    expect(preview.allocations).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          salePaymentId: transferPayment.id,
          originalMethod: 'transfer',
          destination: 'cancelled_transfer',
          amount: 60000,
        }),
        expect.objectContaining({
          originalMethod: 'cash',
          destination: 'store_credit',
          amount: 40000,
        }),
      ])
    );

    await returnSale(context(), {
      id: saleId,
      destination: 'store_credit',
      reason: 'other',
      expectedSettlement: {
        customerLedgerReceivableAmount: preview.customerLedgerReceivableAmount,
        storeCreditIssueAmount: preview.storeCreditIssueAmount,
        cancelledTransferAmount: preview.cancelledTransferAmount,
        externalAmount: preview.externalAmount,
      },
    });

    const account = db
      .select()
      .from(storeCreditAccounts)
      .where(
        and(
          eq(storeCreditAccounts.tenantId, tenantId),
          eq(storeCreditAccounts.customerId, freshCustomer)
        )
      )
      .get();
    expect(account?.balance).toBe(40000);

    const updatedTransfer = transferPaymentRow(saleId);
    expect(updatedTransfer.confirmationStatus).toBe('cancelled');
    expect(updatedTransfer.confirmationSource).toBeNull();
    expect(updatedTransfer.confirmedBy).toBeNull();
    expect(updatedTransfer.confirmedAt).toBeNull();

    const pending = listPendingTransfers(db, { tenantId, siteId });
    expect(pending.find(row => row.salePaymentId === transferPayment.id)).toBeUndefined();

    const cancelAudit = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_cancelled'),
          eq(auditLogs.resourceId, saleId)
        )
      )
      .all();
    expect(cancelAudit).toHaveLength(1);
    expect(cancelAudit[0]?.after).toMatchObject({
      salePaymentId: transferPayment.id,
      cancelledAmount: 60000,
      previousStatus: 'pending',
      newStatus: 'cancelled',
      remainingExpected: 0,
      appliedAmount: 0,
    });

    const record = await getSaleRecord(db, tenantId, saleId);
    const readTransfer = record?.payments.find(p => p.id === transferPayment.id);
    expect(readTransfer).toMatchObject({
      returnedAmount: 0,
      cancelledAmount: 60000,
      remainingAmount: 0,
    });
    expect(record?.returns.at(-1)?.cancelledTransferAmount).toBe(60000);
  });

  it('permite devolver a medio original sin referencia externa cuando la transferencia pendiente no recibió abonos', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Chaqueta', 60000);
    const sale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 60000,
      payments: [{ method: 'transfer', amount: 60000 }],
    });
    const saleId = sale.id;
    const transferPayment = transferPaymentRow(saleId);

    const preview = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      destination: 'original',
    });
    expect(preview.externalAmount).toBe(0);
    expect(preview.cancelledTransferAmount).toBe(60000);

    await returnSale(context(), {
      id: saleId,
      destination: 'original',
      reason: 'other',
    });

    expect(transferPaymentRow(saleId).confirmationStatus).toBe('cancelled');
    expect(
      listPendingTransfers(db, { tenantId, siteId }).find(
        row => row.salePaymentId === transferPayment.id
      )
    ).toBeUndefined();
  });

  it('cambia transferencia reportada por cliente a rechazada y registra abono tardío como evidencia no aplicada', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Zapatos', 80000);
    const sale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 80000,
      payments: [{ method: 'transfer', amount: 80000 }],
    });
    const saleId = sale.id;
    const transferPayment = transferPaymentRow(saleId);

    db.update(salePayments)
      .set({ confirmationStatus: 'customer_reported' })
      .where(and(eq(salePayments.id, transferPayment.id), eq(salePayments.tenantId, tenantId)))
      .run();

    await returnSale(context(), {
      id: saleId,
      destination: 'original',
      reason: 'other',
    });

    expect(transferPaymentRow(saleId).confirmationStatus).toBe('rejected');
    expect(
      listPendingTransfers(db, { tenantId, siteId }).find(
        row => row.salePaymentId === transferPayment.id
      )
    ).toBeUndefined();

    // También verificamos depósito tardío en una transferencia cancelada al 100%
    const productB = await seedProduct('Cinturón', 50000);
    const saleB = await createSale({
      productId: productB,
      quantity: 1,
      unitPrice: 50000,
      payments: [{ method: 'transfer', amount: 50000 }],
    });
    const transferB = transferPaymentRow(saleB.id);
    await returnSale(context(), {
      id: saleB.id,
      destination: 'original',
      reason: 'other',
    });
    expect(transferPaymentRow(saleB.id).confirmationStatus).toBe('cancelled');

    const lateDeposit = registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleB.id,
      salePaymentId: transferB.id,
      verifiedAmount: 50000,
      reference: 'abono-tardio-banco',
      valueDate: null,
      note: 'Llegó después de cancelar',
    });
    expect(lateDeposit).toEqual({
      appliedAmount: 0,
      surplusAmount: 0,
      status: 'needs_reconciliation',
    });
    const depositAudit = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed'),
          eq(auditLogs.resourceId, saleB.id)
        )
      )
      .get();
    expect(depositAudit?.after).toMatchObject({
      notAppliedReason: 'tender_cancelled',
      appliedAmount: 0,
    });
  });

  it('cancela saldo pendiente primero y reembolsa solo lo abonado en devolución total y en dos devoluciones parciales', async () => {
    const db = getDatabase();
    // Caso A: abono parcial de 30k en transferencia de 100k + devolución total
    const productA = await seedProduct('Mochila', 100000);
    const saleA = await createSale({
      productId: productA,
      quantity: 1,
      unitPrice: 100000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const transferA = transferPaymentRow(saleA.id);
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleA.id,
      salePaymentId: transferA.id,
      verifiedAmount: 30000,
      reference: 'abono-parcial-uno',
      valueDate: null,
      note: null,
    });
    expect(transferPaymentRow(saleA.id).confirmationStatus).toBe('needs_reconciliation');

    const previewA = await previewSaleReturn(db, tenantId, siteId, {
      id: saleA.id,
      destination: 'original',
    });
    expect(previewA.cancelledTransferAmount).toBe(70000);
    expect(previewA.externalAmount).toBe(30000);
    expect(previewA.transferReceivedAmount).toBe(30000);

    await returnSale(context(), {
      id: saleA.id,
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: transferA.id, reference: 'devolucion-banco-30k' }],
    });
    expect(transferPaymentRow(saleA.id).confirmationStatus).toBe('manual_confirmed');

    // Caso B: abono parcial de 30k en transferencia de 100k + dos devoluciones parciales de 50k
    const productB = await seedProduct('Termo', 50000);
    const saleB = await createSale({
      productId: productB,
      quantity: 2,
      unitPrice: 50000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const transferB = transferPaymentRow(saleB.id);
    const itemB = firstSaleItem(saleB.id);
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleB.id,
      salePaymentId: transferB.id,
      verifiedAmount: 30000,
      reference: 'abono-parcial-dos',
      valueDate: null,
      note: null,
    });

    // Devolución 1 (50k): cancela 50k, reembolsa 0
    const previewB1 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
    });
    expect(previewB1.cancelledTransferAmount).toBe(50000);
    expect(previewB1.externalAmount).toBe(0);
    await returnSale(context(), {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
    });
    expect(transferPaymentRow(saleB.id).confirmationStatus).toBe('needs_reconciliation');

    // Devolución 2 (50k): cancela 20k restantes y reembolsa 30k
    const previewB2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
    });
    expect(previewB2.cancelledTransferAmount).toBe(20000);
    expect(previewB2.externalAmount).toBe(30000);
    await returnSale(context(), {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: transferB.id, reference: 'devolucion-banco-b2' }],
    });
    expect(transferPaymentRow(saleB.id).confirmationStatus).toBe('manual_confirmed');
  });

  it('mantiene pendiente el saldo reducido tras devolución parcial, confirma con el depósito exacto y reembolsa en la segunda devolución', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Cuaderno', 20000);
    const sale = await createSale({
      productId,
      quantity: 5,
      unitPrice: 20000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const saleId = sale.id;
    const transfer = transferPaymentRow(saleId);
    const item = firstSaleItem(saleId);

    // Devolución 1 de 40k (2 unidades)
    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 2 }],
      destination: 'original',
      reason: 'other',
    });
    expect(transferPaymentRow(saleId).confirmationStatus).toBe('pending');

    const pendingRow = listPendingTransfers(db, { tenantId, siteId }).find(
      row => row.salePaymentId === transfer.id
    );
    expect(pendingRow).toMatchObject({
      amount: 60000,
      cancelledAmount: 40000,
      appliedAmount: 0,
    });

    // Depósito de 60k liquida el saldo reducido a manual_confirmed
    const deposit = registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId,
      salePaymentId: transfer.id,
      verifiedAmount: 60000,
      reference: 'abono-saldo-reducido',
      valueDate: null,
      note: null,
    });
    expect(deposit).toEqual({
      appliedAmount: 60000,
      surplusAmount: 0,
      status: 'manual_confirmed',
    });
    expect(transferPaymentRow(saleId).confirmationStatus).toBe('manual_confirmed');

    // Devolución 2 de 60k (3 unidades) reembolsa los 60k completos
    const preview2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 3 }],
      destination: 'original',
    });
    expect(preview2.cancelledTransferAmount).toBe(0);
    expect(preview2.externalAmount).toBe(60000);
    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 3 }],
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: transfer.id, reference: 'devolucion-60k' }],
    });
  });

  it('impide anular un depósito que respalda una devolución ya reembolsada', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Audífonos', 100000);
    const sale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 100000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const saleId = sale.id;
    const transfer = transferPaymentRow(saleId);
    const depositKey = `deposito-excedente-${randomUUID()}`;
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId,
      salePaymentId: transfer.id,
      verifiedAmount: 120000,
      reference: 'abono-excedente',
      valueDate: null,
      note: null,
      idempotencyKey: depositKey,
    });

    await returnSale(context(), {
      id: saleId,
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: transfer.id, reference: 'devolucion-100k' }],
    });

    expect(() =>
      resolveTransferReconciliation(db, {
        tenantId,
        siteId,
        actorId: userId,
        saleId,
        salePaymentId: transfer.id,
        resolution: 'void_deposit',
        note: 'Intento de anular depósito ya reembolsado',
        idempotencyKey: `resolucion-${randomUUID()}`,
        voidDepositKey: depositKey,
      })
    ).toThrow(/CONFLICT|reembols|refund/i);
  });

  it('limita la devolución al monto recibido cuando se aceptó un faltante y cuadra el cierre del día', async () => {
    const db = getDatabase();
    const productA = await seedProduct('Lámpara', 100000);
    const saleA = await createSale({
      productId: productA,
      quantity: 1,
      unitPrice: 100000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const transferA = transferPaymentRow(saleA.id);
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleA.id,
      salePaymentId: transferA.id,
      verifiedAmount: 20000,
      reference: 'abono-faltante-a',
      valueDate: null,
      note: null,
    });
    resolveTransferReconciliation(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleA.id,
      salePaymentId: transferA.id,
      resolution: 'accept_shortfall',
      note: 'Se acepta faltante de 80k',
      idempotencyKey: `faltante-a-${randomUUID()}`,
    });

    const previewA = await previewSaleReturn(db, tenantId, siteId, {
      id: saleA.id,
      destination: 'original',
    });
    expect(previewA.cancelledTransferAmount).toBe(80000);
    expect(previewA.externalAmount).toBe(20000);
    expect(previewA.transferReceivedAmount).toBe(20000);

    // Devolución parcial (50k) sobre otro ticket con faltante aceptado (20k recibidos de 100k)
    const productB = await seedProduct('Cojín', 50000);
    const saleB = await createSale({
      productId: productB,
      quantity: 2,
      unitPrice: 50000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const transferB = transferPaymentRow(saleB.id);
    const itemB = firstSaleItem(saleB.id);
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleB.id,
      salePaymentId: transferB.id,
      verifiedAmount: 20000,
      reference: 'abono-faltante-b',
      valueDate: null,
      note: null,
    });
    resolveTransferReconciliation(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleB.id,
      salePaymentId: transferB.id,
      resolution: 'accept_shortfall',
      note: 'Faltante aceptado en ticket B',
      idempotencyKey: `faltante-b-${randomUUID()}`,
    });
    await returnSale(context(), {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
    });

    const locale = await resolveTenantLocale(db, tenantId);
    const today = calendarDayInTimeZone(new Date(), locale.timezone);
    const close = await computeComprehensiveDayCloseReport(db, {
      tenantId,
      date: today,
    });
    const tc = close.transferConfirmations;
    if (!tc) throw new Error('Se esperaba resumen de confirmaciones de transferencia');
    expect(
      Math.round((tc.confirmed + tc.shortfallAccepted + tc.pending + tc.rejected + tc.legacy) * 100)
    ).toBe(Math.round(tc.reported * 100));
    expect(tc.rejected).toBe(0);
    expect(close.readiness.warnings).not.toContain('transfers_rejected');
  });

  it('mantiene sin cambios las transferencias confirmadas (manual, proveedor y legadas)', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Mesa auxiliar', 90000);

    // Confirmada manual con referencia en caja
    const manualSale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 90000,
      payments: [{ method: 'transfer', amount: 90000, reference: 'ref-caja-manual' }],
    });
    const manualPreview = await previewSaleReturn(db, tenantId, siteId, {
      id: manualSale.id,
      destination: 'original',
    });
    expect(manualPreview.cancelledTransferAmount).toBe(0);
    expect(manualPreview.externalAmount).toBe(90000);

    // Confirmada por proveedor
    const providerSale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 90000,
      payments: [{ method: 'transfer', amount: 90000 }],
    });
    const providerPay = transferPaymentRow(providerSale.id);
    db.update(salePayments)
      .set({ confirmationStatus: 'provider_confirmed', confirmationSource: 'provider_webhook' })
      .where(eq(salePayments.id, providerPay.id))
      .run();
    const providerPreview = await previewSaleReturn(db, tenantId, siteId, {
      id: providerSale.id,
      destination: 'original',
    });
    expect(providerPreview.cancelledTransferAmount).toBe(0);
    expect(providerPreview.externalAmount).toBe(90000);

    // Legada con confirmationStatus = null
    const legacySale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 90000,
      payments: [{ method: 'transfer', amount: 90000 }],
    });
    const legacyPay = transferPaymentRow(legacySale.id);
    db.update(salePayments)
      .set({ confirmationStatus: null, confirmationSource: null })
      .where(eq(salePayments.id, legacyPay.id))
      .run();
    const legacyPreview = await previewSaleReturn(db, tenantId, siteId, {
      id: legacySale.id,
      destination: 'original',
    });
    expect(legacyPreview.cancelledTransferAmount).toBe(0);
    expect(legacyPreview.externalAmount).toBe(90000);
  });

  it('rechaza con SALE_RETURN_CHANGED si llega un depósito entre la vista previa y la confirmación', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Silla', 100000);
    const sale = await createSale({
      customerId,
      productId,
      quantity: 1,
      unitPrice: 100000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const saleId = sale.id;
    const transfer = transferPaymentRow(saleId);

    const preview = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      destination: 'store_credit',
    });
    expect(preview.cancelledTransferAmount).toBe(100000);
    expect(preview.storeCreditIssueAmount).toBe(0);

    // Llega un depósito antes de confirmar la devolución
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId,
      salePaymentId: transfer.id,
      verifiedAmount: 40000,
      reference: 'abono-carrera',
      valueDate: null,
      note: null,
    });

    await expect(
      returnSale(context(), {
        id: saleId,
        destination: 'store_credit',
        reason: 'other',
        expectedSettlement: {
          customerLedgerReceivableAmount: preview.customerLedgerReceivableAmount,
          storeCreditIssueAmount: preview.storeCreditIssueAmount,
          cancelledTransferAmount: preview.cancelledTransferAmount,
          externalAmount: preview.externalAmount,
        },
      })
    ).rejects.toSatisfy(err => errorCodeOf(err) === 'SALE_RETURN_CHANGED');
  });

  it('cuadra el cierre del día D cuando la devolución ocurre en D+1 y cuando el abono llega en D+1', async () => {
    const db = getDatabase();
    const dayD = '2026-06-10';
    const dayDInstant = '2026-06-10T16:00:00.000Z';
    const dayDPlus1Instant = '2026-06-11T15:00:00.000Z';

    // Venta 1 en día D: 100k transferencia con abono parcial de 30k en día D, devuelta completa en D+1
    const product1 = await seedProduct('Bolso día D', 100000);
    const sale1 = await createSale({
      productId: product1,
      quantity: 1,
      unitPrice: 100000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const pay1 = transferPaymentRow(sale1.id);
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: sale1.id,
      salePaymentId: pay1.id,
      verifiedAmount: 30000,
      reference: 'abono-dia-d',
      valueDate: null,
      note: null,
    });
    await returnSale(context(), {
      id: sale1.id,
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: pay1.id, reference: 'devolucion-d-mas-1' }],
    });

    // Ubicar venta y depósito en día D, devolución en D+1
    db.update(sales)
      .set({
        createdAt: dayDInstant,
        checkoutCompletedAt: dayDInstant,
        updatedAt: dayDPlus1Instant,
      })
      .where(eq(sales.id, sale1.id))
      .run();
    db.update(salePayments)
      .set({ createdAt: dayDInstant })
      .where(eq(salePayments.id, pay1.id))
      .run();
    db.update(auditLogs)
      .set({ createdAt: dayDInstant })
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, sale1.id),
          eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed')
        )
      )
      .run();
    db.update(saleReturns)
      .set({ createdAt: dayDPlus1Instant, updatedAt: dayDPlus1Instant })
      .where(eq(saleReturns.saleId, sale1.id))
      .run();

    // Venta 2 en día D: 100k pendiente, devolución de 40k en día D, abono de 60k en D+1
    const product2 = await seedProduct('Cartera día D', 20000);
    const sale2 = await createSale({
      productId: product2,
      quantity: 5,
      unitPrice: 20000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const pay2 = transferPaymentRow(sale2.id);
    const item2 = firstSaleItem(sale2.id);
    await returnSale(context(), {
      id: sale2.id,
      items: [{ saleItemId: item2.id, quantity: 2 }],
      destination: 'original',
      reason: 'other',
    });
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: sale2.id,
      salePaymentId: pay2.id,
      verifiedAmount: 60000,
      reference: 'abono-d-mas-1',
      valueDate: null,
      note: null,
    });
    db.update(sales)
      .set({
        createdAt: dayDInstant,
        checkoutCompletedAt: dayDInstant,
        updatedAt: dayDPlus1Instant,
      })
      .where(eq(sales.id, sale2.id))
      .run();
    db.update(salePayments)
      .set({ createdAt: dayDInstant })
      .where(eq(salePayments.id, pay2.id))
      .run();
    db.update(saleReturns)
      .set({ createdAt: dayDInstant, updatedAt: dayDInstant })
      .where(eq(saleReturns.saleId, sale2.id))
      .run();
    db.update(auditLogs)
      .set({ createdAt: dayDPlus1Instant })
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, sale2.id),
          eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed')
        )
      )
      .run();

    const closeDayD = await computeComprehensiveDayCloseReport(db, {
      tenantId,
      date: dayD,
    });
    const tcDayD = closeDayD.transferConfirmations;
    if (!tcDayD) throw new Error('Se esperaba resumen de confirmaciones del día D');
    // Venta 1 aporta 30k confirmados, Venta 2 aporta 60k confirmados -> total 90k reportado y confirmado
    expect(tcDayD.reported).toBe(90000);
    expect(tcDayD.confirmed).toBe(90000);
    expect(tcDayD.pending).toBe(0);
    expect(tcDayD.rejected).toBe(0);
    expect(closeDayD.readiness.warnings).not.toContain('transfers_rejected');
  });

  it('expone la devolución reconciliada en el reporte contable y respeta aislamiento entre tenants e idempotencia', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Cafetera', 100000);
    const sale = await createSale({
      customerId,
      productId,
      quantity: 1,
      unitPrice: 100000,
      payments: [
        { method: 'transfer', amount: 60000 },
        { method: 'cash', amount: 40000 },
      ],
    });
    const saleId = sale.id;
    const transfer = transferPaymentRow(saleId);

    // Llamada idempotente a través del router tRPC con el mismo envelope
    const envelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const caller1 = appRouter.createCaller(callerContext({ envelope }));
    await caller1.sales.returnSale({
      id: saleId,
      destination: 'store_credit',
      reason: 'other',
    });
    const caller2 = appRouter.createCaller(callerContext({ envelope }));
    await caller2.sales.returnSale({
      id: saleId,
      destination: 'store_credit',
      reason: 'other',
    });

    const cancelAudits = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'sale_payment.transfer_cancelled'),
          eq(auditLogs.resourceId, saleId)
        )
      )
      .all();
    expect(cancelAudits).toHaveLength(1);

    const locale = await resolveTenantLocale(db, tenantId);
    const today = calendarDayInTimeZone(new Date(), locale.timezone);
    const accounting = await appRouter
      .createCaller(callerContext())
      .reports.accounting.vouchers({ from: today, to: today });
    const refundVoucher = accounting.vouchers.find(
      v => v.kind === 'refund' && v.saleNumber === sale.saleNumber
    );
    expect(refundVoucher).toBeDefined();
    expect(refundVoucher?.paymentReconciled).toBe(true);
    expect(refundVoucher?.payments).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          method: 'transfer',
          destination: 'cancelled_transfer',
          amount: 60000,
        }),
        expect.objectContaining({
          method: 'cash',
          destination: 'store_credit',
          amount: 40000,
        }),
      ])
    );

    // Verificar aislamiento multi-tenant: una asignación de otro tenant no altera este tenant
    const otherTenantId = `otro-tenant-${randomUUID()}`;
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Otro Tenant',
        slug: `otro-${randomUUID()}`,
        settings: {},
        defaultCurrencyCode: 'COP',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const pendingOther = listPendingTransfers(db, { tenantId: otherTenantId });
    expect(pendingOther).toEqual([]);
    const allocsThisTenant = db
      .select()
      .from(saleReturnPaymentAllocations)
      .where(
        and(
          eq(saleReturnPaymentAllocations.tenantId, tenantId),
          eq(saleReturnPaymentAllocations.salePaymentId, transfer.id)
        )
      )
      .all();
    expect(allocsThisTenant).toHaveLength(1);
    expect(allocsThisTenant[0]?.destination).toBe('cancelled_transfer');
  });

  it('rechaza con SALE_RETURN_CHANGED en devolución a medio original sin referencia externa si llega un depósito antes de confirmar', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Escritorio', 100000);
    const sale = await createSale({
      productId,
      quantity: 1,
      unitPrice: 100000,
      payments: [{ method: 'transfer', amount: 100000 }],
    });
    const saleId = sale.id;
    const transfer = transferPaymentRow(saleId);

    const preview = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      destination: 'original',
    });
    expect(preview.cancelledTransferAmount).toBe(100000);
    expect(preview.externalAmount).toBe(0);

    // Llega un depósito antes de confirmar la devolución
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId,
      salePaymentId: transfer.id,
      verifiedAmount: 40000,
      reference: 'abono-carrera-original',
      valueDate: null,
      note: null,
    });

    await expect(
      returnSale(context(), {
        id: saleId,
        destination: 'original',
        reason: 'other',
        expectedSettlement: {
          customerLedgerReceivableAmount: preview.customerLedgerReceivableAmount,
          storeCreditIssueAmount: preview.storeCreditIssueAmount,
          cancelledTransferAmount: preview.cancelledTransferAmount,
          externalAmount: preview.externalAmount,
        },
      })
    ).rejects.toSatisfy(err => errorCodeOf(err) === 'SALE_RETURN_CHANGED');

    // Cuando expectedSettlement coincide con el nuevo estado (o se omite),
    // sigue exigiendo referencia externa para el monto efectivamente recibido.
    const refreshed = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      destination: 'original',
    });
    expect(refreshed.cancelledTransferAmount).toBe(60000);
    expect(refreshed.externalAmount).toBe(40000);

    await expect(
      returnSale(context(), {
        id: saleId,
        destination: 'original',
        reason: 'other',
        expectedSettlement: {
          customerLedgerReceivableAmount: refreshed.customerLedgerReceivableAmount,
          storeCreditIssueAmount: refreshed.storeCreditIssueAmount,
          cancelledTransferAmount: refreshed.cancelledTransferAmount,
          externalAmount: refreshed.externalAmount,
        },
      })
    ).rejects.toSatisfy(err => errorCodeOf(err) === 'SALE_RETURN_EXTERNAL_REFERENCE_REQUIRED');

    await expect(
      returnSale(context(), {
        id: saleId,
        destination: 'original',
        reason: 'other',
      })
    ).rejects.toSatisfy(err => errorCodeOf(err) === 'SALE_RETURN_EXTERNAL_REFERENCE_REQUIRED');
  });

  it('en devolución parcial de pago mixto cancela primero la transferencia pendiente antes de devolver efectivo', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Camiseta técnica', 50000);
    const sale = await createSale({
      productId,
      quantity: 2,
      unitPrice: 50000,
      payments: [
        { method: 'cash', amount: 40000 },
        { method: 'transfer', amount: 60000 },
      ],
    });
    const saleId = sale.id;
    const item = firstSaleItem(saleId);
    const transfer = transferPaymentRow(saleId);

    // Devolución parcial 1 ($50k): debe cancelar $50k de la transferencia y devolver $0 efectivo
    const preview1 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
    });
    expect(preview1.refundAmount).toBe(50000);
    expect(preview1.cancelledTransferAmount).toBe(50000);
    expect(preview1.cashAmount).toBe(0);
    expect(preview1.externalAmount).toBe(0);

    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
      expectedSettlement: {
        customerLedgerReceivableAmount: preview1.customerLedgerReceivableAmount,
        storeCreditIssueAmount: preview1.storeCreditIssueAmount,
        cancelledTransferAmount: preview1.cancelledTransferAmount,
        externalAmount: preview1.externalAmount,
      },
    });
    expect(transferPaymentRow(saleId).confirmationStatus).toBe('pending');
    expect(
      listPendingTransfers(db, { tenantId, siteId }).find(row => row.salePaymentId === transfer.id)
    ).toMatchObject({ amount: 10000, cancelledAmount: 50000 });

    // Devolución parcial 2 ($50k): cancela los $10k restantes y devuelve $40k en efectivo
    const preview2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
    });
    expect(preview2.refundAmount).toBe(50000);
    expect(preview2.cancelledTransferAmount).toBe(10000);
    expect(preview2.cashAmount).toBe(40000);
    expect(preview2.externalAmount).toBe(0);

    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
      expectedSettlement: {
        customerLedgerReceivableAmount: preview2.customerLedgerReceivableAmount,
        storeCreditIssueAmount: preview2.storeCreditIssueAmount,
        cancelledTransferAmount: preview2.cancelledTransferAmount,
        externalAmount: preview2.externalAmount,
      },
    });
    expect(transferPaymentRow(saleId).confirmationStatus).toBe('cancelled');

    const allAllocs = db
      .select({
        destination: saleReturnPaymentAllocations.destination,
        amount: saleReturnPaymentAllocations.amount,
      })
      .from(saleReturnPaymentAllocations)
      .innerJoin(saleReturns, eq(saleReturnPaymentAllocations.saleReturnId, saleReturns.id))
      .where(and(eq(saleReturns.tenantId, tenantId), eq(saleReturns.saleId, saleId)))
      .all();
    const totalCancelled = allAllocs
      .filter(a => a.destination === 'cancelled_transfer')
      .reduce((sum, a) => sum + a.amount, 0);
    const totalCash = allAllocs
      .filter(a => a.destination === 'cash')
      .reduce((sum, a) => sum + a.amount, 0);
    expect(totalCancelled).toBe(60000);
    expect(totalCash).toBe(40000);
  });

  it('en devolución parcial a saldo a favor de pago mixto cancela primero la transferencia pendiente antes de emitir crédito', async () => {
    const db = getDatabase();
    const freshCustomer = await seedCustomer('Cliente parcial saldo favor');
    const productId = await seedProduct('Pantalón lino', 50000);
    const sale = await createSale({
      customerId: freshCustomer,
      productId,
      quantity: 2,
      unitPrice: 50000,
      payments: [
        { method: 'cash', amount: 40000 },
        { method: 'transfer', amount: 60000 },
      ],
    });
    const saleId = sale.id;
    const item = firstSaleItem(saleId);

    // Devolución parcial 1 ($50k): $50k cancelados, $0 saldo a favor emitido
    const preview1 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'store_credit',
    });
    expect(preview1.cancelledTransferAmount).toBe(50000);
    expect(preview1.storeCreditIssueAmount).toBe(0);

    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'store_credit',
      reason: 'other',
      expectedSettlement: {
        customerLedgerReceivableAmount: preview1.customerLedgerReceivableAmount,
        storeCreditIssueAmount: preview1.storeCreditIssueAmount,
        cancelledTransferAmount: preview1.cancelledTransferAmount,
        externalAmount: preview1.externalAmount,
      },
    });
    const accountAfter1 = db
      .select()
      .from(storeCreditAccounts)
      .where(
        and(
          eq(storeCreditAccounts.tenantId, tenantId),
          eq(storeCreditAccounts.customerId, freshCustomer)
        )
      )
      .get();
    expect(accountAfter1?.balance ?? 0).toBe(0);
    expect(transferPaymentRow(saleId).confirmationStatus).toBe('pending');

    // Devolución parcial 2 ($50k): cancela $10k y emite $40k de saldo a favor
    const preview2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'store_credit',
    });
    expect(preview2.cancelledTransferAmount).toBe(10000);
    expect(preview2.storeCreditIssueAmount).toBe(40000);

    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'store_credit',
      reason: 'other',
    });
    const accountAfter2 = db
      .select()
      .from(storeCreditAccounts)
      .where(
        and(
          eq(storeCreditAccounts.tenantId, tenantId),
          eq(storeCreditAccounts.customerId, freshCustomer)
        )
      )
      .get();
    expect(accountAfter2?.balance).toBe(40000);
    expect(transferPaymentRow(saleId).confirmationStatus).toBe('cancelled');
  });

  it('distribuye proporcionalmente sin deriva la cancelación entre múltiples transferencias pendientes antes de devolver efectivo', async () => {
    const db = getDatabase();
    const productId = await seedProduct('Morral doble transferencia', 50000);
    const sale = await createSale({
      productId,
      quantity: 2,
      unitPrice: 50000,
      payments: [
        { method: 'transfer', amount: 20000 },
        { method: 'transfer', amount: 40000 },
        { method: 'cash', amount: 40000 },
      ],
    });
    const saleId = sale.id;
    const item = firstSaleItem(saleId);
    const transferRows = db
      .select()
      .from(salePayments)
      .where(
        and(
          eq(salePayments.tenantId, tenantId),
          eq(salePayments.saleId, saleId),
          eq(salePayments.method, 'transfer')
        )
      )
      .orderBy(salePayments.createdAt, salePayments.id)
      .all();
    expect(transferRows).toHaveLength(2);
    const smallTransfer = transferRows.find(t => t.amount === 20000)!;
    const largeTransfer = transferRows.find(t => t.amount === 40000)!;

    const preview1 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
    });
    expect(preview1.cancelledTransferAmount).toBe(50000);
    expect(preview1.cashAmount).toBe(0);
    expect(preview1.allocations).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          salePaymentId: smallTransfer.id,
          destination: 'cancelled_transfer',
          amount: 16667,
        }),
        expect.objectContaining({
          salePaymentId: largeTransfer.id,
          destination: 'cancelled_transfer',
          amount: 33333,
        }),
      ])
    );

    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
    });

    const preview2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
    });
    expect(preview2.cancelledTransferAmount).toBe(10000);
    expect(preview2.cashAmount).toBe(40000);
    expect(preview2.allocations).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          salePaymentId: smallTransfer.id,
          destination: 'cancelled_transfer',
          amount: 3333,
        }),
        expect.objectContaining({
          salePaymentId: largeTransfer.id,
          destination: 'cancelled_transfer',
          amount: 6667,
        }),
        expect.objectContaining({
          originalMethod: 'cash',
          destination: 'cash',
          amount: 40000,
        }),
      ])
    );

    await returnSale(context(), {
      id: saleId,
      items: [{ saleItemId: item.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
    });

    const refreshedTransfers = db
      .select()
      .from(salePayments)
      .where(
        and(
          eq(salePayments.tenantId, tenantId),
          eq(salePayments.saleId, saleId),
          eq(salePayments.method, 'transfer')
        )
      )
      .all();
    expect(refreshedTransfers.every(t => t.confirmationStatus === 'cancelled')).toBe(true);
  });

  it('cancela transferencia no recibida antes de dividir entre crédito y efectivo, y antes de reembolsar efectivo más transferencia abonada', async () => {
    const db = getDatabase();
    // Escenario A: transferencia pendiente ($40k) + crédito ($40k) + efectivo ($20k)
    const creditCustomer = await seedCustomer('Cliente crédito mixto', 100000);
    const productA = await seedProduct('Reloj mixto', 50000);
    const saleA = await createSale({
      customerId: creditCustomer,
      productId: productA,
      quantity: 2,
      unitPrice: 50000,
      paymentStatus: 'partial',
      payments: [
        { method: 'transfer', amount: 40000 },
        { method: 'credit', amount: 40000 },
        { method: 'cash', amount: 20000 },
      ],
    });
    const itemA = firstSaleItem(saleA.id);

    // Devolución 1 ($50k): cancela $40k de transferencia; los $10k restantes se reparten entre crédito ($6667) y efectivo ($3333)
    const previewA1 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleA.id,
      items: [{ saleItemId: itemA.id, quantity: 1 }],
      destination: 'original',
    });
    expect(previewA1.cancelledTransferAmount).toBe(40000);
    expect(previewA1.customerLedgerReceivableAmount).toBe(6667);
    expect(previewA1.cashAmount).toBe(3333);
    expect(previewA1.refundAmount).toBe(50000);

    await returnSale(context(), {
      id: saleA.id,
      items: [{ saleItemId: itemA.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
    });
    expect(transferPaymentRow(saleA.id).confirmationStatus).toBe('cancelled');
    expect(readCustomerBalance(db, tenantId, creditCustomer)).toBe(33333);

    // Devolución 2 ($50k): liquida el resto exacto ($33333 crédito + $16667 efectivo)
    const previewA2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleA.id,
      items: [{ saleItemId: itemA.id, quantity: 1 }],
      destination: 'original',
    });
    expect(previewA2.cancelledTransferAmount).toBe(0);
    expect(previewA2.customerLedgerReceivableAmount).toBe(33333);
    expect(previewA2.cashAmount).toBe(16667);

    await returnSale(context(), {
      id: saleA.id,
      items: [{ saleItemId: itemA.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
    });
    expect(readCustomerBalance(db, tenantId, creditCustomer)).toBe(0);

    // Escenario B: transferencia con abono parcial ($60k nominal, $20k abonados) + efectivo ($40k)
    const productB = await seedProduct('Bota mixta', 50000);
    const saleB = await createSale({
      productId: productB,
      quantity: 2,
      unitPrice: 50000,
      payments: [
        { method: 'transfer', amount: 60000 },
        { method: 'cash', amount: 40000 },
      ],
    });
    const itemB = firstSaleItem(saleB.id);
    const transferB = transferPaymentRow(saleB.id);
    registerManualDeposit(db, {
      tenantId,
      siteId,
      actorId: userId,
      saleId: saleB.id,
      salePaymentId: transferB.id,
      verifiedAmount: 20000,
      reference: 'abono-mixto-20k',
      valueDate: null,
      note: null,
    });

    // Devolución 1 ($50k): cancela $40k no recibidos primero; reparte $10k entre $20k abonados ($3333) y $40k efectivo ($6667)
    const previewB1 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
    });
    expect(previewB1.cancelledTransferAmount).toBe(40000);
    expect(previewB1.externalAmount).toBe(3333);
    expect(previewB1.cashAmount).toBe(6667);
    expect(previewB1.refundAmount).toBe(50000);

    await returnSale(context(), {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: transferB.id, reference: 'devolucion-mixta-b1' }],
    });
    expect(transferPaymentRow(saleB.id).confirmationStatus).toBe('manual_confirmed');

    // Devolución 2 ($50k): devuelve los $16667 restantes de transferencia + $33333 de efectivo
    const previewB2 = await previewSaleReturn(db, tenantId, siteId, {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
    });
    expect(previewB2.cancelledTransferAmount).toBe(0);
    expect(previewB2.externalAmount).toBe(16667);
    expect(previewB2.cashAmount).toBe(33333);

    await returnSale(context(), {
      id: saleB.id,
      items: [{ saleItemId: itemB.id, quantity: 1 }],
      destination: 'original',
      reason: 'other',
      externalReferences: [{ salePaymentId: transferB.id, reference: 'devolucion-mixta-b2' }],
    });
  });
});
