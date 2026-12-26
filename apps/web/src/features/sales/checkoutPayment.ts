import type { SalePaymentTenderValue, SalePaymentValues } from '@/features/sales/SalePaymentModal';
import { isCashOnlyTender, resolvePayableTotal } from '@/lib/money';
import type { PaymentMethod, PaymentStatus, Sale } from '@/types';

type CompletablePaymentStatus = Exclude<PaymentStatus, 'refunded' | 'partially_refunded'>;

/**
 * True when the tender rows say more than the sale's payment method: a split,
 * a customer-value tender, or a reference such as a transfer voucher.
 */
export function paymentsNeedBreakdown(payments: Sale['payments']): boolean {
  if (!payments) return false;
  return (
    payments.length > 1 ||
    payments.some(
      payment =>
        payment.method === 'loyalty' ||
        payment.method === 'store_credit' ||
        Number(payment.cancelledAmount ?? 0) > 0 ||
        Boolean(payment.reference?.trim())
    )
  );
}

/**
 * Shape of a single forwarded tender sent to `sales.create`. Mirrors
 * `salePaymentInput` on the server (method/amount/reference).
 */
export interface CheckoutForwardTender {
  method: SalePaymentTenderValue['method'];
  amount: number;
  reference?: string;
  loyaltyPoints?: number;
  transferDestinationId?: string;
  /** Static QR presentation behind a transfer tender. Transfer only. */
  presentationId?: string;
}

export function checkoutUsesCreditTender(values: SalePaymentValues): boolean {
  if (values.tenders.length > 0) {
    return values.tenders.some(tender => tender.method === 'credit');
  }
  return values.paymentMethod === 'credit';
}

function getDominantSplitTenderMethod(tenders: SalePaymentValues['tenders']): PaymentMethod {
  const nonCreditTenders = tenders.filter(tender => tender.method !== 'credit');
  const dominantPool = nonCreditTenders.length > 0 ? nonCreditTenders : tenders;
  const [firstTender, ...restTenders] = dominantPool;
  if (!firstTender) {
    return 'cash';
  }

  // Strict `>` preserves the first-seen tender on ties, which is cash-biased
  // (cash is the seeded first row). Deterministic + sensible cashier default.
  return restTenders.reduce(
    (dominantTender, tender) => (tender.amount > dominantTender.amount ? tender : dominantTender),
    firstTender
  ).method;
}

export function getRequestedPaymentStatus(
  values: SalePaymentValues,
  total: number
): CompletablePaymentStatus {
  if (values.tenders.length > 0) {
    return checkoutUsesCreditTender(values) ? 'partial' : 'paid';
  }

  if (values.paymentMethod === 'credit') {
    return 'pending';
  }

  if (values.amountReceived >= total) {
    return 'paid';
  }

  if (values.amountReceived > 0) {
    return 'partial';
  }

  return 'pending';
}

/**
 * Payable grand total a register sends with the sale: the gross rounded to the
 * currency's payable unit, or to the coin step when every tender is cash. Same
 * rule the payment modal validates tenders against and the server enforces.
 */
export function resolveCheckoutPayableTotal(
  values: Pick<SalePaymentValues, 'paymentMethod' | 'tenders'>,
  grossTotal: number,
  currencyCode: string | null | undefined,
  cashRoundingStep: number | null | undefined
): number {
  const effectiveStep =
    cashRoundingStep &&
    isCashOnlyTender({
      paymentMethod: values.paymentMethod,
      payments: values.tenders.length > 0 ? values.tenders : undefined,
    })
      ? cashRoundingStep
      : null;
  return resolvePayableTotal(grossTotal, currencyCode, effectiveStep).total;
}

/**
 * Normalizes the modal's form values into the `sales.create` payload shape.
 * Folds the "is this a split?" decision into a single place: callers get
 * back a `payments` array to forward verbatim (or undefined on the legacy
 * single-tender path), plus the legacy `paymentMethod`/`paymentStatus`/
 * `amountReceived` triplet echoed onto the sale's top-level columns.
 */
export function getCheckoutPaymentState(
  values: SalePaymentValues,
  total: number
): {
  paymentMethod: PaymentMethod;
  paymentStatus: CompletablePaymentStatus;
  amountReceived: number;
  payments: CheckoutForwardTender[] | undefined;
} {
  if (values.tenders.length > 0) {
    return {
      paymentMethod: getDominantSplitTenderMethod(values.tenders),
      paymentStatus: getRequestedPaymentStatus(values, total),
      amountReceived: total,
      payments: values.tenders.map(tender => {
        const trimmedReference = tender.reference?.trim();
        const trimmedDestinationId = tender.transferDestinationId?.trim();
        return {
          method: tender.method,
          amount: tender.amount,
          ...(tender.method === 'loyalty' && tender.loyaltyPoints
            ? { loyaltyPoints: tender.loyaltyPoints }
            : {}),
          ...(tender.method === 'transfer' && trimmedDestinationId
            ? { transferDestinationId: trimmedDestinationId }
            : {}),
          // Only the transfer tender can be backed by a shown QR presentation.
          ...(tender.method === 'transfer' && tender.presentationId
            ? { presentationId: tender.presentationId }
            : {}),
          // Omit the field entirely when blank — the server schema treats
          // `reference` as optional and an empty string would survive the
          // round-trip as a meaningless blank audit value.
          ...(trimmedReference ? { reference: trimmedReference } : {}),
        };
      }),
    };
  }

  return {
    paymentMethod: values.paymentMethod,
    paymentStatus: getRequestedPaymentStatus(values, total),
    amountReceived: values.paymentMethod === 'credit' ? 0 : values.amountReceived,
    payments: undefined,
  };
}
