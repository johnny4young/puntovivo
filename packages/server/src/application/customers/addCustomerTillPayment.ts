import { TRPCError } from '@trpc/server';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { customerLedgerEntries, customers } from '../../db/schema.js';
import { resolveTenantCurrency } from '../../lib/currency.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney, roundPayable, tryRoundMoneyToSafeCents } from '../../lib/money.js';
import { createModuleLogger } from '../../logging/logger.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { getActiveCashSessionForCashier } from '../../services/cash-session.js';
import { readCustomerBalance } from '../../services/credit-limit.js';
import { insertAuditedCashMovement } from '../cash-sessions/recordCashMovement.js';
import {
  emitCashSessionEffects,
  lookupCashSessionJournalEventId,
  type CashSessionJournalEffectInput,
} from '../cash-sessions/journal-effects.js';
import type { CashSessionContext } from '../cash-sessions/types.js';
import type { AddCustomerTillPaymentInput } from './types.js';

const fallbackLog = createModuleLogger('application/customers/addCustomerTillPayment');
export const TILL_PAYMENT_NOTE_MAX = 240;

export interface CustomerTillPaymentResult {
  /** Payment row for the cash taken, or the residual row when no cash changed hands. */
  ledgerEntryId: string;
  /** Null when only a sub-unit residual was settled and the drawer did not move. */
  movementId: string | null;
  /** Rounding adjustment that closed a sub-unit residual on a full settlement. */
  residualEntryId: string | null;
  balance: number;
}

/**
 * A customer pays down their account in cash at the register. The ledger
 * payment and the drawer's cash in commit together, so the blind close
 * expects the cash the cashier took. The payment can never exceed the debt.
 *
 * The drawer only takes whole payable units. Settling the entire balance is
 * the one case that may carry a sub-unit remainder: the cash part is rounded
 * like a sale's payable total (the figure the balance displays) and the
 * difference closes as an audited rounding adjustment.
 */
export async function addCustomerTillPayment(
  ctx: CashSessionContext,
  input: AddCustomerTillPaymentInput
): Promise<CustomerTillPaymentResult> {
  const log = ctx.log ?? fallbackLog;
  const amount = tryRoundMoneyToSafeCents(input.amount);
  if (amount === null || amount <= 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CUSTOMER_LEDGER_INVALID_AMOUNT',
      message: 'CUSTOMER_LEDGER_INVALID_AMOUNT',
    });
  }
  const currencyCode = resolveTenantCurrency(ctx.db, ctx.tenantId);
  const cashAmount = roundPayable(amount, currencyCode);
  // Signed: positive when the cash was rounded up, negative when rounded down.
  const residualAmount = roundMoney(cashAmount - amount);
  if (!ctx.siteId) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CASH_SESSION_SITE_REQUIRED',
      message: 'An active site is required before taking a payment at the register',
    });
  }

  const [customer] = await ctx.db
    .select({ id: customers.id, name: customers.name })
    .from(customers)
    .where(and(eq(customers.id, input.customerId), eq(customers.tenantId, ctx.tenantId)))
    .limit(1);
  if (!customer) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'CUSTOMER_NOT_FOUND' });
  }

  const session = await getActiveCashSessionForCashier(
    ctx.db,
    ctx.tenantId,
    ctx.siteId,
    ctx.user.id
  );
  if (!session) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CASH_SESSION_REQUIRED',
      message: 'An open cash session is required before taking a payment at the register',
    });
  }

  const userNote = input.note?.trim();
  const note = (userNote ? `${customer.name} · ${userNote}` : customer.name).slice(
    0,
    TILL_PAYMENT_NOTE_MAX
  );
  const paymentEntryId = cashAmount > 0 ? nanoid() : null;
  const residualEntryId = residualAmount !== 0 ? nanoid() : null;

  const { movementId, auditLogId, residualAuditLogId, balance } = ctx.db.transaction(tx => {
    const owed = readCustomerBalance(tx, ctx.tenantId, customer.id);
    if (residualAmount !== 0 && amount !== owed) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SALE_TENDER_NOT_PAYABLE_UNIT',
        message: 'Payment amounts must use the currency payable unit',
        details: { currencyCode },
      });
    }
    if (amount > owed) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'CUSTOMER_TILL_PAYMENT_EXCEEDS_BALANCE',
        message: 'A payment at the register cannot exceed what the customer owes',
        details: { owed, amount },
      });
    }

    let written: { movementId: string | null; auditLogId: string | null } = {
      movementId: null,
      auditLogId: null,
    };
    if (paymentEntryId) {
      tx.insert(customerLedgerEntries)
        .values({
          id: paymentEntryId,
          tenantId: ctx.tenantId,
          customerId: customer.id,
          kind: 'payment',
          amount: -cashAmount,
          note: userNote || null,
          createdBy: ctx.user.id,
        })
        .run();

      written = insertAuditedCashMovement(tx, {
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        session,
        type: 'paid_in',
        amount: cashAmount,
        referenceId: paymentEntryId,
        note,
        metadata: { customerId: customer.id, ledgerEntryId: paymentEntryId },
      });
    }

    let residualAudit: string | null = null;
    if (residualEntryId) {
      const residualNote = 'Payable-unit rounding on full settlement';
      tx.insert(customerLedgerEntries)
        .values({
          id: residualEntryId,
          tenantId: ctx.tenantId,
          customerId: customer.id,
          kind: 'adjustment',
          amount: residualAmount,
          note: residualNote,
          createdBy: ctx.user.id,
        })
        .run();
      residualAudit = writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'customer.ledger.adjust',
        resourceType: 'customer',
        resourceId: customer.id,
        after: { ledgerEntryId: residualEntryId, amount: residualAmount, note: residualNote },
        metadata: {
          source: 'till_payable_rounding',
          cashSessionId: session.id,
          paymentEntryId,
          currencyCode,
        },
      });
    }
    return {
      ...written,
      residualAuditLogId: residualAudit,
      balance: roundMoney(owed - amount),
    };
  });

  const journalEventId = await lookupCashSessionJournalEventId(
    ctx.db,
    ctx.tenantId,
    ctx.envelope?.operationId
  );
  if (journalEventId) {
    const effects: CashSessionJournalEffectInput[] = [];
    if (movementId && paymentEntryId && auditLogId) {
      effects.push(
        {
          kind: 'cash_movement',
          resourceType: 'cash_movements',
          resourceId: movementId,
          effectData: { sessionId: session.id, type: 'paid_in', amount: cashAmount },
        },
        {
          kind: 'customer_ledger_entry',
          resourceType: 'customer_ledger_entries',
          resourceId: paymentEntryId,
          effectData: { customerId: customer.id, kind: 'payment', amount: -cashAmount },
        },
        {
          kind: 'audit_log',
          resourceType: 'audit_logs',
          resourceId: auditLogId,
          effectData: { action: 'cash_session.movement' },
        }
      );
    }
    if (residualEntryId && residualAuditLogId) {
      effects.push(
        {
          kind: 'customer_ledger_entry',
          resourceType: 'customer_ledger_entries',
          resourceId: residualEntryId,
          effectData: { customerId: customer.id, kind: 'adjustment', amount: residualAmount },
        },
        {
          kind: 'audit_log',
          resourceType: 'audit_logs',
          resourceId: residualAuditLogId,
          effectData: { action: 'customer.ledger.adjust' },
        }
      );
    }
    await emitCashSessionEffects(ctx.db, log, journalEventId, effects);
  }

  // At least one row exists: amount > 0 splits into a cash part, a residual, or both.
  const ledgerEntryId = paymentEntryId ?? residualEntryId ?? '';
  return { ledgerEntryId, movementId, residualEntryId, balance };
}
