/**
 * Pure policy functions extracted from the sales tRPC router.
 *
 * Every function here is pure: same inputs → same output, no DB access,
 * no logging, no side effects. They encode the business rules around
 * payment status, cash collection, and tender resolution that BOTH the
 * fresh-sale path and the draft-completion path apply.
 *
 * Lift the move-only refactor: the implementations below are
 * byte-equivalent to what lived inline in `trpc/routers/sales.ts`
 * before . Tests in `sales.test.ts` and
 * `sales-park-and-reprint.test.ts` continue to pass without touching
 * a single assertion.
 *
 * @module application/sales/policies
 */

import { TRPCError } from '@trpc/server';
import {
  normalizedQuantity as resolveNormalizedQuantity,
  roundQuantity,
} from '@puntovivo/shared/unit-math';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import type {
  CompleteSaleTender,
  SalePaymentMethod,
  SalePaymentStatus,
  SaleReturnState,
} from './types.js';

/**
 * Tolerance for Σ(tenders) vs sale total. Tender amounts are 2-decimal
 * by schema, but their FLOAT sum can drift by ~1e-16 per addition
 * (0.10 + 0.20 = 0.30000000000000004), so an exact equality check would
 * reject legitimate split payments. Half a cent is the tightest bound
 * that absorbs that drift while still rejecting any real 1-cent
 * mismatch — do NOT widen it; see the PAYMENT_SUM_EPSILON regression
 * tests in application-sales-completeSale.test.ts ( context).
 */
export const PAYMENT_SUM_EPSILON = 0.005;

/**
 * Decide the persisted `paymentStatus` of a sale at completion time.
 *
 * - Split payments are validated up-front to sum exactly to the sale
 * total, so the moment we reach here the sale is fully paid by
 * construction.
 * - Credit (on-account) tenders honor whatever the client requested —
 * the cashier may post a credit sale as `pending` until the customer
 * pays it down.
 * - Single-tender sales derive `paid` / `partial` / `pending` from
 * `amountReceived` against `total`.
 */
export function getPaymentStatus({
  amountReceived,
  paymentMethod,
  requestedStatus,
  total,
  isSplit,
  creditAmount,
  confirmedAmount,
}: {
  amountReceived: number | undefined;
  paymentMethod: SalePaymentMethod;
  requestedStatus: SalePaymentStatus;
  total: number;
  isSplit?: boolean;
  /**
   * sum of credit-tender amounts within the resolved payments
   * list. When a split sale carries a credit portion (cash + credit
   * mix, "apartado") the persisted status flips to `'partial'`: some
   * tenders settle at the register, the rest land on the customer
   * ledger as an IOU. A pure split (cash + card, no credit) keeps
   * the legacy `'paid'` outcome.
   */
  creditAmount?: number;
  /**
   * Money actually confirmed for this sale. Omitted on the
   * historical single-tender paths, which keep their exact behaviour. A
   * split sale whose confirmed total is short of the sale total is
   * `partial` (some money arrived) or `pending` (none did) — a transfer the
   * customer reported but nobody verified never counts as received.
   */
  confirmedAmount?: number;
}): SalePaymentStatus {
  if (confirmedAmount !== undefined) {
    const confirmed = roundMoney(confirmedAmount);
    if (confirmed + PAYMENT_SUM_EPSILON < roundMoney(total)) {
      return confirmed > 0 ? 'partial' : 'pending';
    }
  }

  if (isSplit) {
    return (creditAmount ?? 0) > 0 ? 'partial' : 'paid';
  }

  if (paymentMethod === 'credit') {
    return requestedStatus;
  }

  if (amountReceived === undefined) {
    return requestedStatus;
  }

  if (amountReceived >= total) {
    return 'paid';
  }

  if (amountReceived > 0) {
    return 'partial';
  }

  return requestedStatus;
}

/**
 * Cash actually collected at the register, used to size the cash
 * movement that hits the active session balance. Non-cash tenders
 * contribute nothing here; cash overage is accounted for as `change`,
 * not as collected cash.
 */
export function getCashCollectedAmount({
  paymentMethod,
  amountReceived,
  total,
  change,
}: {
  paymentMethod: SalePaymentMethod;
  amountReceived: number | undefined;
  total: number;
  change: number;
}): number {
  if (paymentMethod !== 'cash') {
    return 0;
  }

  if (amountReceived === undefined) {
    return total;
  }

  return roundMoney(Math.max(0, amountReceived - change));
}

export interface ResolvedSalePayments {
  rows: CompleteSaleTender[];
  dominantMethod: SalePaymentMethod;
}

/**
 * Normalize the two create-sale input modes into a single list of
 * payment rows the persistence layer can write verbatim:
 *
 * - Multi-tender: caller supplied `args.payments`. Validate that the
 * sum matches the sale total within a cent of tolerance.
 * - Legacy single-tender: derive one row from `legacyMethod`, cap its
 * amount at the total (cash tenders may receive > total — the
 * overage is change, not a persisted tender).
 *
 * Returns the normalized list plus the dominant `paymentMethod` to
 * echo onto `sales.paymentMethod`. For split payments the dominant
 * tender is the one with the largest amount, breaking ties with the
 * first-supplied entry.
 */
export function resolveSalePayments(args: {
  payments: CompleteSaleTender[] | undefined;
  legacyMethod: SalePaymentMethod;
  amountReceived: number | undefined;
  total: number;
}): ResolvedSalePayments {
  if (args.payments && args.payments.length > 0) {
    const rows = args.payments.map(payment => {
      if (payment.method !== 'transfer') {
        if (payment.presentationId != null) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: 'Only transfer tenders carry a QR presentation',
          });
        }
        if (payment.confirmationStatus != null) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: 'Only transfer tenders carry a confirmation status',
          });
        }
      }
      return {
        method: payment.method,
        amount: roundMoney(payment.amount),
        reference: payment.reference ?? null,
        ...(payment.presentationId ? { presentationId: payment.presentationId } : {}),
        ...(payment.loyaltyPoints !== undefined ? { loyaltyPoints: payment.loyaltyPoints } : {}),
        ...(payment.confirmationStatus != null
          ? { confirmationStatus: payment.confirmationStatus }
          : {}),
      };
    });
    const sum = rows.reduce((acc, payment) => roundMoney(acc + payment.amount), 0);
    if (Math.abs(sum - args.total) >= PAYMENT_SUM_EPSILON) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SALE_PAYMENTS_SUM_MISMATCH',
        message: 'Sum of payments must equal the sale total',
        details: { sum, total: args.total },
      });
    }

    // when split tender mixes credit with other methods,
    // the dominant `paymentMethod` echoed onto `sales.payment_method`
    // must NOT be 'credit'. The operator thinks of the sale through
    // the lens of the initial-installment tender (cash / card), not
    // the IOU portion. Demote credit from the dominant pick when at
    // least one non-credit tender exists; otherwise keep the legacy
    // behavior (single-tender credit OR all-credit split still echoes
    // 'credit').
    const nonCreditTenders = rows.filter(p => p.method !== 'credit');
    const dominantPool = nonCreditTenders.length > 0 ? nonCreditTenders : rows;
    const dominant = dominantPool.reduce((best, payment) =>
      payment.amount > best.amount ? payment : best
    );
    return {
      rows,
      dominantMethod: dominant.method,
    };
  }

  // Legacy single-tender path: one payment row whose amount equals the
  // sale total (cash overage is change, not a tender). Credit tenders
  // ignore `amountReceived` entirely because the customer pays nothing
  // at the register — the whole sale lands on the ledger ().
  const legacyAmount =
    args.legacyMethod === 'credit'
      ? args.total
      : Math.min(args.amountReceived ?? args.total, args.total);
  return {
    rows: [
      {
        method: args.legacyMethod,
        amount: roundMoney(legacyAmount),
        reference: null,
      },
    ],
    dominantMethod: args.legacyMethod,
  };
}

/**
 * Normalize quantity-against-equivalence into the value persisted to
 * `sale_items.normalized_quantity` and used for stock decrement.
 *
 * Used by the resolver inside the use-case service. Throws when the
 * resulting normalized quantity is non-positive (the unit equivalence
 * was zero, NaN, or the unit price was hostile).
 */
export function getNormalizedSaleQuantity(quantity: number, equivalence: number): number {
  try {
    const normalized = roundQuantity(resolveNormalizedQuantity(quantity, equivalence), 12);
    if (!Number.isFinite(normalized) || normalized <= 0) {
      throw new RangeError('The normalized quantity is outside the supported stock precision');
    }
    return normalized;
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_QUANTITY_NONPOSITIVE',
      message: 'The selected quantity must resolve to a positive stock quantity',
    });
  }
}

/**
 * Concatenate a "Voided: <reason>" suffix onto an existing sale's
 * notes string. Pure: no DB access. Returns the original notes when
 * `reason` is empty so the column never gets a trailing separator
 * with nothing after it.
 *
 * Originally inlined in `trpc/routers/sales.ts`;  promoted to
 * the policies module for reuse by `voidSale`.
 */
export function buildVoidedSaleNotes(
  existingNotes: string | null,
  reason: string | undefined | null
): string | null {
  if (!reason) {
    return existingNotes;
  }
  return `${existingNotes ? `${existingNotes} | ` : ''}Voided: ${reason}`;
}

/**
 * Compute the cash amount that was effectively persisted to the cash
 * session for a completed sale. Used by the void / refund paths to
 * size the reversal cash movement.
 *
 * - Non-cash tenders contribute zero.
 * - Pending/refunded states, including an already-partial return, contribute
 * zero because a header-only fallback cannot reconstruct the remaining cash.
 * - Otherwise the full sale total is the persisted cash contribution.
 */
export function getPersistedCashContribution(sale: {
  paymentMethod: SalePaymentMethod;
  paymentStatus: SalePaymentStatus;
  returnState: SaleReturnState | null;
  total: number;
}): number {
  if (sale.paymentMethod !== 'cash') {
    return 0;
  }
  // Reads the two axes separately now that they no longer share a column: an
  // uncollected ticket contributes no cash, and so does one already returned.
  if (sale.paymentStatus === 'pending' || sale.returnState !== null) {
    return 0;
  }
  // `'partial'` covers two distinct cases since the
  // credit-mix slice landed: legacy single-tender cash with
  // `amountReceived < total`, AND split sales with a credit portion.
  // For partial sales the sale.total no longer matches the actual
  // cash deposited at the register, so this synchronous fallback
  // cannot trust it. The primary lookup in
  // `getPersistedSaleCashContribution` reads `cash_movements`
  // directly and is preferred; this fallback only fires when the
  // movement row is missing (data corruption), in which case the
  // safe direction is under-refund (operator reconciles) rather
  // than over-refund (drawer short).
  if (sale.paymentStatus === 'partial') {
    return 0;
  }
  return sale.total;
}
