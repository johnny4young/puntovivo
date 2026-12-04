/**
 * Payable-unit rule for cash a customer hands over against their account,
 * shared by the register abono and the cartera abono.
 *
 * Cash only moves in whole payable units. Settling the entire balance is the
 * one case that may carry a sub-unit remainder: the cash part is rounded like
 * a sale's payable total and the difference closes as an audited adjustment.
 */
import { customerLedgerEntries } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney, roundPayable } from '../../lib/money.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import type { CashSessionTransaction } from '../cash-sessions/types.js';

export interface CashPaymentPlan {
  /** Whole payable units that change hands. */
  cashAmount: number;
  /** Signed: positive when the cash was rounded up, negative when rounded down. */
  residualAmount: number;
}

export function planCashPayment(amount: number, currencyCode: string): CashPaymentPlan {
  const cashAmount = roundPayable(amount, currencyCode);
  return { cashAmount, residualAmount: roundMoney(cashAmount - amount) };
}

/** A sub-unit residual is only acceptable when the payment settles exactly what is owed. */
export function assertCashPaymentPayable(
  plan: CashPaymentPlan,
  amount: number,
  owed: number,
  currencyCode: string
): void {
  if (plan.residualAmount !== 0 && amount !== owed) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_TENDER_NOT_PAYABLE_UNIT',
      message: 'Payment amounts must use the currency payable unit',
      details: { currencyCode },
    });
  }
}

export type PayableRoundingSource = 'till_payable_rounding' | 'ledger_payable_rounding';

/** Insert the residual adjustment row plus its audit entry; returns the audit log id. */
export function insertPayableRoundingResidual(
  tx: CashSessionTransaction,
  input: {
    tenantId: string;
    actorId: string;
    customerId: string;
    residualEntryId: string;
    residualAmount: number;
    currencyCode: string;
    source: PayableRoundingSource;
    cashSessionId: string | null;
    paymentEntryId: string | null;
  }
): string {
  const note = 'Payable-unit rounding on full settlement';
  tx.insert(customerLedgerEntries)
    .values({
      id: input.residualEntryId,
      tenantId: input.tenantId,
      customerId: input.customerId,
      kind: 'adjustment',
      amount: input.residualAmount,
      note,
      createdBy: input.actorId,
    })
    .run();
  return writeAuditLog({
    tx,
    tenantId: input.tenantId,
    actorId: input.actorId,
    action: 'customer.ledger.adjust',
    resourceType: 'customer',
    resourceId: input.customerId,
    after: { ledgerEntryId: input.residualEntryId, amount: input.residualAmount, note },
    metadata: {
      source: input.source,
      cashSessionId: input.cashSessionId,
      paymentEntryId: input.paymentEntryId,
      currencyCode: input.currencyCode,
    },
  });
}
