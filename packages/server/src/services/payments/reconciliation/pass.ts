/**
 * Reconciliation pass (writes back to payment_outbox).
 *
 * @module services/payments/reconciliation/pass
 */

import { and, eq, gte, inArray, isNull, lte, ne, notExists, or } from 'drizzle-orm';
import { paymentOutbox, paymentReconciliationProposals, salePayments } from '../../../db/schema.js';
import type { PaymentRailId } from '../../../db/schema.js';
import type { DatabaseInstance } from '../../../db/index.js';
import type { TiebreakContext, TiebreakFn } from '../ai-tiebreak.js';
import { AMOUNT_EPSILON, RECONCILIATION_WINDOW_DAYS, TIEBREAK_WINDOW_MS } from './constants.js';
import { isRailCandidateTender } from './helpers.js';
import type { PaymentOutboxRow } from './types.js';
import {
  isProposableCandidate,
  proposalProviderIdentity,
  proposalProviderTransactionIdSql,
  providerTransactionKey,
  savePaymentProposal,
  statementKey,
} from './proposals.js';

/**
 * One row in an imported provider statement. Mirrors the deterministic
 * fixture under `__fixtures__/payment-statements/`. Live provider workers
 * map their per-API response shapes into this normalized form before
 * handing the batch to `runReconciliationPass`.
 */
export interface StatementRow {
  railId: PaymentRailId;
  reference: string;
  providerTransactionId: string;
  amount: number;
  currencyCode: string;
  status: 'settled' | 'declined' | 'pending';
  settledAt: string;
  fee: number;
}

export type ReconciliationMismatchKind =
  | 'amount_mismatch'
  | 'missing_provider_reference'
  | 'orphan_provider_row'
  | 'provider_issue'
  | 'ambiguous';

export interface ReconciliationPassMismatch {
  kind: ReconciliationMismatchKind;
  railId: PaymentRailId | null;
  paymentOutboxId: string | null;
  salePaymentId: string | null;
  reference: string | null;
  providerTransactionId: string | null;
  amount: number;
  providerAmount: number | null;
  suggestedAction: 'queue_charge' | 'review_provider' | 'adjust_amount' | 'link_tender';
  /** Populated for `ambiguous` mismatches; null otherwise. */
  candidateSalePaymentIds: string[] | null;
}

export interface RunReconciliationPassResult {
  matched: number;
  unmatched: number;
  mismatches: ReconciliationPassMismatch[];
  byKind: Record<ReconciliationMismatchKind, number>;
  tiebreakAttempts: number;
  tiebreakProposed: number;
  tiebreakDegraded: number;
}

export interface RunReconciliationPassOptions {
  /** Optional AI tie-break injected so tests can stub the LLM. */
  aiTiebreak?: TiebreakFn;
  /** Context handed to the tie-break when invoked. */
  aiContext?: TiebreakContext;
  /** Override "now" so tests can stage rows around the cutoff window. */
  now?: Date;
}

/**
 * Walk a batch of provider statement rows and link each to a
 * `payment_outbox` row inside the tenant's reconciliation window.
 *
 * For every statement row:
 * - Strict pass: match by providerTransactionId then by reference
 * (both with amount inside `AMOUNT_EPSILON`).
 * - Fuzzy pass: when no strict hit, scan outbox rows within ±2 days
 * of the statement timestamp whose amount is inside epsilon. Single
 * candidate → match. ≥ 2 candidates → AI tie-break (when wired)
 * or surface as `ambiguous`.
 * - No candidate → surface as `orphan_provider_row`.
 * - An AI recommendation is stored as a pending human-review proposal;
 *   it never mutates the payment outbox.
 *
 * Matched outbox rows transition to `status='settled'` and store the
 * provider transaction id. Statement rows whose status is `declined` or
 * `pending` always surface as a `provider_issue` mismatch even when the
 * link found a candidate, so the operator still sees the failure.
 *
 * Deterministic matches update tenant-scoped `payment_outbox` rows; model
 * recommendations insert tenant-scoped review proposals. Neither path
 * inserts a charge or modifies the completed sale or tender.
 */
export async function runReconciliationPass(
  db: DatabaseInstance,
  tenantId: string,
  statementRows: StatementRow[],
  opts: RunReconciliationPassOptions = {}
): Promise<RunReconciliationPassResult> {
  const now = opts.now ?? new Date();
  const sinceIso = new Date(
    now.getTime() - RECONCILIATION_WINDOW_DAYS * 24 * 60 * 60 * 1000
  ).toISOString();

  const outboxRows = await db
    .select()
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.tenantId, tenantId),
        gte(paymentOutbox.createdAt, sinceIso),
        // A static QR presentation is not a charge: it must never enter the
        // statement pass or any provider reconciliation.
        ne(paymentOutbox.kind, 'presentation')
      )
    )
    .all();
  const tenders = await db
    .select()
    .from(salePayments)
    .where(and(eq(salePayments.tenantId, tenantId), gte(salePayments.createdAt, sinceIso)))
    .all();
  const outboxSalePaymentIds = new Set(
    outboxRows.flatMap(row => (row.salePaymentId ? [row.salePaymentId] : []))
  );

  const indexedByReference = new Map<string, PaymentOutboxRow[]>();
  const indexedByProviderTxId = new Map<string, PaymentOutboxRow[]>();
  for (const row of outboxRows) {
    if (row.reference) {
      const bucket = indexedByReference.get(row.reference) ?? [];
      bucket.push(row);
      indexedByReference.set(row.reference, bucket);
    }
    if (row.providerTransactionId) {
      const bucket = indexedByProviderTxId.get(row.providerTransactionId) ?? [];
      bucket.push(row);
      indexedByProviderTxId.set(row.providerTransactionId, bucket);
    }
  }

  const batchProviderTransactionIds = [
    ...new Set(
      statementRows.flatMap(row =>
        row.providerTransactionId.trim().length > 0 ? [row.providerTransactionId] : []
      )
    ),
  ];
  const proposalRows = await db
    .select({
      statementKey: paymentReconciliationProposals.statementKey,
      evidence: paymentReconciliationProposals.evidence,
      status: paymentReconciliationProposals.status,
      selectedOutboxId: paymentReconciliationProposals.selectedOutboxId,
    })
    .from(paymentReconciliationProposals)
    .where(
      and(
        eq(paymentReconciliationProposals.tenantId, tenantId),
        // Pending rows reserve outbox candidates; reviewed rows only matter when
        // this batch re-reports their provider transaction. Never load history.
        batchProviderTransactionIds.length > 0
          ? or(
              eq(paymentReconciliationProposals.status, 'pending'),
              inArray(proposalProviderTransactionIdSql, batchProviderTransactionIds)
            )
          : eq(paymentReconciliationProposals.status, 'pending')
      )
    )
    .all();
  const priorProposals = new Map(proposalRows.map(row => [row.statementKey, row]));
  const priorProviderTransactions = new Map(
    proposalRows.map(row => [providerTransactionKey(row.evidence.statement), row])
  );
  const unavailableOutboxIds = new Set(
    proposalRows.filter(row => row.status === 'pending').map(row => row.selectedOutboxId)
  );
  const mismatches: ReconciliationPassMismatch[] = [];
  const byKind: Record<ReconciliationMismatchKind, number> = {
    amount_mismatch: 0,
    missing_provider_reference: 0,
    orphan_provider_row: 0,
    provider_issue: 0,
    ambiguous: 0,
  };

  let matched = 0;
  let tiebreakAttempts = 0;
  let tiebreakProposed = 0;
  let tiebreakDegraded = 0;

  for (const statement of statementRows) {
    const exactPriorProposal = priorProposals.get(statementKey(statement));
    const priorProposal =
      exactPriorProposal ?? priorProviderTransactions.get(providerTransactionKey(statement));
    // Only a settled re-report stays behind the human review. A declined or
    // pending re-report must still surface as `provider_issue`, and a corrected
    // row after approval must reach the strict matcher so an amount or currency
    // change against the settled outbox row is not silently dropped.
    if (
      priorProposal &&
      statement.status === 'settled' &&
      (priorProposal.status !== 'approved' || exactPriorProposal)
    ) {
      // Re-imports must not re-call the model or settle a different candidate.
      // A rejected recommendation remains visible as an ambiguous statement.
      if (priorProposal.status !== 'approved') {
        mismatches.push({
          kind: 'ambiguous',
          railId: statement.railId,
          paymentOutboxId: null,
          salePaymentId: null,
          reference: statement.reference,
          providerTransactionId: statement.providerTransactionId,
          amount: statement.amount,
          providerAmount: statement.amount,
          suggestedAction: 'review_provider',
          candidateSalePaymentIds: null,
        });
        byKind.ambiguous += 1;
      }
      continue;
    }
    // Provider-failure statements never settle a tender even if a row
    // looks like a match — they must surface as `provider_issue` so the
    // operator follows up.
    if (statement.status === 'declined' || statement.status === 'pending') {
      const candidate =
        pickStrictCandidate(
          statement,
          indexedByProviderTxId,
          indexedByReference,
          unavailableOutboxIds
        ) ?? null;
      if (candidate) unavailableOutboxIds.add(candidate.id);
      mismatches.push({
        kind: 'provider_issue',
        railId: statement.railId,
        paymentOutboxId: candidate?.id ?? null,
        salePaymentId: candidate?.salePaymentId ?? null,
        reference: statement.reference,
        providerTransactionId: statement.providerTransactionId,
        amount: candidate?.amount ?? statement.amount,
        providerAmount: statement.amount,
        suggestedAction: 'review_provider',
        candidateSalePaymentIds: null,
      });
      byKind.provider_issue += 1;
      continue;
    }

    const strict = pickStrictCandidate(
      statement,
      indexedByProviderTxId,
      indexedByReference,
      unavailableOutboxIds
    );
    if (strict) {
      if (strict.currencyCode !== statement.currencyCode) {
        mismatches.push(blockedSettlementMismatch(statement, strict));
        byKind.ambiguous += 1;
        unavailableOutboxIds.add(strict.id);
        continue;
      }
      const amountDelta = Math.abs(strict.amount - statement.amount);
      if (amountDelta > AMOUNT_EPSILON) {
        mismatches.push({
          kind: 'amount_mismatch',
          railId: strict.railId,
          paymentOutboxId: strict.id,
          salePaymentId: strict.salePaymentId,
          reference: strict.reference,
          providerTransactionId: strict.providerTransactionId,
          amount: strict.amount,
          providerAmount: statement.amount,
          suggestedAction: 'adjust_amount',
          candidateSalePaymentIds: null,
        });
        byKind.amount_mismatch += 1;
        // The outbox row was logically reconciled (we found the
        // counterpart) — only the amount is off. Skip the trailing
        // sweep so the same physical row never double-counts as
        // `missing_provider_reference` with a different suggestedAction.
        unavailableOutboxIds.add(strict.id);
        continue;
      }
      const settlement = await settleOutboxRow(db, tenantId, strict.id, statement);
      unavailableOutboxIds.add(strict.id);
      if (settlement === 'blocked') {
        mismatches.push(blockedSettlementMismatch(statement, strict));
        byKind.ambiguous += 1;
      } else {
        matched += 1;
      }
      continue;
    }

    // Fuzzy pass: candidate set is outbox rows in the same rail with
    // amount inside epsilon AND createdAt within TIEBREAK_WINDOW_MS of
    // the statement timestamp.
    const fuzzy = collectFuzzyCandidates(statement, outboxRows, unavailableOutboxIds);
    if (fuzzy.length === 0) {
      mismatches.push({
        kind: 'orphan_provider_row',
        railId: statement.railId,
        paymentOutboxId: null,
        salePaymentId: null,
        reference: statement.reference,
        providerTransactionId: statement.providerTransactionId,
        amount: statement.amount,
        providerAmount: statement.amount,
        suggestedAction: 'link_tender',
        candidateSalePaymentIds: null,
      });
      byKind.orphan_provider_row += 1;
      continue;
    }

    if (fuzzy.length === 1) {
      const winner = fuzzy[0]!;
      const settlement = await settleOutboxRow(db, tenantId, winner.id, statement);
      unavailableOutboxIds.add(winner.id);
      if (settlement === 'blocked') {
        mismatches.push(blockedSettlementMismatch(statement, winner));
        byKind.ambiguous += 1;
      } else {
        matched += 1;
      }
      continue;
    }

    // Multiple candidates — try the AI tie-break if wired.
    // Skip the paid model call when no candidate could ever become a proposal,
    // including a corrected re-report of an already approved transaction.
    if (
      opts.aiTiebreak &&
      opts.aiContext &&
      !priorProposal &&
      fuzzy.some(candidate => isProposableCandidate(candidate, statement))
    ) {
      if (opts.aiContext.tenantId !== tenantId) {
        throw new Error('Payment AI tie-break context tenant does not match reconciliation tenant');
      }
      tiebreakAttempts += 1;
      const decision = await opts.aiTiebreak(opts.aiContext, {
        statementReference: statement.reference,
        statementAmount: statement.amount,
        statementCurrency: statement.currencyCode,
        statementCreatedAt: statement.settledAt,
        candidates: fuzzy.map(candidate => ({
          salePaymentId: candidate.salePaymentId ?? candidate.id,
          reference: candidate.reference,
          providerTransactionId: candidate.providerTransactionId,
          amount: candidate.amount,
          currencyCode: candidate.currencyCode,
          createdAt: candidate.createdAt,
        })),
      });
      if (decision.ok) {
        const selected = fuzzy.filter(
          candidate =>
            candidate.salePaymentId === decision.salePaymentId ||
            candidate.id === decision.salePaymentId
        );
        // A sale payment can have multiple outbox attempts; a model id
        // that selects more than one physical row is still ambiguous.
        const winner = selected.length === 1 ? selected[0] : undefined;
        if (winner) {
          const proposal = await savePaymentProposal(
            db,
            tenantId,
            statement,
            fuzzy,
            winner,
            decision
          );
          if (proposal?.status === 'pending') {
            tiebreakProposed += 1;
            priorProposals.set(proposal.statementKey, proposal);
            priorProviderTransactions.set(
              providerTransactionKey(proposal.evidence.statement),
              proposal
            );
            unavailableOutboxIds.add(proposal.selectedOutboxId);
          }
        }
      } else {
        tiebreakDegraded += 1;
      }
    }

    mismatches.push({
      kind: 'ambiguous',
      railId: statement.railId,
      paymentOutboxId: null,
      salePaymentId: null,
      reference: statement.reference,
      providerTransactionId: statement.providerTransactionId,
      amount: statement.amount,
      providerAmount: statement.amount,
      suggestedAction: 'review_provider',
      candidateSalePaymentIds: fuzzy.map(candidate => candidate.salePaymentId ?? candidate.id),
    });
    byKind.ambiguous += 1;
  }

  // Surface every captured outbox row that the statement batch did not
  // touch as `missing_provider_reference` — the cashier captured the
  // tender locally but the provider has not settled it inside the window.
  for (const row of outboxRows) {
    if (unavailableOutboxIds.has(row.id)) continue;
    if (row.status === 'settled' || row.status === 'dead_letter') continue;
    if (!row.salePaymentId) continue;
    // Only surface "captured but not yet settled" once per outbox row.
    mismatches.push({
      kind: 'missing_provider_reference',
      railId: row.railId,
      paymentOutboxId: row.id,
      salePaymentId: row.salePaymentId,
      reference: row.reference,
      providerTransactionId: row.providerTransactionId,
      amount: row.amount,
      providerAmount: null,
      suggestedAction: 'queue_charge',
      candidateSalePaymentIds: null,
    });
    byKind.missing_provider_reference += 1;
  }

  for (const tender of tenders) {
    if (!isRailCandidateTender(tender)) continue;
    if (outboxSalePaymentIds.has(tender.id)) continue;
    mismatches.push({
      kind: 'missing_provider_reference',
      railId: null,
      paymentOutboxId: null,
      salePaymentId: tender.id,
      reference: tender.reference,
      providerTransactionId: null,
      amount: tender.amount,
      providerAmount: null,
      suggestedAction: 'queue_charge',
      candidateSalePaymentIds: null,
    });
    byKind.missing_provider_reference += 1;
  }

  const unmatched = mismatches.length;
  return {
    matched,
    unmatched,
    mismatches,
    byKind,
    tiebreakAttempts,
    tiebreakProposed,
    tiebreakDegraded,
  };
}

function pickStrictCandidate(
  statement: StatementRow,
  byProviderTxId: Map<string, PaymentOutboxRow[]>,
  byReference: Map<string, PaymentOutboxRow[]>,
  alreadyMatched: Set<string>
): PaymentOutboxRow | null {
  // providerTransactionId is the strongest deterministic signal — once
  // a rail returns it on charge capture, future settlement statements
  // echo it verbatim.
  const fromTxId = filterStrictCandidates(
    statement,
    byProviderTxId.get(statement.providerTransactionId) ?? [],
    alreadyMatched
  );
  if (fromTxId.length === 1) return fromTxId[0]!;
  const fromReference = filterStrictCandidates(
    statement,
    byReference.get(statement.reference) ?? [],
    alreadyMatched
  );
  if (fromReference.length === 1) return fromReference[0]!;
  return null;
}

function filterStrictCandidates(
  statement: StatementRow,
  rows: PaymentOutboxRow[],
  alreadyMatched: Set<string>
): PaymentOutboxRow[] {
  return rows.filter(
    row =>
      row.railId === statement.railId &&
      !alreadyMatched.has(row.id) &&
      (row.status !== 'settled' ||
        (statement.providerTransactionId.length > 0 &&
          row.providerTransactionId === statement.providerTransactionId))
  );
}

function collectFuzzyCandidates(
  statement: StatementRow,
  outboxRows: PaymentOutboxRow[],
  alreadyMatched: Set<string>
): PaymentOutboxRow[] {
  const statementMs = Date.parse(statement.settledAt);
  if (!Number.isFinite(statementMs)) return [];
  return outboxRows.filter(row => {
    if (alreadyMatched.has(row.id)) return false;
    if (row.railId !== statement.railId || row.status === 'settled') return false;
    if (row.currencyCode !== statement.currencyCode) return false;
    if (Math.abs(row.amount - statement.amount) > AMOUNT_EPSILON) return false;
    const rowMs = Date.parse(row.createdAt);
    if (!Number.isFinite(rowMs)) return false;
    return Math.abs(rowMs - statementMs) <= TIEBREAK_WINDOW_MS;
  });
}

function blockedSettlementMismatch(
  statement: StatementRow,
  candidate: PaymentOutboxRow
): ReconciliationPassMismatch {
  return {
    kind: 'ambiguous',
    railId: statement.railId,
    paymentOutboxId: candidate.id,
    salePaymentId: candidate.salePaymentId,
    reference: statement.reference,
    providerTransactionId: statement.providerTransactionId,
    amount: candidate.amount,
    providerAmount: statement.amount,
    suggestedAction: 'review_provider',
    candidateSalePaymentIds: candidate.salePaymentId ? [candidate.salePaymentId] : null,
  };
}

async function settleOutboxRow(
  db: DatabaseInstance,
  tenantId: string,
  outboxId: string,
  statement: StatementRow
): Promise<'settled' | 'already_settled' | 'blocked'> {
  // This write-time fence also catches a proposal arriving after the pass snapshot.
  const pendingProposal = db
    .select({ id: paymentReconciliationProposals.id })
    .from(paymentReconciliationProposals)
    .where(
      and(
        eq(paymentReconciliationProposals.tenantId, tenantId),
        or(
          and(
            eq(paymentReconciliationProposals.selectedOutboxId, outboxId),
            eq(paymentReconciliationProposals.status, 'pending')
          ),
          proposalProviderIdentity(tenantId, statement)
        )
      )
    );
  const otherSettlement = db
    .select({ id: paymentOutbox.id })
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.tenantId, tenantId),
        ne(paymentOutbox.kind, 'presentation'),
        eq(paymentOutbox.railId, statement.railId),
        eq(paymentOutbox.providerTransactionId, statement.providerTransactionId),
        eq(paymentOutbox.status, 'settled'),
        ne(paymentOutbox.id, outboxId)
      )
    );
  const updated = await db
    .update(paymentOutbox)
    .set({
      status: 'settled',
      providerTransactionId: statement.providerTransactionId,
      updatedAt: new Date().toISOString(),
    })
    .where(
      and(
        eq(paymentOutbox.id, outboxId),
        eq(paymentOutbox.tenantId, tenantId),
        eq(paymentOutbox.railId, statement.railId),
        eq(paymentOutbox.currencyCode, statement.currencyCode),
        gte(paymentOutbox.amount, statement.amount - AMOUNT_EPSILON),
        lte(paymentOutbox.amount, statement.amount + AMOUNT_EPSILON),
        ne(paymentOutbox.status, 'settled'),
        ne(paymentOutbox.status, 'submitting'),
        isNull(paymentOutbox.claimToken),
        isNull(paymentOutbox.lockedAt),
        or(
          isNull(paymentOutbox.providerTransactionId),
          eq(paymentOutbox.providerTransactionId, statement.providerTransactionId)
        ),
        notExists(pendingProposal),
        ...(statement.providerTransactionId.length > 0 ? [notExists(otherSettlement)] : [])
      )
    )
    .run();
  if (updated.changes === 1) return 'settled';
  const current = await db
    .select({
      status: paymentOutbox.status,
      providerTransactionId: paymentOutbox.providerTransactionId,
      amount: paymentOutbox.amount,
      currencyCode: paymentOutbox.currencyCode,
      railId: paymentOutbox.railId,
    })
    .from(paymentOutbox)
    .where(and(eq(paymentOutbox.id, outboxId), eq(paymentOutbox.tenantId, tenantId)))
    .get();
  if (
    current?.status === 'settled' &&
    current.providerTransactionId === statement.providerTransactionId &&
    current.railId === statement.railId &&
    current.currencyCode === statement.currencyCode &&
    Math.abs(current.amount - statement.amount) <= AMOUNT_EPSILON
  ) {
    return 'already_settled';
  }
  return 'blocked';
}
