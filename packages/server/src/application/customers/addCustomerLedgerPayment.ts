/** Record a customer payment as a negative ledger delta, syncing open cash drawer on cash payments. */
import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { customerLedgerEntries, customers } from '../../db/schema.js';
import { resolveTenantCurrency } from '../../lib/currency.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { tryRoundMoneyToSafeCents } from '../../lib/money.js';
import { getActiveCashSessionForCashier } from '../../services/cash-session.js';
import { readCustomerBalance } from '../../services/credit-limit.js';
import { insertAuditedCashMovement } from '../cash-sessions/recordCashMovement.js';
import {
  assertCashPaymentPayable,
  insertPayableRoundingResidual,
  planCashPayment,
} from './payable-cash-settlement.js';
import type { AddCustomerLedgerPaymentInput, CustomerLedgerContext } from './types.js';

export async function addCustomerLedgerPayment(
  ctx: CustomerLedgerContext,
  input: AddCustomerLedgerPaymentInput
) {
  // Validate the customer belongs to the caller's tenant — multi-tenant
  // isolation invariant.
  const [existing] = await ctx.db
    .select({ id: customers.id, name: customers.name })
    .from(customers)
    .where(and(eq(customers.id, input.customerId), eq(customers.tenantId, ctx.tenantId)))
    .limit(1);
  if (!existing) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'CUSTOMER_NOT_FOUND' });
  }
  const paid = tryRoundMoneyToSafeCents(Math.abs(input.amount));
  if (input.amount <= 0 || paid === null || paid === 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CUSTOMER_LEDGER_INVALID_AMOUNT',
      message: 'CUSTOMER_LEDGER_INVALID_AMOUNT',
    });
  }
  // Cash moves in whole payable units like the register abono; other methods keep cents.
  const isCash = input.paymentMethod === 'cash';
  const currencyCode = isCash ? resolveTenantCurrency(ctx.db, ctx.tenantId) : null;
  const plan = currencyCode
    ? planCashPayment(paid, currencyCode)
    : { cashAmount: paid, residualAmount: 0 };
  const paymentEntryId = plan.cashAmount > 0 ? nanoid() : null;
  const residualEntryId = plan.residualAmount !== 0 ? nanoid() : null;
  const activeSession =
    isCash && ctx.siteId
      ? await getActiveCashSessionForCashier(ctx.db, ctx.tenantId, ctx.siteId, ctx.user.id)
      : null;

  ctx.db.transaction(tx => {
    if (currencyCode && residualEntryId) {
      const owed = readCustomerBalance(tx, ctx.tenantId, existing.id);
      assertCashPaymentPayable(plan, paid, owed, currencyCode);
    }

    if (paymentEntryId) {
      tx.insert(customerLedgerEntries)
        .values({
          id: paymentEntryId,
          tenantId: ctx.tenantId,
          customerId: input.customerId,
          kind: 'payment',
          // Payments are debits — store the signed delta so SUM(amount)
          // yields the running balance directly.
          amount: -plan.cashAmount,
          note: input.note,
          createdBy: ctx.user.id,
        })
        .run();
    }

    if (activeSession && paymentEntryId) {
      const userNote = input.note?.trim();
      const movementNote = (userNote ? `${existing.name} · ${userNote}` : existing.name).slice(
        0,
        240
      );
      insertAuditedCashMovement(tx, {
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        session: activeSession,
        type: 'paid_in',
        amount: plan.cashAmount,
        referenceId: paymentEntryId,
        note: movementNote,
        metadata: { customerId: existing.id, ledgerEntryId: paymentEntryId },
      });
    }

    if (currencyCode && residualEntryId) {
      insertPayableRoundingResidual(tx, {
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        customerId: existing.id,
        residualEntryId,
        residualAmount: plan.residualAmount,
        currencyCode,
        source: 'ledger_payable_rounding',
        cashSessionId: activeSession?.id ?? null,
        paymentEntryId,
      });
    }
  });
  // At least one row exists: a positive amount splits into a cash part, a residual, or both.
  return { id: paymentEntryId ?? residualEntryId ?? '' };
}
