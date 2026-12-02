import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';

import type { ManualDepositTender } from '@/features/sales/useManualDeposit';
import { roundMoney } from '@/lib/money';

export type TransferReconciliationRow =
  inferRouterOutputs<AppRouter>['payments']['transferReconciliation']['rows'][number];

/**
 * Server cap of `pendingTransfersInput.limit`. Reading the whole page is what
 * makes fallback derived totals trustworthy: a full page means there may be
 * more tenders, so fallback totals are withheld instead of under-reported.
 */
export const TRANSFER_ROW_LIMIT = 200;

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
  /** Presentations that expired, or null when unavailable. */
  expiredPresentations: number | null;
  /** Presentations that ended without ever becoming a sale tender. */
  unlinkedPresentations: number | null;
  /** Tenders with partial deposits or settled across multiple deposits. */
  partialOrMultipleDeposits: number | null;
  /** Tenders whose deposit chain left unapplied money. */
  excessTenders: number | null;
  /** Unapplied money received (surplus or deposits on dead tenders). */
  unappliedAmount: number | null;
  /** The tender read hit its cap without server deposit metrics. */
  rowsTruncated: boolean;
}

export interface DeriveTransferBucketsArgs {
  counters: Record<string, number>;
  rows: TransferReconciliationRow[];
  pendingPresentations: number | null;
  /** Exact server-side counts across all presentations. */
  presentationCounters?: { expired: number; unlinked: number } | null | undefined;
  /** Exact server-side deposit chain KPIs across the full window. */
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
  pendingPresentations,
  presentationCounters,
  depositMetrics,
}: DeriveTransferBucketsArgs): TransferReconciliationTotals {
  const counter = (status: string): number => counters[status] ?? 0;

  const hasServerDepositMetrics = depositMetrics !== undefined;
  const rowsTruncated = hasServerDepositMetrics ? false : rows.length >= TRANSFER_ROW_LIMIT;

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
    expiredPresentations: presentationCounters ? presentationCounters.expired : null,
    unlinkedPresentations: presentationCounters ? presentationCounters.unlinked : null,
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
