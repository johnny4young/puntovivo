import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';

import type { ManualDepositTender } from '@/features/sales/useManualDeposit';

export type TransferReconciliationRow =
  inferRouterOutputs<AppRouter>['payments']['transferReconciliation']['rows'][number];

export type TransferResolution =
  'surplus_refunded' | 'surplus_kept' | 'accept_shortfall' | 'void_deposit' | 'reject';

/** Resolutions the server allows for this transfer row given its status and active deposits. */
export function availableTransferResolutions(row: TransferReconciliationRow): TransferResolution[] {
  const hasActiveDeposits = (row.deposits?.length ?? 0) > 0;
  if (row.confirmationStatus === 'pending' || row.confirmationStatus === 'customer_reported') {
    return hasActiveDeposits ? [] : ['reject'];
  }
  if (row.confirmationStatus !== 'needs_reconciliation') {
    return [];
  }
  const options: TransferResolution[] = [];
  if (row.surplusAmount > 0) {
    options.push('surplus_refunded', 'surplus_kept');
  }
  if (row.appliedAmount > 0 && row.amount - row.appliedAmount > 0) {
    options.push('accept_shortfall');
  }
  // Received money is voided, never rejected away.
  if (hasActiveDeposits) options.push('void_deposit');
  else options.push('reject');
  return options;
}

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
  /** QRs on screen right now. */
  pendingPresentations: number;
  /** Presentations that expired. */
  expiredPresentations: number;
  /** Presentations that ended without ever becoming a sale tender. */
  unlinkedPresentations: number;
  /** Tenders with partial deposits or settled across multiple deposits. */
  partialOrMultipleDeposits: number;
  /** Tenders whose deposit chain left unapplied money. */
  excessTenders: number;
  /** Unapplied money received (surplus or deposits on dead tenders). */
  unappliedAmount: number;
}

export type TransferReconciliationAnswer = Pick<
  inferRouterOutputs<AppRouter>['payments']['transferReconciliation'],
  'counters' | 'presentationCounters' | 'depositMetrics'
>;

/** Turn the reconciliation read into the header buckets; every figure is server-computed. */
export function deriveTransferBuckets({
  counters,
  presentationCounters,
  depositMetrics,
}: TransferReconciliationAnswer): TransferReconciliationTotals {
  const counter = (status: string): number => counters[status] ?? 0;

  return {
    reported: counter('customer_reported'),
    confirmed: counter('manual_confirmed') + counter('provider_confirmed'),
    rejected: counter('rejected'),
    awaitingReconciliation: counter('needs_reconciliation'),
    pending: counter('pending'),
    pendingPresentations: presentationCounters.open,
    expiredPresentations: presentationCounters.expired,
    unlinkedPresentations: presentationCounters.unlinked,
    partialOrMultipleDeposits: depositMetrics.partialOrMultipleDeposits,
    excessTenders: depositMetrics.excessTenders,
    unappliedAmount: depositMetrics.unappliedAmount,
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
