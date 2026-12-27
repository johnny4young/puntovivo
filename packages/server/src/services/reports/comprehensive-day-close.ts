/**
 * comprehensive manager day-close preview.
 *
 * This is intentionally separate from 's per-cash-session ritual. It
 * aggregates the whole tenant-local day and is only exposed through a
 * manager/admin procedure. Every query carries tenant scope explicitly.
 */

import { and, asc, eq, gte, inArray, isNull, lt, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  cashSessions,
  fiscalDocuments,
  salePayments,
  saleReturns,
  sales,
  users,
  type FiscalDocumentStatus,
  type TransferConfirmationStatus,
  paymentMethodEnum,
} from '../../db/schema.js';
import { roundMoney, sumMoneySql } from '../../lib/money.js';
import { PAYMENT_SUM_EPSILON } from '../../application/sales/policies.js';
import { summarizeDeposits } from '../../application/sales/transfer-adjustment.js';
import {
  readResolutionEffects,
  receivedTransferAmount,
} from '../payments/transfer-reconciliation.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { detectAnomalies, type AnomalyKind } from '../ai/index.js';
import { resolveTenantLocale } from '../tenant-locale.js';
import { calendarDayInTimeZone, resolveUtcDayWindow } from './day-window.js';
import {
  carriedForDaySql,
  closedInWindowConditions,
  hasCashDifference,
  isUnexplainedDifference,
  openAtDayEndConditions,
  parkedRetailDraftConditions,
} from './day-close-checklist.js';

const ANOMALY_BASELINE_DAYS = 30;
const MS_PER_DAY = 24 * 60 * 60 * 1000;
type PaymentMethod = (typeof paymentMethodEnum)[number];

/** Only a proven confirmation counts as received money. */
const CONFIRMED_TRANSFER_STATUSES: readonly TransferConfirmationStatus[] = [
  'manual_confirmed',
  'provider_confirmed',
];

/** Reported or parked for a human: the money is not proven yet. */
const PENDING_TRANSFER_STATUSES: readonly TransferConfirmationStatus[] = [
  'pending',
  'customer_reported',
  'needs_reconciliation',
];

/** Transfer states that never count as received money. */
const REJECTED_TRANSFER_STATUSES: readonly TransferConfirmationStatus[] = ['rejected', 'cancelled'];

/**
 * States a replacement can leave behind. A late provider verdict reopens a dead
 * row into `needs_reconciliation`, so that state is a candidate too; the sale's
 * distribution decides (see `summarizeTransferConfirmations`).
 */
const SUPERSEDED_CANDIDATE_STATUSES: readonly TransferConfirmationStatus[] = [
  'rejected',
  'cancelled',
  'needs_reconciliation',
];

const TRANSFER_STATUSES: readonly TransferConfirmationStatus[] = [
  'pending',
  'customer_reported',
  'manual_confirmed',
  'provider_confirmed',
  'rejected',
  'needs_reconciliation',
  'cancelled',
];

/** One transfer tender of the day, with the sale total it belongs to. */
export interface TransferTenderRow {
  /** The tender row id, so audit evidence can be matched to it. */
  id: string;
  saleId: string;
  /**
   * The tender method. Only transfers enter the money buckets; the other rows
   * of the sale are read for one reason only: to know whether a rejected
   * transfer was replaced (see `summarizeTransferConfirmations`).
   */
  method: PaymentMethod;
  amount: number;
  reference: string | null;
  confirmationStatus: TransferConfirmationStatus | null;
  destinationSnapshot: { id: string; label: string; kind: string } | null;
  transferDestinationId: string | null;
  saleTotal: number;
  /** A voided sale no longer owes its unproven transfer money. */
  saleStatus: string;
}

/**
 * Why a deposit was recorded without applying it to a tender.
 *
 * The contract treats the reason as open-ended: any non-empty value means
 * "recorded, never applied". These are the values this build knows how to name;
 * anything else is still money, so it lands in `other` instead of disappearing.
 */
export const NOT_APPLIED_DEPOSIT_REASONS = ['tender_rejected', 'tender_cancelled'] as const;

export type NotAppliedDepositReason = (typeof NOT_APPLIED_DEPOSIT_REASONS)[number];

/** One side of the not-applied split; `other` catches reasons this build lacks. */
export interface NotAppliedDepositBucket {
  count: number;
  amount: number;
}

/**
 * Money the day's deposits reported that no tender could absorb.
 *
 * This is not sale money and never becomes sale money: the tender it arrived
 * against was rejected or cancelled, so the deposit is recorded as evidence
 * with `appliedAmount: 0`. It is counted here, split by why, and nowhere else.
 */
export interface NotAppliedDepositsSummary {
  /** Deposit movements recorded with a reason. */
  count: number;
  /** Money those movements reported, never applied to any tender. */
  amount: number;
  byReason: Record<NotAppliedDepositReason | 'other', NotAppliedDepositBucket>;
}

/** One deposit movement, as `audit_logs` keeps it. */
export interface DepositMovementRow {
  id: string;
  createdAt: string;
  after: unknown;
}

/** What the day's deposit audit chain says without reading a single tender. */
export interface DepositEvidenceSummary {
  /** Received money above a tender that WAS applied to its sale. */
  unapplied: number;
  /** Received money no tender could absorb. */
  notApplied: NotAppliedDepositsSummary;
  /**
   * Tenders the audit chain proves were dead when money was recorded on them.
   * The proof outlives the tender's state: a late provider verdict can reopen a
   * rejected tender, and the movement that recorded its money as not applied is
   * still evidence of what happened.
   */
  deadTenderIds: ReadonlySet<string>;
  /** Applied deposit amounts per tender up to day end, for the confirmed split. */
  appliedDepositsByTender: ReadonlyMap<string, readonly number[]>;
}

/** One parsed movement. Corrupt evidence never becomes a movement. */
interface ParsedMovement {
  id: string;
  createdAt: string;
  salePaymentId: string;
  /** The movement's own amount, never the tender's running total. */
  verifiedAmount: number;
  /** Non-empty reason when the money was recorded but never applied. */
  notAppliedReason: string | null;
  surplusAmount: number;
}

function zeroNotAppliedDeposits(): NotAppliedDepositsSummary {
  return {
    count: 0,
    amount: 0,
    byReason: {
      tender_rejected: { count: 0, amount: 0 },
      tender_cancelled: { count: 0, amount: 0 },
      other: { count: 0, amount: 0 },
    },
  };
}

function notAppliedReasonBucket(reason: string): NotAppliedDepositReason | 'other' {
  return (NOT_APPLIED_DEPOSIT_REASONS as readonly string[]).includes(reason)
    ? (reason as NotAppliedDepositReason)
    : 'other';
}

function readReason(after: Record<string, unknown>): string | null {
  const reason = after['notAppliedReason'];
  if (typeof reason !== 'string') return null;
  const trimmed = reason.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * Read one movement without trusting the payload.
 *
 * The chain is evidence, not a schema: a row can predate a field or come from
 * an older build. A movement without a readable tender and a finite positive
 * amount is skipped instead of counted, so corrupt evidence can never move
 * money.
 */
function parseMovement(row: DepositMovementRow): ParsedMovement | null {
  if (row.after === null || typeof row.after !== 'object' || Array.isArray(row.after)) {
    return null;
  }
  const after = row.after as Record<string, unknown>;
  const salePaymentId = after['salePaymentId'];
  if (typeof salePaymentId !== 'string' || salePaymentId.length === 0) return null;
  const verified = after['verifiedAmount'];
  if (typeof verified !== 'number' || !Number.isFinite(verified)) return null;
  const verifiedAmount = roundMoney(verified);
  if (verifiedAmount <= 0) return null;
  const surplus = after['surplusAmount'];
  return {
    id: row.id,
    createdAt: row.createdAt,
    salePaymentId,
    verifiedAmount,
    notAppliedReason: readReason(after),
    surplusAmount:
      typeof surplus === 'number' && Number.isFinite(surplus) && surplus > 0
        ? roundMoney(surplus)
        : 0,
  };
}

/** Deterministic chronological order, with code-unit id as tie-break. */
function compareMovements(left: ParsedMovement, right: ParsedMovement): number {
  const leftMs = Date.parse(left.createdAt);
  const rightMs = Date.parse(right.createdAt);
  if (Number.isFinite(leftMs) && Number.isFinite(rightMs) && leftMs !== rightMs) {
    return leftMs - rightMs;
  }
  if (left.createdAt !== right.createdAt) {
    return left.createdAt < right.createdAt ? -1 : 1;
  }
  return left.id < right.id ? -1 : left.id > right.id ? 1 : 0;
}

function isRecordedAfter(candidate: ParsedMovement, reference: ParsedMovement): boolean {
  return compareMovements(candidate, reference) > 0;
}

/**
 * Split the day's deposit movements into money above an applied tender
 * (`unapplied`) and money no tender absorbed (`notApplied`). A not-applied
 * movement drops out once the same tender applies money afterwards, and only
 * `dayMovements` are money: `tenderHistory` supplies the tender facts.
 */
export function summarizeDepositEvidence(input: {
  dayMovements: readonly DepositMovementRow[];
  tenderHistory: readonly DepositMovementRow[];
  /** Tenders whose surplus a manager refunded or kept: no longer unapplied. */
  surplusResolvedTenderIds?: ReadonlySet<string>;
}): DepositEvidenceSummary {
  const notApplied = zeroNotAppliedDeposits();
  const deadTenderIds = new Set<string>();
  let unapplied = 0;

  // Merge and deduplicate `tenderHistory` with `dayMovements` so same-day rows
  // lacking a sale link still enter the running-surplus and dead-tender state.
  const mergedById = new Map<string, ParsedMovement>();
  for (const row of [...input.tenderHistory, ...input.dayMovements]) {
    const parsed = parseMovement(row);
    if (parsed && !mergedById.has(parsed.id)) mergedById.set(parsed.id, parsed);
  }
  const history = [...mergedById.values()].sort(compareMovements);
  const appliedByTender = new Map<string, ParsedMovement[]>();
  // `surplusAmount` in the payload is the tender's running surplus at the
  // moment of the movement, not the money that movement added. Summing it per
  // movement double-counts every earlier deposit ($110k then $20k against a
  // $100k tender would report $40k unapplied instead of $30k), so the money of
  // a movement is the delta against the tender's previous cumulative figure.
  const surplusDeltaById = new Map<string, number>();
  const runningSurplus = new Map<string, number>();
  for (const movement of history) {
    if (movement.notAppliedReason !== null) {
      deadTenderIds.add(movement.salePaymentId);
      continue;
    }
    const prior = runningSurplus.get(movement.salePaymentId) ?? 0;
    surplusDeltaById.set(movement.id, roundMoney(Math.max(0, movement.surplusAmount - prior)));
    runningSurplus.set(movement.salePaymentId, Math.max(prior, movement.surplusAmount));
    const applied = appliedByTender.get(movement.salePaymentId);
    if (applied) applied.push(movement);
    else appliedByTender.set(movement.salePaymentId, [movement]);
  }

  const ofDay = input.dayMovements
    .map(parseMovement)
    .filter((movement): movement is ParsedMovement => movement !== null)
    .sort(compareMovements);

  for (const movement of ofDay) {
    if (movement.notAppliedReason === null) {
      if (input.surplusResolvedTenderIds?.has(movement.salePaymentId)) continue;
      // A movement the tender history does not cover is the first one this read
      // saw for that tender, so its own figure is already the delta.
      const delta = surplusDeltaById.get(movement.id) ?? movement.surplusAmount;
      unapplied = roundMoney(unapplied + delta);
      continue;
    }
    const appliedLater = (appliedByTender.get(movement.salePaymentId) ?? []).some(applied =>
      isRecordedAfter(applied, movement)
    );
    if (appliedLater) continue;
    notApplied.count += 1;
    notApplied.amount = roundMoney(notApplied.amount + movement.verifiedAmount);
    const bucket = notApplied.byReason[notAppliedReasonBucket(movement.notAppliedReason)];
    bucket.count += 1;
    bucket.amount = roundMoney(bucket.amount + movement.verifiedAmount);
  }

  const appliedDepositsByTender = new Map<string, number[]>();
  for (const [tenderId, movements] of appliedByTender) {
    appliedDepositsByTender.set(
      tenderId,
      movements.map(movement => movement.verifiedAmount)
    );
  }
  return { unapplied, notApplied, deadTenderIds, appliedDepositsByTender };
}

export interface TransferConfirmationDestinationSummary {
  destinationId: string | null;
  label: string | null;
  kind: string | null;
  /** Proven money for this destination. */
  confirmed: number;
  /** Reported but unproven money for this destination. */
  pending: number;
  /**
   * Active transfer tenders grouped here. A superseded tender is no longer
   * money of this destination, so it is not counted as one.
   */
  count: number;
  /** Distinct bank references the operator recorded, sorted. */
  references: string[];
}

export interface TransferConfirmationSummary {
  /** Total of the day's sales that carry at least one transfer tender. */
  saleTotal: number;
  /**
   * The live transfer tenders of the day, so each peso of tender is counted
   * once. Every transfer row lands either here or in `superseded`, and
   * `reported = confirmed + pending + rejected + legacy` always holds.
   */
  reported: number;
  /** Proven received money. Never merged with `pending`. */
  confirmed: number;
  /** Reported, unproven or parked money. Never merged with `confirmed`. */
  pending: number;
  /**
   * Rejected or cancelled tenders the sale still needs: its other tenders do
   * NOT cover its total, so nothing replaced them and the money they were meant
   * to carry is still unproven. Stays visible as evidence.
   */
  rejected: number;
  /**
   * Tenders written before the confirmation lifecycle existed. They stay their
   * own bucket: reporting them as confirmed would invent evidence, and
   * reporting them as pending would claim money already counted in revenue.
   */
  legacy: number;
  /**
   * Transfer tenders the sale's own money already covered — the leftover row of
   * a replacement (the original leaves `rejected`, or a late verdict reopens it
   * into `needs_reconciliation`, while the re-issued rows stay active).
   *
   * Reported as evidence and deliberately outside every money bucket:
   * `reported + superseded` is the sum of every transfer tender row of the day,
   * so nothing is hidden and no peso is counted twice.
   */
  superseded: number;
  /** Money received above what the sale expected; never applied to a sale. */
  unapplied: number;
  /** Confirmed tender money that never arrived because a manager accepted the shortfall. */
  shortfallAccepted: number;
  /** Money received that no tender absorbed: never sale money, never revenue. */
  notApplied: NotAppliedDepositsSummary;
  byStatus: Record<TransferConfirmationStatus | 'legacy', number>;
  destinations: TransferConfirmationDestinationSummary[];
}

function zeroTransferStatusCounts(): Record<TransferConfirmationStatus | 'legacy', number> {
  return {
    ...(Object.fromEntries(TRANSFER_STATUSES.map(status => [status, 0])) as Record<
      TransferConfirmationStatus,
      number
    >),
    legacy: 0,
  };
}

/**
 * One sale's tender distribution, as the supersession rule reads it.
 *
 * The rule is per sale because the sale total is the only thing that says how
 * much money the tenders are allowed to state.
 */
interface SaleDistribution {
  saleTotal: number;
  /** Money of this sale that no candidate claims: what it always keeps. */
  liveTotal: number;
  /** Rows that only the distribution can settle, in priority then row order. */
  candidates: Array<{
    id: string;
    amount: number;
    status: TransferConfirmationStatus | null;
    order: number;
  }>;
}

/**
 * Split the day's transfer tenders into confirmed, pending, rejected and
 * legacy money, per frozen destination. Confirmed and pending are reported
 * separately on purpose: a single transfer figure would let a manager read
 * unconfirmed money as cash in the drawer.
 *
 * `tenders` is the WHOLE tender distribution of the day's sales, not just the
 * transfer rows the buckets are built from. The other methods are needed for
 * one question only: who absorbed the money of a dead transfer? See
 * `supersededTenderIds` below.
 */
export function summarizeTransferConfirmations(
  tenders: readonly TransferTenderRow[],
  evidence: DepositEvidenceSummary,
  acceptedShortfallReceived: ReadonlyMap<string, number> = new Map()
): TransferConfirmationSummary {
  const byStatus = zeroTransferStatusCounts();
  const saleTotals = new Map<string, number>();
  const destinations = new Map<string, TransferConfirmationDestinationSummary>();
  const referencesByDestination = new Map<string, Set<string>>();
  let reported = 0;
  let confirmed = 0;
  let pending = 0;
  let rejected = 0;
  let legacy = 0;
  let superseded = 0;
  let shortfallAccepted = 0;

  // Pass 1: a dead-state or dead-evidence row is a candidate, and it is
  // superseded only when the sale has no room left for it, so a replacement's
  // leftover never counts twice while a needed rejection keeps its money visible.
  const isSupersededCandidate = (row: TransferTenderRow): boolean => {
    if (row.method !== 'transfer') return false;
    if (row.confirmationStatus === null) return false;
    // Proven bank money is never superseded by historical dead-tender markers.
    if (CONFIRMED_TRANSFER_STATUSES.includes(row.confirmationStatus)) return false;
    if (SUPERSEDED_CANDIDATE_STATUSES.includes(row.confirmationStatus)) {
      return true;
    }
    return evidence.deadTenderIds.has(row.id);
  };
  const perSale = new Map<string, SaleDistribution>();
  for (let index = 0; index < tenders.length; index += 1) {
    const row = tenders[index]!;
    const amount = roundMoney(row.amount);
    let aggregate = perSale.get(row.saleId);
    if (!aggregate) {
      aggregate = {
        saleTotal: roundMoney(row.saleTotal),
        liveTotal: 0,
        candidates: [],
      };
      perSale.set(row.saleId, aggregate);
    }
    if (isSupersededCandidate(row)) {
      aggregate.candidates.push({
        id: row.id,
        amount,
        status: row.confirmationStatus,
        order: index,
      });
      continue;
    }
    aggregate.liveTotal = roundMoney(aggregate.liveTotal + amount);
  }
  const candidatePriority = (status: TransferConfirmationStatus | null): number =>
    status === 'needs_reconciliation' ? 0 : 1;
  const supersededTenderIds = new Set<string>();
  for (const aggregate of perSale.values()) {
    if (aggregate.candidates.length === 0) continue;
    // A zero-total sale gives the comparison nothing to hold on to.
    if (aggregate.saleTotal <= 0) continue;
    // Active/reconciling candidates claim room before abandoned rejected/cancelled rows.
    const orderedCandidates = [...aggregate.candidates].sort(
      (left, right) =>
        candidatePriority(left.status) - candidatePriority(right.status) || left.order - right.order
    );
    let liveTotal = aggregate.liveTotal;
    for (const candidate of orderedCandidates) {
      // Covered without it: this is the copy a replacement left behind.
      const saleCovered = liveTotal + PAYMENT_SUM_EPSILON >= aggregate.saleTotal;
      // Or the sale has no room left once all live tenders are counted.
      const noRoom = liveTotal + candidate.amount > aggregate.saleTotal + PAYMENT_SUM_EPSILON;
      if (saleCovered || noRoom) {
        supersededTenderIds.add(candidate.id);
        continue;
      }
      liveTotal = roundMoney(liveTotal + candidate.amount);
    }
  }

  // Pass 2 — money buckets. Non-transfer tenders carry no confirmation state
  // and are not part of this section's money.
  for (const row of tenders) {
    if (row.method !== 'transfer') continue;

    const amount = roundMoney(row.amount);
    const status = row.confirmationStatus;
    const knownStatus = status !== null && Object.hasOwn(byStatus, status);
    // Proven money on a voided sale did reach the bank; anything else is not owed.
    if (
      row.saleStatus === 'voided' &&
      knownStatus &&
      !CONFIRMED_TRANSFER_STATUSES.includes(status)
    ) {
      continue;
    }
    saleTotals.set(row.saleId, roundMoney(row.saleTotal));
    // Deposits applied to an unconfirmed tender are proven money, as on the receipt.
    const applied =
      knownStatus && PENDING_TRANSFER_STATUSES.includes(status)
        ? roundMoney(
            summarizeDeposits(amount, evidence.appliedDepositsByTender.get(row.id) ?? [])
              .appliedAmount
          )
        : 0;
    if (supersededTenderIds.has(row.id)) {
      // The row is still counted in its lifecycle state…
      if (knownStatus) byStatus[status] += 1;
      else byStatus.legacy += 1;
      // …but its amount is evidence, never a second copy of the money.
      superseded = roundMoney(superseded + amount);
      continue;
    }

    reported = roundMoney(reported + amount);
    const received = receivedTransferAmount(row, acceptedShortfallReceived);

    if (!knownStatus) {
      legacy = roundMoney(legacy + amount);
      byStatus.legacy += 1;
    } else {
      byStatus[status] += 1;
      if (CONFIRMED_TRANSFER_STATUSES.includes(status)) {
        confirmed = roundMoney(confirmed + received);
        shortfallAccepted = roundMoney(shortfallAccepted + amount - received);
      } else if (PENDING_TRANSFER_STATUSES.includes(status)) {
        confirmed = roundMoney(confirmed + applied);
        pending = roundMoney(pending + amount - applied);
      } else if (REJECTED_TRANSFER_STATUSES.includes(status)) {
        rejected = roundMoney(rejected + amount);
      }
    }

    // The frozen destination id, falling back to the snapshot's own id so a
    // tender whose indexed column is missing still groups with its snapshot.
    const rawDestinationId =
      row.transferDestinationId?.trim() || row.destinationSnapshot?.id?.trim() || '';
    const destinationId = rawDestinationId.length > 0 ? rawDestinationId : null;
    const snapshotLabel = row.destinationSnapshot?.label?.trim() || null;
    const snapshotKind = row.destinationSnapshot?.kind?.trim() || null;
    const key = destinationId ?? 'snapshotless';
    const existingGroup = destinations.get(key);
    const group = existingGroup ?? {
      destinationId,
      label: snapshotLabel,
      kind: snapshotKind,
      confirmed: 0,
      pending: 0,
      count: 0,
      references: [],
    };
    if (existingGroup) {
      if (group.label === null && snapshotLabel) {
        group.label = snapshotLabel;
      }
      if (group.kind === null && snapshotKind) {
        group.kind = snapshotKind;
      }
    }
    group.count += 1;
    if (knownStatus && CONFIRMED_TRANSFER_STATUSES.includes(status)) {
      group.confirmed = roundMoney(group.confirmed + received);
    } else if (knownStatus && PENDING_TRANSFER_STATUSES.includes(status)) {
      group.confirmed = roundMoney(group.confirmed + applied);
      group.pending = roundMoney(group.pending + amount - applied);
    }
    destinations.set(key, group);

    const reference = row.reference?.trim();
    if (reference) {
      const set = referencesByDestination.get(key) ?? new Set<string>();
      set.add(reference);
      referencesByDestination.set(key, set);
    }
  }

  const destinationRows = [...destinations.entries()]
    .map(([key, group]) => ({
      ...group,
      references: [...(referencesByDestination.get(key) ?? [])].sort(),
    }))
    // Deterministic order: labelled destinations first, then by id.
    .sort((left, right) => {
      const leftLabel = left.label ?? '\uffff';
      const rightLabel = right.label ?? '\uffff';
      return (
        leftLabel.localeCompare(rightLabel) ||
        (left.destinationId ?? '').localeCompare(right.destinationId ?? '')
      );
    });

  let saleTotal = 0;
  for (const total of saleTotals.values()) {
    saleTotal = roundMoney(saleTotal + total);
  }

  return {
    saleTotal,
    reported,
    confirmed,
    pending,
    rejected,
    legacy,
    superseded,
    unapplied: roundMoney(evidence.unapplied),
    shortfallAccepted,
    notApplied: evidence.notApplied,
    byStatus,
    destinations: destinationRows,
  };
}

const FISCAL_STATUSES: readonly FiscalDocumentStatus[] = [
  'pending',
  'sent',
  'accepted',
  'rejected',
  'contingency',
  'voided',
  'notified_correction',
  'partial_send',
];

/** Sent or queued and not yet decided by the authority. */
const FISCAL_IN_PROGRESS_STATUSES = [
  'pending',
  'sent',
  'contingency',
  'notified_correction',
  'partial_send',
] as const satisfies readonly FiscalDocumentStatus[];

export function countFiscalInProgress(byStatus: Record<FiscalDocumentStatus, number>): number {
  return FISCAL_IN_PROGRESS_STATUSES.reduce((sum, status) => sum + byStatus[status], 0);
}

/** Documents a business day reports: emitted inside its window, whatever their status now. */
export function fiscalDocumentsInWindow(
  tenantId: string,
  startIso: string,
  endExclusiveIso: string
) {
  return and(
    eq(fiscalDocuments.tenantId, tenantId),
    gte(fiscalDocuments.emittedAt, startIso),
    lt(fiscalDocuments.emittedAt, endExclusiveIso)
  );
}

/** Sales-origin fiscal documents only, so purchase DSE/NADS never distort day-close sales reconciliation. */
export function salesFiscalDocumentsInWindow(
  tenantId: string,
  startIso: string,
  endExclusiveIso: string
) {
  return and(
    fiscalDocumentsInWindow(tenantId, startIso, endExclusiveIso),
    inArray(fiscalDocuments.source, ['sale', 'void', 'return']),
    isNull(fiscalDocuments.purchaseId)
  );
}

const ANOMALY_KINDS: readonly AnomalyKind[] = [
  'ticketsPerHourSpike',
  'voidRate',
  'refundAmount',
  'noSaleSessions',
];

export type DayCloseReadinessCode =
  | 'open_sessions'
  | 'unexplained_differences'
  | 'unresolved_drafts'
  | 'cash_discrepancies'
  | 'fiscal_pending'
  | 'fiscal_rejected'
  | 'high_anomalies'
  | 'transfers_pending'
  | 'transfers_rejected'
  | 'transfer_deposits_not_applied'
  | 'commissions_not_tracked'
  | 'waste_not_tracked';

export interface DayCloseCashierNote {
  sessionId: string;
  registerName: string;
  cashierName: string | null;
  overShort: number;
  note: string;
  recordedAt: string;
  differenceReason: string | null;
  differenceNote: string | null;
}

export interface ComprehensiveDayCloseReport {
  date: string;
  timeZone: string;
  currencyCode: string;
  generatedAt: string;
  window: { start: string; endExclusive: string };
  sales: {
    count: number;
    subtotal: number;
    discounts: number;
    taxes: number;
    tips: number;
    serviceCharges: number;
    grossRevenue: number;
    refundAmount: number;
    netRevenue: number;
  };
  payments: Array<{ method: PaymentMethod; amount: number; transactionCount: number }>;
  /**
   * Transfer confirmation evidence for the day. Additive: it never rewrites
   * `sales`, `payments` or `cash` — those keep their historical meaning.
   *
   * Optional so a close computed (and signed) before the section existed stays
   * structurally valid; the service always fills it for a fresh report.
   */
  transferConfirmations?: TransferConfirmationSummary;
  cash: {
    closedSessions: number;
    openSessions: number;
    expected: number;
    counted: number;
    overShort: number;
    balancedSessions: number;
    discrepancySessions: number;
    cashierNotes?: DayCloseCashierNote[];
  };
  fiscal: {
    total: number;
    totalAmount: number;
    byStatus: Record<FiscalDocumentStatus, number>;
  };
  adjustments: {
    voids: { count: number; amount: number };
    refunds: { count: number; amount: number };
    /** Prepared or prechecked drafts discarded that day. They never were revenue. */
    discards?: { count: number; amount: number };
  };
  anomalies: {
    total: number;
    high: number;
    medium: number;
    byKind: Record<AnomalyKind, number>;
  };
  capabilities: {
    commissions: 'not_tracked';
    waste: 'not_tracked';
  };
  readiness: {
    readyToSign: boolean;
    blockers: DayCloseReadinessCode[];
    warnings: DayCloseReadinessCode[];
  };
}

export interface ComputeComprehensiveDayCloseInput {
  tenantId: string;
  date: string;
  now?: Date;
}

export function zeroFiscalStatusCounts(): Record<FiscalDocumentStatus, number> {
  return Object.fromEntries(FISCAL_STATUSES.map(status => [status, 0])) as Record<
    FiscalDocumentStatus,
    number
  >;
}

function zeroAnomalyKindCounts(): Record<AnomalyKind, number> {
  return Object.fromEntries(ANOMALY_KINDS.map(kind => [kind, 0])) as Record<AnomalyKind, number>;
}

function grossSales(tenantId: string, start: string, endExclusive: string) {
  // Attribute carried-over drafts and overnight checks to their completion day.
  const occurredAt = sql<string>`coalesce(${sales.checkoutCompletedAt}, ${sales.createdAt})`;
  return and(
    eq(sales.tenantId, tenantId),
    inArray(sales.status, ['completed', 'voided']),
    gte(occurredAt, start),
    lt(occurredAt, endExclusive)
  );
}

/** Compute one immutable-ready report preview. No report row is persisted here. */
export async function computeComprehensiveDayCloseReport(
  db: DatabaseInstance,
  input: ComputeComprehensiveDayCloseInput
): Promise<ComprehensiveDayCloseReport> {
  const now = input.now ?? new Date();
  const locale = await resolveTenantLocale(db, input.tenantId);

  if (input.date > calendarDayInTimeZone(now, locale.timezone)) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'DAY_CLOSE_FUTURE_DATE',
      message: 'Cannot build a day-close report for a future date',
      details: { date: input.date, timeZone: locale.timezone },
    });
  }
  const { startIso, endExclusiveIso } = resolveUtcDayWindow(input.date, locale.timezone);

  // Gross sales are event-stable: a later void/refund must not erase the sale
  // from the day it occurred. Adjustment events are deducted on their own day.
  const saleFilter = grossSales(input.tenantId, startIso, endExclusiveIso);
  const saleRow = db
    .select({
      count: sql<number>`count(*)`,
      subtotal: sql<number>`coalesce(sum(${sales.subtotal}), 0)`,
      discounts: sql<number>`coalesce(sum(${sales.discountAmount}), 0)`,
      taxes: sql<number>`coalesce(sum(${sales.taxAmount}), 0)`,
      tips: sql<number>`coalesce(sum(${sales.tipAmount}), 0)`,
      serviceCharges: sql<number>`coalesce(sum(${sales.serviceChargeAmount}), 0)`,
      total: sumMoneySql(sales.total),
    })
    .from(sales)
    .where(saleFilter)
    .get();

  const paymentRows = db
    .select({
      method: salePayments.method,
      amount: sumMoneySql(salePayments.amount),
      transactionCount: sql<number>`count(*)`,
    })
    .from(salePayments)
    .innerJoin(sales, eq(salePayments.saleId, sales.id))
    .where(and(eq(salePayments.tenantId, input.tenantId), saleFilter))
    .groupBy(salePayments.method)
    .orderBy(salePayments.method)
    .all();

  // Transfer confirmation evidence. Read straight from the tender rows and the
  // audit trail the confirmation service already writes: no financial service
  // is changed, and the historical `payments` block above keeps its meaning.
  //
  // The whole tender distribution of the day is read, not only the transfer
  // rows: a rejected transfer can only be told apart from a replaced one by the
  // tenders of its own sale (see `summarizeTransferConfirmations`).
  const tenderRows = db
    .select({
      id: salePayments.id,
      saleId: salePayments.saleId,
      method: salePayments.method,
      amount: salePayments.amount,
      reference: salePayments.reference,
      confirmationStatus: salePayments.confirmationStatus,
      destinationSnapshot: salePayments.destinationSnapshot,
      transferDestinationId: salePayments.transferDestinationId,
      saleTotal: sales.total,
      saleStatus: sales.status,
    })
    .from(salePayments)
    .innerJoin(sales, and(eq(salePayments.saleId, sales.id), eq(sales.tenantId, input.tenantId)))
    .where(and(eq(salePayments.tenantId, input.tenantId), saleFilter))
    // Oldest first, so the first frozen snapshot seen for a destination is the
    // earliest one the store printed.
    .orderBy(salePayments.createdAt, salePayments.id)
    .all();

  // The movements themselves up to day-end so historical closes stay reproducible.
  const daySaleIds = [
    ...new Set(tenderRows.filter(row => row.method === 'transfer').map(row => row.saleId)),
  ];
  const depositColumns = {
    id: auditLogs.id,
    createdAt: auditLogs.createdAt,
    resourceId: auditLogs.resourceId,
    after: auditLogs.after,
  };
  // Money: the tenant's movements recorded inside the day window.
  const dayDepositRows = db
    .select(depositColumns)
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, input.tenantId),
        eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed'),
        gte(auditLogs.createdAt, startIso),
        lt(auditLogs.createdAt, endExclusiveIso)
      )
    )
    .orderBy(auditLogs.createdAt, auditLogs.id)
    .all();
  // A prior-day sale can take a deposit today: its money is in `dayDepositRows`,
  // so its history has to be read too or the delta and the "applied later" proof
  // would be missing exactly for the movements that need them.
  const priorDaySaleIds = dayDepositRows
    .map(row => row.resourceId)
    .filter((id): id is string => typeof id === 'string' && id.length > 0);
  const historySaleIds = [...new Set([...daySaleIds, ...priorDaySaleIds])];
  // Chunk `IN (...)` reads to stay well below SQLite's bind-variable ceiling.
  const HISTORY_ID_CHUNK_SIZE = 500;
  const tenderHistoryRows: Array<{
    id: string;
    createdAt: string;
    resourceId: string;
    after: Record<string, unknown> | null;
  }> = [];
  for (let offset = 0; offset < historySaleIds.length; offset += HISTORY_ID_CHUNK_SIZE) {
    const chunk = historySaleIds.slice(offset, offset + HISTORY_ID_CHUNK_SIZE);
    tenderHistoryRows.push(
      ...db
        .select(depositColumns)
        .from(auditLogs)
        .where(
          and(
            eq(auditLogs.tenantId, input.tenantId),
            eq(auditLogs.action, 'sale_payment.transfer_manual_confirmed'),
            eq(auditLogs.resourceType, 'sale'),
            inArray(auditLogs.resourceId, chunk),
            lt(auditLogs.createdAt, endExclusiveIso)
          )
        )
        .orderBy(auditLogs.createdAt, auditLogs.id)
        .all()
    );
  }
  const resolutionEffects = readResolutionEffects(db, {
    tenantId: input.tenantId,
    saleIds: historySaleIds,
    before: endExclusiveIso,
  });
  const isLiveDeposit = (row: { id: string }) => !resolutionEffects.voidedDepositIds.has(row.id);
  const transferConfirmations = summarizeTransferConfirmations(
    tenderRows,
    summarizeDepositEvidence({
      dayMovements: dayDepositRows.filter(isLiveDeposit),
      tenderHistory: tenderHistoryRows.filter(isLiveDeposit),
      surplusResolvedTenderIds: resolutionEffects.surplusResolvedTenderIds,
    }),
    resolutionEffects.acceptedShortfallReceived
  );

  const closedSessionRows = db
    .select({
      id: cashSessions.id,
      registerName: cashSessions.registerName,
      cashierName: users.name,
      expected: cashSessions.expectedBalance,
      counted: cashSessions.actualCount,
      overShort: cashSessions.overShort,
      differenceReason: cashSessions.differenceReason,
      differenceNote: cashSessions.differenceNote,
      cashierClosingNote: cashSessions.cashierClosingNote,
      cashierClosingNoteAt: cashSessions.cashierClosingNoteAt,
    })
    .from(cashSessions)
    .leftJoin(users, eq(users.id, cashSessions.cashierId))
    .where(closedInWindowConditions(input.tenantId, startIso, endExclusiveIso))
    .orderBy(asc(cashSessions.closedAt), asc(cashSessions.id))
    .all();

  const openAtDayEnd =
    db
      .select({ count: sql<number>`count(*)` })
      .from(cashSessions)
      .where(openAtDayEndConditions(input.tenantId, endExclusiveIso))
      .get()?.count ?? 0;

  const unresolvedDrafts =
    db
      .select({ count: sql<number>`count(*)` })
      .from(sales)
      .where(
        and(
          parkedRetailDraftConditions(input.tenantId, endExclusiveIso),
          sql`not ${carriedForDaySql(startIso)}`
        )
      )
      .get()?.count ?? 0;

  const fiscalRows = db
    .select({
      status: fiscalDocuments.status,
      source: fiscalDocuments.source,
      count: sql<number>`count(*)`,
      amount: sql<number>`coalesce(sum(${fiscalDocuments.totalAmount}), 0)`,
    })
    .from(fiscalDocuments)
    .where(salesFiscalDocumentsInWindow(input.tenantId, startIso, endExclusiveIso))
    .groupBy(fiscalDocuments.status, fiscalDocuments.source)
    .all();

  const returnRow = db
    .select({
      count: sql<number>`count(*)`,
      amount: sumMoneySql(saleReturns.refundAmount),
    })
    .from(saleReturns)
    .where(
      and(
        eq(saleReturns.tenantId, input.tenantId),
        gte(saleReturns.createdAt, startIso),
        lt(saleReturns.createdAt, endExclusiveIso)
      )
    )
    .get();

  const voidRow = db
    .select({
      count: sql<number>`count(*)`,
      amount: sumMoneySql(sales.total),
    })
    .from(auditLogs)
    .leftJoin(sales, and(eq(auditLogs.resourceId, sales.id), eq(sales.tenantId, input.tenantId)))
    .where(
      and(
        eq(auditLogs.tenantId, input.tenantId),
        eq(auditLogs.action, 'sale.void'),
        gte(auditLogs.createdAt, startIso),
        lt(auditLogs.createdAt, endExclusiveIso)
      )
    )
    .get();

  const discardRow = db
    .select({
      count: sql<number>`count(*)`,
      amount: sumMoneySql(sales.total),
    })
    .from(auditLogs)
    .leftJoin(sales, and(eq(auditLogs.resourceId, sales.id), eq(sales.tenantId, input.tenantId)))
    .where(
      and(
        eq(auditLogs.tenantId, input.tenantId),
        eq(auditLogs.action, 'sale.discard'),
        sql`json_extract(${auditLogs.metadata}, '$.controlled') = 1`,
        gte(auditLogs.createdAt, startIso),
        lt(auditLogs.createdAt, endExclusiveIso)
      )
    )
    .get();

  const anomalyTo = new Date(Date.parse(endExclusiveIso) - 1);
  const anomalyFrom = new Date(Date.parse(startIso) - (ANOMALY_BASELINE_DAYS - 1) * MS_PER_DAY);
  const anomalyResult = await detectAnomalies(db, {
    tenantId: input.tenantId,
    from: anomalyFrom,
    to: anomalyTo,
  });
  const dayAlerts = anomalyResult.alerts.filter(
    alert => alert.occurredAt >= startIso && alert.occurredAt < endExclusiveIso
  );

  const refundAmount = roundMoney(returnRow?.amount ?? 0);
  const voidAmount = roundMoney(voidRow?.amount ?? 0);
  const grossRevenue = roundMoney(saleRow?.total ?? 0);
  const fiscalByStatus = zeroFiscalStatusCounts();
  let fiscalTotal = 0;
  let fiscalTotalAmount = 0;
  for (const row of fiscalRows) {
    fiscalByStatus[row.status] += row.count;
    fiscalTotal += row.count;
    // Sale documents add to the authority-facing total; credit documents
    // generated by a void/return subtract. Raw fiscal amounts are positive.
    fiscalTotalAmount = roundMoney(
      fiscalTotalAmount + (row.source === 'sale' ? row.amount : -row.amount)
    );
  }

  let expected = 0;
  let counted = 0;
  let overShort = 0;
  let balancedSessions = 0;
  for (const row of closedSessionRows) {
    expected = roundMoney(expected + row.expected);
    counted = roundMoney(counted + (row.counted ?? 0));
    overShort = roundMoney(overShort + (row.overShort ?? 0));
    if (row.counted !== null && row.overShort !== null && !hasCashDifference(row.overShort)) {
      balancedSessions += 1;
    }
  }

  const anomaliesByKind = zeroAnomalyKindCounts();
  let highAnomalies = 0;
  for (const alert of dayAlerts) {
    anomaliesByKind[alert.kind] += 1;
    if (alert.severity === 'high') highAnomalies += 1;
  }

  const cashierNotes: DayCloseCashierNote[] = closedSessionRows
    .filter(
      (row): row is typeof row & { cashierClosingNote: string; cashierClosingNoteAt: string } =>
        row.cashierClosingNote !== null && row.cashierClosingNoteAt !== null
    )
    .map(row => ({
      sessionId: row.id,
      registerName: row.registerName,
      cashierName: row.cashierName ?? null,
      overShort: roundMoney(row.overShort ?? 0),
      note: row.cashierClosingNote,
      recordedAt: row.cashierClosingNoteAt,
      differenceReason: row.differenceReason,
      differenceNote: row.differenceNote,
    }));

  const discrepancySessions = closedSessionRows.length - balancedSessions;
  const blockers: DayCloseReadinessCode[] = [];
  const warnings: DayCloseReadinessCode[] = [];
  if (openAtDayEnd > 0) blockers.push('open_sessions');
  if (closedSessionRows.some(isUnexplainedDifference)) blockers.push('unexplained_differences');
  if (unresolvedDrafts > 0) blockers.push('unresolved_drafts');
  if (discrepancySessions > 0) warnings.push('cash_discrepancies');
  if (countFiscalInProgress(fiscalByStatus) > 0) warnings.push('fiscal_pending');
  if (fiscalByStatus.rejected > 0) warnings.push('fiscal_rejected');
  if (highAnomalies > 0) warnings.push('high_anomalies');
  if (transferConfirmations.pending > 0) warnings.push('transfers_pending');
  if (transferConfirmations.rejected > 0) warnings.push('transfers_rejected');
  if (transferConfirmations.notApplied.count > 0) warnings.push('transfer_deposits_not_applied');
  // Coverage gaps remain explicit but follow actionable reconciliation risks.
  warnings.push('commissions_not_tracked', 'waste_not_tracked');

  return {
    date: input.date,
    timeZone: locale.timezone,
    currencyCode: locale.currency,
    generatedAt: now.toISOString(),
    window: { start: startIso, endExclusive: endExclusiveIso },
    sales: {
      count: saleRow?.count ?? 0,
      subtotal: roundMoney(saleRow?.subtotal ?? 0),
      discounts: roundMoney(saleRow?.discounts ?? 0),
      taxes: roundMoney(saleRow?.taxes ?? 0),
      tips: roundMoney(saleRow?.tips ?? 0),
      serviceCharges: roundMoney(saleRow?.serviceCharges ?? 0),
      grossRevenue,
      refundAmount,
      netRevenue: roundMoney(grossRevenue - refundAmount - voidAmount),
    },
    payments: paymentRows.map(row => ({
      method: row.method,
      amount: roundMoney(row.amount),
      transactionCount: row.transactionCount,
    })),
    transferConfirmations,
    cash: {
      closedSessions: closedSessionRows.length,
      openSessions: openAtDayEnd,
      expected,
      counted,
      overShort,
      balancedSessions,
      discrepancySessions,
      ...(cashierNotes.length > 0 ? { cashierNotes } : {}),
    },
    fiscal: { total: fiscalTotal, totalAmount: fiscalTotalAmount, byStatus: fiscalByStatus },
    adjustments: {
      voids: { count: voidRow?.count ?? 0, amount: voidAmount },
      refunds: { count: returnRow?.count ?? 0, amount: refundAmount },
      ...(discardRow && discardRow.count > 0
        ? { discards: { count: discardRow.count, amount: roundMoney(discardRow.amount) } }
        : {}),
    },
    anomalies: {
      total: dayAlerts.length,
      high: highAnomalies,
      medium: dayAlerts.length - highAnomalies,
      byKind: anomaliesByKind,
    },
    capabilities: { commissions: 'not_tracked', waste: 'not_tracked' },
    readiness: { readyToSign: blockers.length === 0, blockers, warnings },
  };
}
