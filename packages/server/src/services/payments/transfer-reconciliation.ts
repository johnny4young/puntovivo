/**
 * Transfer reconciliation surface.
 *
 * Everything here reads and writes the tables that already exist. A manual
 * deposit is not a separate kind of record: it is the transfer tender itself,
 * accumulated across immutable audit rows via `summarizeDeposits`, with an
 * audit row naming the operator who verified the money.
 *
 * @module services/payments/transfer-reconciliation
 */
import { and, desc, eq, gte, inArray, lte, notInArray, sql } from 'drizzle-orm';
import { TRPCError } from '@trpc/server';

import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  cashSessions,
  paymentOutbox,
  salePayments,
  sales,
  siteTransferDestinations,
} from '../../db/schema.js';
import type { TransferConfirmationStatus } from '../../db/schema/base.js';
import {
  summarizeDeposits,
  type DepositAccumulation,
  type DepositAccumulationStatus,
} from '../../application/sales/transfer-adjustment.js';
import { isTransferConfirmed } from '../../application/sales/transfer-confirmation.js';
import { roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../audit-logs.js';

const PENDING_STATUSES = ['pending', 'customer_reported', 'needs_reconciliation'] as const;

/** The immutable audit action that records one deposit movement. */
const DEPOSIT_AUDIT_ACTION = 'sale_payment.transfer_manual_confirmed';

/**
 * Why a recorded deposit was never applied to its tender.
 *
 * The money still arrived: the audit row keeps it, with `appliedAmount: 0`.
 * Only a dead tender (one a replacement already superseded, or one the operator
 * cancelled) produces these, and only the audit chain states it —
 * `sale_payments` has no column for it and gets none.
 */
export type DepositNotAppliedReason = 'tender_rejected' | 'tender_cancelled';

function notAppliedReasonFor(
  status: TransferConfirmationStatus | null | undefined
): DepositNotAppliedReason | null {
  if (status === 'rejected') return 'tender_rejected';
  if (status === 'cancelled') return 'tender_cancelled';
  return null;
}

export interface PendingTransferRow {
  salePaymentId: string;
  saleId: string;
  saleNumber: string | null;
  siteId: string | null;
  amount: number;
  reference: string | null;
  confirmationStatus: string | null;
  confirmationSource: string | null;
  confirmedAt: string | null;
  destinationSnapshot: { id: string; label: string; kind: string } | null;
  createdAt: string;
  /** Linked static QR presentation id when this tender was paid against one. */
  presentationId: string | null;
  /**
   * Money the deposit chain applied to this tender, accumulated across every
   * movement and capped at `amount`. Not the last reported instalment.
   */
  appliedAmount: number;
  /** Received money above `amount`: reported, never applied to the sale. */
  surplusAmount: number;
}

/** One recorded deposit movement, as the immutable audit chain preserves it. */
interface RecordedDeposit {
  salePaymentId: string;
  /** The movement's own amount (never the tender's running total). */
  verifiedAmount: number;
  /** Cumulative applied amount at the time the movement was recorded. */
  appliedAmount: number;
  /** Cumulative surplus at the time the movement was recorded. */
  surplusAmount: number;
  status: DepositAccumulationStatus;
  idempotencyKey: string | null;
  /**
   * Set when the movement was recorded against a dead tender and therefore
   * never applied. Any recorded reason counts as not applied, so a value a
   * future build adds is read the conservative way instead of as money.
   */
  notAppliedReason: string | null;
  /** When the movement was recorded; set by `readRecordedDeposits` only. */
  recordedAt?: string;
}

/**
 * Read one deposit payload without trusting it.
 *
 * The chain is evidence, not a schema: a row can predate a field, or be
 * written by an older build. Anything without a finite positive
 * `verifiedAmount` is skipped instead of counted, so corrupt evidence can never
 * move money.
 */
function readDepositPayload(after: Record<string, unknown> | null): RecordedDeposit | null {
  const salePaymentId = after?.['salePaymentId'];
  const verified = after?.['verifiedAmount'];
  if (typeof salePaymentId !== 'string' || salePaymentId.length === 0) return null;
  if (typeof verified !== 'number') return null;
  const verifiedAmount = roundMoney(verified);
  if (!Number.isFinite(verifiedAmount) || verifiedAmount <= 0) return null;

  const applied = after?.['appliedAmount'];
  const appliedAmount =
    typeof applied === 'number' && Number.isFinite(applied) && applied >= 0
      ? roundMoney(applied)
      : verifiedAmount;
  const surplus = after?.['surplusAmount'];
  const surplusAmount =
    typeof surplus === 'number' && Number.isFinite(surplus) && surplus >= 0
      ? roundMoney(surplus)
      : 0;
  const idempotencyKey = after?.['idempotencyKey'];
  const notAppliedReason = after?.['notAppliedReason'];

  return {
    salePaymentId,
    verifiedAmount,
    appliedAmount,
    surplusAmount,
    // Only an explicit manual confirmation is trusted; every other value (or a
    // corrupt one) leaves the tender for a human decision.
    status: after?.['status'] === 'manual_confirmed' ? 'manual_confirmed' : 'needs_reconciliation',
    idempotencyKey:
      typeof idempotencyKey === 'string' && idempotencyKey.length > 0 ? idempotencyKey : null,
    notAppliedReason:
      typeof notAppliedReason === 'string' && notAppliedReason.length > 0 ? notAppliedReason : null,
  };
}

/**
 * The deposit chain of the given sales, always tenant-scoped.
 *
 * This is the only source of the accumulated amount: `sale_payments` holds the
 * tender's current state and has no running-total column (and gets none — the
 * design keeps the evidence in the immutable chain). Called inside the writer
 * transaction on the write path, so the aggregate a deposit is applied to can
 * never be stale.
 */
function readRecordedDeposits(
  db: DatabaseInstance,
  args: { tenantId: string; saleIds: readonly string[] }
): RecordedDeposit[] {
  if (args.saleIds.length === 0) return [];
  const rows = db
    .select({ after: auditLogs.after, createdAt: auditLogs.createdAt })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, args.tenantId),
        eq(auditLogs.action, DEPOSIT_AUDIT_ACTION),
        eq(auditLogs.resourceType, 'sale'),
        inArray(auditLogs.resourceId, [...args.saleIds])
      )
    )
    .all();

  const deposits: RecordedDeposit[] = [];
  for (const row of rows) {
    const deposit = readDepositPayload(row.after);
    if (deposit) deposits.push({ ...deposit, recordedAt: row.createdAt });
  }
  return deposits;
}

/**
 * One recorded movement by its idempotency key, tenant-wide.
 *
 * Keys are minted per movement, so a key identifies the same money no matter
 * which tender or sale a caller names now. Looking the key up across the whole
 * tenant (not just the tender being written) is what stops a replayed key from
 * landing a second time against a different tender: scoping the lookup to the
 * tender made every cross-tender replay look like brand-new money. The SQL
 * prefilter keeps the read on `idx_audit_logs_tenant_action_created` and the
 * payload is still validated by `readDepositPayload` before it is trusted.
 */
function findRecordedDepositByKey(
  db: DatabaseInstance,
  args: { tenantId: string; idempotencyKey: string }
): RecordedDeposit | null {
  const row = db
    .select({ after: auditLogs.after })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, args.tenantId),
        eq(auditLogs.action, DEPOSIT_AUDIT_ACTION),
        sql`json_extract(${auditLogs.after}, '$.idempotencyKey') = ${args.idempotencyKey}`
      )
    )
    // A pre-existing duplicate would be damage this rule no longer creates;
    // the earliest row is the movement the key was minted for, so it is the one
    // the replay reflects.
    .orderBy(auditLogs.createdAt)
    .get();
  if (!row) return null;

  const deposit = readDepositPayload(row.after);
  // The SQL match is a prefilter over JSON text: confirm the payload says the
  // same thing before any of it is used.
  if (!deposit || deposit.idempotencyKey !== args.idempotencyKey) return null;
  return deposit;
}

/**
 * Only the movements that were actually APPLIED, grouped by tender.
 *
 * A movement recorded against a tender that was already rejected or cancelled
 * is evidence of received money, not applied money (`notAppliedReason`).
 * Feeding it into the accumulation would make a dead tender look paid — and a
 * receipt would print money as applied that the sale never absorbed. Both read
 * paths and the write path build their sums through this one grouping, so a
 * tender whose only movement was not applied carries no applied amount
 * anywhere.
 */
function appliedDepositsByTender(deposits: readonly RecordedDeposit[]): Map<string, number[]> {
  const byTender = new Map<string, number[]>();
  for (const deposit of deposits) {
    if (deposit.notAppliedReason !== null) continue;
    const recorded = byTender.get(deposit.salePaymentId);
    if (recorded) recorded.push(deposit.verifiedAmount);
    else byTender.set(deposit.salePaymentId, [deposit.verifiedAmount]);
  }
  return byTender;
}

/**
 * What the recorded deposits add up to, per tender of one sale.
 *
 * The sale read model needs the same arithmetic the reconciliation surface and
 * the deposit write path use: a receipt must show how much of a transfer was
 * actually received and how much money arrived above the tender. One shared
 * derivation, so a printed receipt can never disagree with the tender row.
 * Tenders without a manual deposit chain simply do not appear in the map.
 */
export function accumulateSaleDeposits(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    saleId: string;
    tenders: readonly {
      id: string;
      amount: number;
      confirmationStatus?: TransferConfirmationStatus | null;
    }[];
  }
): Map<string, DepositAccumulation> {
  const accumulationByTender = new Map<string, DepositAccumulation>();
  if (args.tenders.length === 0) return accumulationByTender;

  const amountsByTender = appliedDepositsByTender(
    readRecordedDeposits(db, { tenantId: args.tenantId, saleIds: [args.saleId] })
  );

  for (const tender of args.tenders) {
    if (notAppliedReasonFor(tender.confirmationStatus) !== null) continue;
    const deposits = amountsByTender.get(tender.id);
    if (!deposits) continue;
    const accumulation = summarizeDeposits(tender.amount, deposits);
    // Stay aligned with listPendingTransfers when a tender with prior manual
    // deposits later settles via provider or manual confirmation.
    if (isTransferConfirmed(tender.confirmationStatus)) {
      accumulationByTender.set(tender.id, {
        receivedAmount: accumulation.receivedAmount,
        appliedAmount: roundMoney(tender.amount),
        remainingAmount: 0,
        surplusAmount: 0,
        status: 'manual_confirmed',
      });
      continue;
    }
    accumulationByTender.set(tender.id, accumulation);
  }
  return accumulationByTender;
}

/**
 * Transfer tenders that are not settled yet, with the filters the Operations
 * payments surface offers. Superseded tenders are excluded: they are history,
 * not money owed.
 */
export function listPendingTransfers(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    siteId?: string | undefined;
    status?: TransferConfirmationStatus | undefined;
    from?: string | undefined;
    to?: string | undefined;
    limit?: number | undefined;
  }
): PendingTransferRow[] {
  const conditions = [
    eq(salePayments.tenantId, args.tenantId),
    eq(salePayments.method, 'transfer'),
    notInArray(sales.status, ['voided', 'cancelled']),
    args.status
      ? eq(salePayments.confirmationStatus, args.status)
      : inArray(salePayments.confirmationStatus, [...PENDING_STATUSES]),
  ];
  if (args.from) conditions.push(gte(salePayments.createdAt, args.from));
  if (args.to) conditions.push(lte(salePayments.createdAt, args.to));

  const resolvedSiteId = sql<
    string | null
  >`coalesce(${cashSessions.siteId}, ${siteTransferDestinations.siteId})`;

  const rows = db
    .select({
      salePaymentId: salePayments.id,
      saleId: salePayments.saleId,
      saleNumber: sales.saleNumber,
      siteId: resolvedSiteId,
      amount: salePayments.amount,
      reference: salePayments.reference,
      confirmationStatus: salePayments.confirmationStatus,
      confirmationSource: salePayments.confirmationSource,
      confirmedAt: salePayments.confirmedAt,
      destinationSnapshot: salePayments.destinationSnapshot,
      createdAt: salePayments.createdAt,
    })
    .from(salePayments)
    .innerJoin(sales, and(eq(sales.id, salePayments.saleId), eq(sales.tenantId, args.tenantId)))
    .leftJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, args.tenantId))
    )
    // `sale_payments` carries no site column, so the site is resolved from the
    // sale's cash session first and falls back to the frozen destination's site.
    .leftJoin(
      siteTransferDestinations,
      and(
        eq(siteTransferDestinations.id, salePayments.transferDestinationId),
        eq(siteTransferDestinations.tenantId, args.tenantId)
      )
    )
    .where(and(...conditions, ...(args.siteId ? [sql`${resolvedSiteId} = ${args.siteId}`] : [])))
    .orderBy(desc(salePayments.createdAt))
    .limit(args.limit ?? 100)
    .all();

  if (rows.length === 0) return [];

  // The movements behind each tender, in one tenant-scoped read instead of one
  // query per row. Both the write path and this projection go through
  // `summarizeDeposits`, so the surface never invents its own client-side sum.
  const depositsByTender = appliedDepositsByTender(
    readRecordedDeposits(db, {
      tenantId: args.tenantId,
      saleIds: [...new Set(rows.map(row => row.saleId))],
    })
  );

  // Batch-read linked static QR presentations in one indexed query so the
  // reconciliation dialog reports the actual presentation instead of guessing.
  const linkedPresentations = db
    .select({
      id: paymentOutbox.id,
      salePaymentId: paymentOutbox.salePaymentId,
    })
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.tenantId, args.tenantId),
        eq(paymentOutbox.kind, 'presentation'),
        inArray(
          paymentOutbox.salePaymentId,
          rows.map(row => row.salePaymentId)
        )
      )
    )
    .orderBy(desc(paymentOutbox.createdAt))
    .all();
  const presentationByTender = new Map<string, string>();
  for (const presentation of linkedPresentations) {
    if (presentation.salePaymentId && !presentationByTender.has(presentation.salePaymentId)) {
      presentationByTender.set(presentation.salePaymentId, presentation.id);
    }
  }

  return rows.map(row => {
    const presentationId = presentationByTender.get(row.salePaymentId) ?? null;
    const dead = notAppliedReasonFor(row.confirmationStatus) !== null;
    if (dead) {
      return {
        ...row,
        presentationId,
        appliedAmount: 0,
        surplusAmount: 0,
      };
    }
    const accumulation = summarizeDeposits(
      row.amount,
      depositsByTender.get(row.salePaymentId) ?? []
    );
    // A tender confirmed without a manual deposit chain (a reference typed at
    // the register, or a provider verdict) is applied in full: there are no
    // movements to accumulate.
    const settled = isTransferConfirmed(row.confirmationStatus);
    return {
      ...row,
      presentationId,
      appliedAmount: settled ? roundMoney(row.amount) : accumulation.appliedAmount,
      surplusAmount: settled ? 0 : accumulation.surplusAmount,
    };
  });
}

/**
 * Record money the operator actually verified against the bank.
 *
 * The confirmed amount of a transfer tender is the SUM of the deposits applied
 * to it, never the last reported instalment: two legitimate 50 deposits on a
 * 100 tender complete it. A sum that falls short or exceeds the tender is
 * parked in `needs_reconciliation` so a human decides, and the excess is
 * reported as surplus. The sale total is not rewritten.
 *
 * Each call keeps its own immutable `sale_payment.transfer_manual_confirmed`
 * row, written in the same transaction as the tender update. Replaying a
 * movement (`idempotencyKey`) returns the recorded outcome instead of adding
 * the money twice, and a key already recorded for another tender or amount is
 * refused: the key names one movement, so reusing it is a mistake, never two
 * movements.
 *
 * A deposit received against a tender that is already dead (`rejected` or
 * `cancelled`) is NOT applied and NOT lost: nothing about the tender row
 * changes, `sales.total` stays as it is, and the movement is recorded in the
 * audit chain with `appliedAmount: 0`, `status: 'needs_reconciliation'` and a
 * `notAppliedReason`, so the day close can report the money in its own bucket.
 * It is an answer, not an error: the money did arrive.
 */
export function registerManualDeposit(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    actorId: string;
    saleId: string;
    salePaymentId: string;
    verifiedAmount: number;
    reference: string | null;
    valueDate: string | null;
    note: string | null;
    operationId?: string | undefined;
    idempotencyKey?: string | undefined;
  }
): { appliedAmount: number; surplusAmount: number; status: string } {
  const now = new Date().toISOString();

  // The whole check-and-write runs inside one writer transaction, and the
  // recorded deposits are read inside it: two racing deposits can never both
  // read the same prior total. `immediate` takes the write lock before that
  // read instead of upgrading mid-transaction, so the serialization is not
  // left to chance.
  return db.transaction(
    tx => {
      const sale = tx
        .select({ total: sales.total, cashSessionId: sales.cashSessionId, status: sales.status })
        .from(sales)
        .where(and(eq(sales.id, args.saleId), eq(sales.tenantId, args.tenantId)))
        .get();
      if (!sale) throw new TRPCError({ code: 'NOT_FOUND', message: 'Sale not found' });
      if (sale.status === 'voided' || sale.status === 'cancelled') {
        throw new TRPCError({
          code: 'CONFLICT',
          message: 'Cannot record a deposit on a voided or cancelled sale',
        });
      }

      // A sale belongs to the site of its cash session. Registering the deposit
      // from another site's reconciliation view would tie the money to the
      // wrong register, so the caller's site is checked against the sale here
      // and not only against the tenant.
      const saleSiteId = sale.cashSessionId
        ? (tx
            .select({ siteId: cashSessions.siteId })
            .from(cashSessions)
            .where(
              and(eq(cashSessions.id, sale.cashSessionId), eq(cashSessions.tenantId, args.tenantId))
            )
            .get()?.siteId ?? null)
        : null;
      if (saleSiteId !== null && saleSiteId !== args.siteId) {
        throw new TRPCError({
          code: 'CONFLICT',
          message: 'The sale belongs to another site',
        });
      }

      const tenders = tx
        .select({
          id: salePayments.id,
          method: salePayments.method,
          amount: salePayments.amount,
          reference: salePayments.reference,
          confirmationStatus: salePayments.confirmationStatus,
          transferDestinationId: salePayments.transferDestinationId,
        })
        .from(salePayments)
        .where(and(eq(salePayments.saleId, args.saleId), eq(salePayments.tenantId, args.tenantId)))
        .all();

      const targetIndex = tenders.findIndex(tender => tender.id === args.salePaymentId);
      if (targetIndex < 0) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Transfer tender not found' });
      }
      const target = tenders[targetIndex]!;
      if (target.method !== 'transfer') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Only transfer tenders take a deposit',
        });
      }

      if (saleSiteId === null && target.transferDestinationId) {
        const destinationSiteId =
          tx
            .select({ siteId: siteTransferDestinations.siteId })
            .from(siteTransferDestinations)
            .where(
              and(
                eq(siteTransferDestinations.id, target.transferDestinationId),
                eq(siteTransferDestinations.tenantId, args.tenantId)
              )
            )
            .get()?.siteId ?? null;
        if (destinationSiteId !== null && destinationSiteId !== args.siteId) {
          throw new TRPCError({
            code: 'CONFLICT',
            message: 'The sale belongs to another site',
          });
        }
      }

      const verifiedAmount = roundMoney(args.verifiedAmount);
      if (!Number.isFinite(verifiedAmount) || verifiedAmount <= 0) {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'A deposit requires a positive verified amount',
        });
      }

      // A retried movement is not new money: answer with what was already
      // recorded for that key, without a second audit row or tender update.
      // Checked before terminal-status guards so a retry whose tender settled
      // in the meantime still returns the recorded movement outcome.
      if (args.idempotencyKey !== undefined) {
        const replay = findRecordedDepositByKey(tx, {
          tenantId: args.tenantId,
          idempotencyKey: args.idempotencyKey,
        });
        if (replay) {
          const sameMovement =
            replay.salePaymentId === args.salePaymentId &&
            roundMoney(replay.verifiedAmount) === verifiedAmount;
          if (!sameMovement) {
            throw new TRPCError({
              code: 'CONFLICT',
              message: 'This idempotency key already recorded a different deposit',
            });
          }
          return {
            appliedAmount: replay.appliedAmount,
            surplusAmount: replay.surplusAmount,
            status: replay.status,
          };
        }
      }

      if (target.confirmationStatus === 'provider_confirmed') {
        throw new TRPCError({
          code: 'CONFLICT',
          message: 'This transfer was already confirmed by the provider',
        });
      }

      // A tender that is already closed (manual_confirmed or historical NULL)
      // is terminal: accepting another deposit — even an exact-amount one —
      // would overwrite confirmation metadata or double-record settled money.
      if (isTransferConfirmed(target.confirmationStatus)) {
        throw new TRPCError({
          code: 'CONFLICT',
          message:
            'This transfer is already closed; record the movement through reconciliation instead of reopening it',
        });
      }

      const recorded = readRecordedDeposits(tx, {
        tenantId: args.tenantId,
        saleIds: [args.saleId],
      }).filter(entry => entry.salePaymentId === args.salePaymentId);

      // The tender can be dead before the money lands: a replacement plan
      // rejected it, or the operator cancelled it. Rewriting it would resurrect
      // a superseded tender inside the sale — and `sales.total` with it — so the
      // movement is recorded as evidence and nothing else changes.
      const notAppliedReason = notAppliedReasonFor(target.confirmationStatus);
      if (notAppliedReason !== null) {
        writeAuditLog({
          tx,
          tenantId: args.tenantId,
          actorId: args.actorId,
          action: DEPOSIT_AUDIT_ACTION,
          resourceType: 'sale',
          resourceId: args.saleId,
          before: {
            confirmationStatus: target.confirmationStatus,
            amount: target.amount,
            reference: target.reference,
          },
          after: {
            salePaymentId: args.salePaymentId,
            verifiedAmount,
            appliedAmount: 0,
            surplusAmount: 0,
            status: 'needs_reconciliation',
            notAppliedReason,
            reference: args.reference ?? target.reference,
            valueDate: args.valueDate,
            note: args.note,
            idempotencyKey: args.idempotencyKey ?? null,
          },
          ...(args.operationId !== undefined ? { operationId: args.operationId } : {}),
        });

        return { appliedAmount: 0, surplusAmount: 0, status: 'needs_reconciliation' };
      }

      // A transfer is confirmed only when the accumulated money covers what the
      // sale expected. An excess or a shortfall both land in reconciliation:
      // neither is allowed to silently rewrite the sale, and a partial deposit
      // must not make the tender look paid while the customer still owes the
      // rest. Movements that were never applied stay out of the sum, so a tender
      // reopened for review does not count money it never absorbed.
      const appliedAmounts = appliedDepositsByTender(recorded).get(args.salePaymentId) ?? [];
      const accumulation = summarizeDeposits(target.amount, [...appliedAmounts, verifiedAmount]);
      const status = accumulation.status;

      tx.update(salePayments)
        .set({
          // The reference the operator read on the statement is part of the
          // evidence: persist it instead of dropping it.
          reference: args.reference ?? target.reference,
          confirmationStatus: status,
          // Only an effective confirmation carries a source and an actor.
          // `needs_reconciliation` is a parked state, not a confirmation, so it
          // must not clobber the columns of the state it came from.
          ...(status === 'manual_confirmed'
            ? {
                confirmationSource: 'operator' as const,
                confirmedBy: args.actorId,
                confirmedAt: now,
              }
            : {}),
        })
        .where(
          and(eq(salePayments.id, args.salePaymentId), eq(salePayments.tenantId, args.tenantId))
        )
        .run();
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: DEPOSIT_AUDIT_ACTION,
        resourceType: 'sale',
        resourceId: args.saleId,
        before: {
          confirmationStatus: target.confirmationStatus,
          amount: target.amount,
          reference: target.reference,
        },
        after: {
          salePaymentId: args.salePaymentId,
          verifiedAmount,
          appliedAmount: accumulation.appliedAmount,
          surplusAmount: accumulation.surplusAmount,
          status,
          reference: args.reference ?? target.reference,
          valueDate: args.valueDate,
          note: args.note,
          idempotencyKey: args.idempotencyKey ?? null,
        },
        ...(args.operationId !== undefined ? { operationId: args.operationId } : {}),
      });

      return {
        appliedAmount: accumulation.appliedAmount,
        surplusAmount: accumulation.surplusAmount,
        status,
      };
    },
    { behavior: 'immediate' }
  );
}

/** Counters for the reconciliation centre header. */
export function transferReconciliationCounters(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string | null,
  window?: { from?: string | undefined; to?: string | undefined }
): Record<string, number> {
  const windowConditions = [];
  if (window?.from) windowConditions.push(gte(salePayments.createdAt, window.from));
  if (window?.to) windowConditions.push(lte(salePayments.createdAt, window.to));
  const resolvedSiteId = sql<
    string | null
  >`coalesce(${cashSessions.siteId}, ${siteTransferDestinations.siteId})`;
  const rows = db
    .select({ status: salePayments.confirmationStatus, count: sql<number>`count(*)` })
    .from(salePayments)
    .innerJoin(sales, and(eq(sales.id, salePayments.saleId), eq(sales.tenantId, tenantId)))
    .leftJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, tenantId))
    )
    .leftJoin(
      siteTransferDestinations,
      and(
        eq(siteTransferDestinations.id, salePayments.transferDestinationId),
        eq(siteTransferDestinations.tenantId, tenantId)
      )
    )
    .where(
      and(
        eq(salePayments.tenantId, tenantId),
        eq(salePayments.method, 'transfer'),
        notInArray(sales.status, ['voided', 'cancelled']),
        ...(siteId ? [sql`${resolvedSiteId} = ${siteId}`] : []),
        ...windowConditions
      )
    )
    .groupBy(salePayments.confirmationStatus)
    .all();

  const counters: Record<string, number> = {};
  for (const row of rows) {
    counters[row.status ?? 'legacy_null'] = Number(row.count);
  }
  return counters;
}

/** Server-computed static QR presentation counters for the reconciliation centre. */
export interface PresentationReconciliationCounters {
  /** QRs on screen right now; ignores the window, since a 24 h QR can predate it. */
  open: number;
  expired: number;
  unlinked: number;
}

/**
 * Exact presentation counts scoped to the tenant (and optional site). Expired
 * and unlinked follow the window; open counts every QR still on screen.
 */
export function presentationReconciliationCounters(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string | null,
  window?: { from?: string | undefined; to?: string | undefined }
): PresentationReconciliationCounters {
  const conditions = [eq(paymentOutbox.tenantId, tenantId), eq(paymentOutbox.kind, 'presentation')];
  if (siteId) {
    conditions.push(sql`json_extract(${paymentOutbox.payload}, '$.siteId') = ${siteId}`);
  }
  const open = db
    .select({ count: sql<number>`count(*)` })
    .from(paymentOutbox)
    .where(and(...conditions, eq(paymentOutbox.status, 'presented')))
    .get();
  if (window?.from) conditions.push(gte(paymentOutbox.createdAt, window.from));
  if (window?.to) conditions.push(lte(paymentOutbox.createdAt, window.to));

  const row = db
    .select({
      expired: sql<number>`coalesce(sum(case when ${paymentOutbox.status} = 'timeout' then 1 else 0 end), 0)`,
      unlinked: sql<number>`coalesce(sum(case when ${paymentOutbox.status} not in ('presented', 'linked') and ${paymentOutbox.salePaymentId} is null then 1 else 0 end), 0)`,
    })
    .from(paymentOutbox)
    .where(and(...conditions))
    .get();

  return {
    open: Number(open?.count ?? 0),
    expired: Number(row?.expired ?? 0),
    unlinked: Number(row?.unlinked ?? 0),
  };
}

/** Server-computed deposit chain KPIs across the full matching window. */
export interface TransferDepositMetrics {
  /** Tenders with >= 2 applied deposits (open or settled) or a partial deposit. */
  partialOrMultipleDeposits: number;
  /** Tenders carrying unapplied money (surplus or deposits on dead tenders). */
  excessTenders: number;
  /** Total unapplied money across surplus and dead-tender deposits. */
  unappliedAmount: number;
}

/**
 * Exact deposit KPIs, never capped by the 200-row table limit. The window
 * selects tenders by when their deposits were recorded, not when the sale was
 * made, so money that arrives today for yesterday's sale counts today. A
 * provider verdict settles the tender in full, as in the rows, so it never
 * counts as partial or surplus.
 */
export function transferDepositMetrics(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string | null,
  window?: { from?: string | undefined; to?: string | undefined }
): TransferDepositMetrics {
  const windowed = Boolean(window?.from || window?.to);
  const inWindow = (recordedAt: string | undefined): boolean =>
    !windowed ||
    (recordedAt !== undefined &&
      (!window?.from || recordedAt >= window.from) &&
      (!window?.to || recordedAt <= window.to));
  let windowSaleIds: string[] | null = null;
  if (windowed) {
    const depositConditions = [
      eq(auditLogs.tenantId, tenantId),
      eq(auditLogs.action, DEPOSIT_AUDIT_ACTION),
      eq(auditLogs.resourceType, 'sale'),
    ];
    if (window?.from) depositConditions.push(gte(auditLogs.createdAt, window.from));
    if (window?.to) depositConditions.push(lte(auditLogs.createdAt, window.to));
    windowSaleIds = db
      .selectDistinct({ saleId: auditLogs.resourceId })
      .from(auditLogs)
      .where(and(...depositConditions))
      .all()
      .map(row => row.saleId)
      .filter((saleId): saleId is string => saleId !== null);
    if (windowSaleIds.length === 0) {
      return { partialOrMultipleDeposits: 0, excessTenders: 0, unappliedAmount: 0 };
    }
  }
  const resolvedSiteId = sql<
    string | null
  >`coalesce(${cashSessions.siteId}, ${siteTransferDestinations.siteId})`;

  const tenders = db
    .select({
      id: salePayments.id,
      saleId: salePayments.saleId,
      amount: salePayments.amount,
      confirmationStatus: salePayments.confirmationStatus,
    })
    .from(salePayments)
    .innerJoin(sales, and(eq(sales.id, salePayments.saleId), eq(sales.tenantId, tenantId)))
    .leftJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, tenantId))
    )
    .leftJoin(
      siteTransferDestinations,
      and(
        eq(siteTransferDestinations.id, salePayments.transferDestinationId),
        eq(siteTransferDestinations.tenantId, tenantId)
      )
    )
    .where(
      and(
        eq(salePayments.tenantId, tenantId),
        eq(salePayments.method, 'transfer'),
        notInArray(sales.status, ['voided', 'cancelled']),
        ...(siteId ? [sql`${resolvedSiteId} = ${siteId}`] : []),
        ...(windowSaleIds ? [inArray(salePayments.saleId, windowSaleIds)] : [])
      )
    )
    .all();

  if (tenders.length === 0) {
    return { partialOrMultipleDeposits: 0, excessTenders: 0, unappliedAmount: 0 };
  }

  const deposits = readRecordedDeposits(db, {
    tenantId,
    saleIds: [...new Set(tenders.map(tender => tender.saleId))],
  });
  const appliedByTender = appliedDepositsByTender(deposits);
  const touchedInWindow = new Set(
    deposits.filter(deposit => inWindow(deposit.recordedAt)).map(deposit => deposit.salePaymentId)
  );
  const deadMoneyByTender = new Map<string, number>();
  for (const deposit of deposits) {
    if (deposit.notAppliedReason === null || !inWindow(deposit.recordedAt)) continue;
    deadMoneyByTender.set(
      deposit.salePaymentId,
      roundMoney((deadMoneyByTender.get(deposit.salePaymentId) ?? 0) + deposit.verifiedAmount)
    );
  }

  let partialOrMultipleDeposits = 0;
  let excessTenders = 0;
  let unappliedAmount = 0;

  for (const tender of tenders) {
    if (!touchedInWindow.has(tender.id)) continue;
    if (notAppliedReasonFor(tender.confirmationStatus) !== null) {
      const deadMoney = deadMoneyByTender.get(tender.id) ?? 0;
      if (deadMoney > 0) {
        excessTenders += 1;
        unappliedAmount = roundMoney(unappliedAmount + deadMoney);
      }
      continue;
    }

    if (tender.confirmationStatus === 'provider_confirmed') continue;
    const applied = appliedByTender.get(tender.id);
    if (!applied || applied.length === 0) continue;

    const accumulation = summarizeDeposits(tender.amount, applied);
    const expected = roundMoney(tender.amount);
    if (
      applied.length >= 2 ||
      (accumulation.appliedAmount > 0 && accumulation.appliedAmount < expected)
    ) {
      partialOrMultipleDeposits += 1;
    }
    if (accumulation.surplusAmount > 0) {
      excessTenders += 1;
      unappliedAmount = roundMoney(unappliedAmount + accumulation.surplusAmount);
    }
  }

  return {
    partialOrMultipleDeposits,
    excessTenders,
    unappliedAmount: roundMoney(unappliedAmount),
  };
}
