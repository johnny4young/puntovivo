import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';

import type { ManualDepositTender } from '@/features/sales/useManualDeposit';

export type TransferReconciliationRow =
  inferRouterOutputs<AppRouter>['payments']['transferReconciliation']['rows'][number];

/** Server cap of `pendingTransfersInput.limit`; the table shows at most this many rows. */
export const TRANSFER_ROW_LIMIT = 200;

/** Local midnight as ISO, the lower bound of the header counters. */
export function startOfLocalDayIso(now: Date = new Date()): string {
  const day = new Date(now);
  day.setHours(0, 0, 0, 0);
  return day.toISOString();
}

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
}

export interface DeriveTransferBucketsArgs {
  counters: Record<string, number>;
  pendingPresentations: number | null;
  /** Exact server-side counts across all presentations; undefined until the read resolves. */
  presentationCounters?: { expired: number; unlinked: number } | undefined;
  /** Exact server-side deposit chain KPIs; undefined until the read resolves. */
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
  pendingPresentations,
  presentationCounters,
  depositMetrics,
}: DeriveTransferBucketsArgs): TransferReconciliationTotals {
  const counter = (status: string): number => counters[status] ?? 0;

  return {
    reported: counter('customer_reported'),
    confirmed: counter('manual_confirmed') + counter('provider_confirmed'),
    rejected: counter('rejected'),
    awaitingReconciliation: counter('needs_reconciliation'),
    pending: counter('pending'),
    pendingPresentations,
    expiredPresentations: presentationCounters?.expired ?? null,
    unlinkedPresentations: presentationCounters?.unlinked ?? null,
    partialOrMultipleDeposits: depositMetrics?.partialOrMultipleDeposits ?? null,
    excessTenders: depositMetrics?.excessTenders ?? null,
    unappliedAmount: depositMetrics?.unappliedAmount ?? null,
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
