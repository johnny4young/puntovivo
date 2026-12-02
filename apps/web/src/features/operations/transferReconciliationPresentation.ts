import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';

import type { ManualDepositTender } from '@/features/sales/useManualDeposit';
import { roundMoney } from '@/lib/money';

export type TransferReconciliationRow =
  inferRouterOutputs<AppRouter>['payments']['transferReconciliation']['rows'][number];
export type PaymentOutboxRow = inferRouterOutputs<AppRouter>['payments']['peekOutbox'][number];

/**
 * Server cap of `pendingTransfersInput.limit`. Reading the whole page is what
 * makes the derived totals trustworthy: a full page means there may be more
 * tenders, so the totals are withheld instead of under-reported.
 */
export const TRANSFER_ROW_LIMIT = 200;

/** Presentation statuses that are still open or already tied to a sale. */
const PRESENTATION_OPEN_OR_LINKED = new Set(['presented', 'linked']);

export interface TransferReconciliationTotals {
  /** `customer_reported` tenders. */
  reported: number;
  /** `manual_confirmed` + `provider_confirmed` tenders. */
  confirmed: number;
  /** `rejected` tenders. */
  rejected: number;
  /** `needs_reconciliation` tenders. */
  awaitingReconciliation: number;
  /** `pending` tenders. */
  pending: number;
  /** QRs open right now, or null when that read has not resolved. */
  pendingPresentations: number | null;
  /** Presentations that expired in the outbox window, or null when truncated. */
  expiredPresentations: number | null;
  /** Presentations that ended without ever becoming a sale tender. */
  unlinkedPresentations: number | null;
  /**
   * Tenders whose deposit chain does not match the tender exactly: partially
   * applied, or applied with a surplus. The rows carry no movement count, so
   * this can never claim "more than one deposit" on its own.
   */
  partialOrMultipleDeposits: number | null;
  /** Tenders whose deposit chain left money above the tender. */
  excessTenders: number | null;
  /** Surplus received that was never applied to a sale. */
  unappliedAmount: number | null;
  /** The tender read hit its cap: the row-derived figures are lower bounds. */
  rowsTruncated: boolean;
  /** The outbox window hit its cap: the presentation figures are lower bounds. */
  outboxTruncated: boolean;
}

export interface DeriveTransferBucketsArgs {
  counters: Record<string, number>;
  rows: TransferReconciliationRow[];
  outboxRows: PaymentOutboxRow[];
  outboxLimit: number;
  outboxResolved?: boolean | undefined;
  pendingPresentations: number | null;
  /** Exact server-side counts across all presentations; avoids the 20-row outbox window cap. */
  presentationCounters?: { expired: number; unlinked: number } | undefined;
  /** Exact server-side deposit chain KPIs across the full window (never truncated at 200 rows). */
  depositMetrics?:
    | {
        partialOrMultipleDeposits: number;
        excessTenders: number;
        unappliedAmount: number;
      }
    | undefined;
}

/**
 * Turn the procedures' answers into the reconciliation buckets.
 *
 * Pure on purpose: the surface must not invent a number, and this is the one
 * place where a figure becomes `null` (unavailable) instead of a plausible zero.
 */
export function deriveTransferBuckets({
  counters,
  rows,
  outboxRows,
  outboxLimit,
  outboxResolved = true,
  pendingPresentations,
  presentationCounters,
  depositMetrics,
}: DeriveTransferBucketsArgs): TransferReconciliationTotals {
  const counter = (status: string): number => counters[status] ?? 0;

  const hasServerDepositMetrics = depositMetrics !== undefined;
  const rowsTruncated = hasServerDepositMetrics ? false : rows.length >= TRANSFER_ROW_LIMIT;
  const hasServerPresentationCounters = presentationCounters !== undefined;
  const outboxTruncated = hasServerPresentationCounters
    ? false
    : !outboxResolved || outboxRows.length >= outboxLimit;

  const presentations = outboxRows.filter(row => row.kind === 'presentation');
  const expired = presentations.filter(row => row.status === 'timeout');
  const unlinked = presentations.filter(
    row => !PRESENTATION_OPEN_OR_LINKED.has(row.status) && row.salePaymentId === null
  );

  // Fallback when server depositMetrics are not supplied: derive from visible rows.
  const partialOrOver = rows.filter(
    row => row.surplusAmount > 0 || (row.appliedAmount > 0 && row.appliedAmount < row.amount)
  );
  const withSurplus = rows.filter(row => row.surplusAmount > 0);
  const surplusTotal = rows.reduce((total, row) => roundMoney(total + row.surplusAmount), 0);

  return {
    reported: counter('customer_reported'),
    confirmed: counter('manual_confirmed') + counter('provider_confirmed'),
    rejected: counter('rejected'),
    awaitingReconciliation: counter('needs_reconciliation'),
    pending: counter('pending'),
    pendingPresentations,
    expiredPresentations: hasServerPresentationCounters
      ? presentationCounters.expired
      : outboxTruncated
        ? null
        : expired.length,
    unlinkedPresentations: hasServerPresentationCounters
      ? presentationCounters.unlinked
      : outboxTruncated
        ? null
        : unlinked.length,
    partialOrMultipleDeposits: hasServerDepositMetrics
      ? depositMetrics.partialOrMultipleDeposits
      : rowsTruncated
        ? null
        : partialOrOver.length,
    excessTenders: hasServerDepositMetrics
      ? depositMetrics.excessTenders
      : rowsTruncated
        ? null
        : withSurplus.length,
    unappliedAmount: hasServerDepositMetrics
      ? depositMetrics.unappliedAmount
      : rowsTruncated
        ? null
        : surplusTotal,
    rowsTruncated,
    outboxTruncated,
  };
}

/** Adapt a reconciliation row into the ManualDepositTender contract. */
export function toManualDepositTender(row: TransferReconciliationRow): ManualDepositTender {
  return {
    saleId: row.saleId,
    salePaymentId: row.salePaymentId,
    expectedAmount: row.amount,
    saleNumber: row.saleNumber,
    reference: row.reference,
    confirmationStatus: row.confirmationStatus,
    destination: row.destinationSnapshot,
    presentationId: row.presentationId,
  };
}
