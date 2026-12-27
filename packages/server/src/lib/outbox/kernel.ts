/**
 * Outbox kernel factory.
 *
 * `createOutboxKernel(opts)` returns the shared lifecycle helpers
 * every concrete outbox composes — `enqueue`, `claimNext`,
 * `complete`, `fail`, `deadLetter`, `peek`. The factory accepts the
 * Drizzle table for the concrete outbox + the per-outbox status
 * enum + the retry policy; it never assumes a single global table.
 *
 * Why a factory instead of a base class:
 *
 * - Each concrete outbox table has DIFFERENT extra columns
 * (`fiscal_document_id`, `peripheral_id`, etc). A base class would
 * either over-constrain those or force `as any` casts.
 * - Drizzle's column inference works best with concrete table refs;
 * the factory closure captures the ref once at construction time.
 * - The factory pattern lets the test suite spin up an in-memory
 * `testOutboxTable` and exercise every lifecycle without needing
 * one of the five concrete outboxes to ship first.
 *
 * Concurrency:
 *
 * - `claimNext` UPDATEs `(status, claim_token, locked_at)`
 * atomically. `status` is the operator-facing lifecycle;
 * `claim_token` is the worker lock. Two workers calling
 * concurrently will both attempt the UPDATE; SQLite's statement
 * atomicity means exactly one wins.
 * - `nextRetryAt` is consulted in the SELECT predicate; rows whose
 * retry time hasn't arrived stay invisible until then.
 *
 * @module lib/outbox/kernel
 */

import { and, asc, desc, eq, isNull, lte, or } from 'drizzle-orm';
import type { SQLiteColumn, SQLiteTable } from 'drizzle-orm/sqlite-core';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import { createClockStepRealigner } from './clock-step.js';
import type {
  ClaimedOutboxRow,
  NormalizedOutboxError,
  OutboxClaim,
  OutboxMutation,
  OutboxRetryPolicy,
  OutboxRow,
} from './types.js';

/**
 * Drizzle's `insert` / `select` / `update` query builders
 * do not accept a *parametric* `SQLiteTable` (their generics infer
 * from a concrete table literal, not a type parameter), so calling
 * `db.insert(table)` where `table: SQLiteTable` is a generic ref
 * fails to type-check. The three boundary helpers below isolate the
 * single unavoidable cast per operation; every call site stays fully
 * typed on the values / predicates it passes, and the `.run()` /
 * `.get()` / `.all()` results are re-narrowed at the call site.
 */
// eslint-disable-next-line @typescript-eslint/no-explicit-any -- reason: Drizzle insert/select/update builders reject a parametric SQLiteTable; cast isolated to this single alias consumed only by the boundary helpers below.
type AnyBuilder = any;

function insertInto(db: DatabaseInstance, table: SQLiteTable): AnyBuilder {
  return db.insert(table);
}

function selectAll(db: DatabaseInstance): AnyBuilder {
  return db.select();
}

function updateOf(db: DatabaseInstance, table: SQLiteTable): AnyBuilder {
  return db.update(table);
}

/**
 * Columns the kernel expects on every outbox table. Concrete
 * outboxes define MORE columns (their own extras); the kernel only
 * reads / writes the shared subset.
 *
 * The factory uses Drizzle's `.$inferInsert` shape lazily via the
 * passed table — no need to repeat the column types here. We just
 * name the columns the kernel touches so the type system can see
 * the contract.
 */
export interface OutboxBaseColumns {
  id: { name: string };
  tenantId: { name: string };
  status: { name: string };
  payload: { name: string };
  payloadVersion: { name: string };
  attempts: { name: string };
  nextRetryAt: { name: string };
  lastError: { name: string };
  priority: { name: string };
  claimToken: { name: string };
  lockedAt: { name: string };
  createdAt: { name: string };
  updatedAt: { name: string };
}

/**
 * Options the factory takes. `terminalStatuses` is the closed list
 * of states the kernel will not transition out of — once a row hits
 * one of these (e.g. `succeeded` / `dead_letter` / `cancelled`), the
 * kernel refuses further state changes.
 */
export interface OutboxKernelOptions<TStatus extends string> {
  /** The Drizzle table reference for the concrete outbox. */
  table: SQLiteTable & { [K in keyof OutboxBaseColumns]: SQLiteColumn };
  /**
   * Human-readable kind for logs + the `outbox_metadata` row
   * (`'sync'|'fiscal'|'payment'|'webhook'|'hardware'`).
   */
  kind: string;
  /** Status assigned to rows on `enqueue`. */
  initialStatus: TStatus;
  /** Status assigned when a worker claims a row for processing. */
  processingStatus: TStatus;
  /** Status assigned on `complete`. */
  succeededStatus: TStatus;
  /** Status assigned when retry budget remains. */
  retryingStatus: TStatus;
  /** Status assigned when retries exhausted. */
  deadLetterStatus: TStatus;
  /** States the kernel refuses to transition out of. */
  terminalStatuses: readonly TStatus[];
  /** Retry policy consulted on `fail`. */
  retryPolicy: OutboxRetryPolicy;
}

/**
 * Factory return shape. Concrete consumers bind their `<TPayload>`
 * + `<TStatus>` parameters at construction; downstream code is
 * fully typed.
 */
export interface OutboxKernel<TStatus extends string, TPayload> {
  enqueue: (
    db: DatabaseInstance,
    args: { tenantId: string; payload: TPayload; priority?: number; payloadVersion?: number }
  ) => Promise<{ id: string }>;
  /** Re-dates waiting and leased rows written by a clock that has since moved back; `claimNext` runs it. */
  realignAfterClockStep: (db: DatabaseInstance, nowIso?: string) => void;
  claimNext: (
    db: DatabaseInstance,
    args: { tenantId: string; workerId: string; nowIso?: string }
  ) => Promise<ClaimedOutboxRow<TPayload, TStatus> | null>;
  /** Claim one known row if it is still due in `fromStatus`; null when another worker won. */
  claimRow: (
    db: DatabaseInstance,
    args: {
      tenantId: string;
      workerId: string;
      rowId: string;
      fromStatus: TStatus;
      nowIso?: string | undefined;
    }
  ) => ClaimedOutboxRow<TPayload, TStatus> | null;
  /** Fence intermediate local effects without releasing the lease. */
  mutateIfOwned: (db: DatabaseInstance, claim: OutboxClaim, mutate: OutboxMutation) => boolean;
  complete: (db: DatabaseInstance, args: OutboxClaim) => boolean;
  /** Transition a leased row to a non-terminal deferred state without consuming retry budget. */
  defer: (
    db: DatabaseInstance,
    args: OutboxClaim & {
      status: TStatus;
      nextRetryAt: string | null;
      error?: NormalizedOutboxError | null | undefined;
      nowIso?: string | undefined;
    }
  ) => boolean;
  fail: (
    db: DatabaseInstance,
    args: OutboxClaim & { error: NormalizedOutboxError; nowIso?: string }
  ) => { applied: true; nextRetryAt: string | null; status: TStatus } | { applied: false };
  deadLetter: (db: DatabaseInstance, args: OutboxClaim) => boolean;
  peek: (
    db: DatabaseInstance,
    args: { tenantId: string; limit?: number }
  ) => Promise<OutboxRow<TPayload, TStatus>[]>;
}

export function createOutboxKernel<TStatus extends string, TPayload>(
  opts: OutboxKernelOptions<TStatus>
): OutboxKernel<TStatus, TPayload> {
  const { table } = opts;
  if (opts.terminalStatuses.includes(opts.processingStatus)) {
    throw new Error('Outbox processing status cannot be terminal');
  }

  const realignAfterClockStep = createClockStepRealigner(table);

  function owned(claim: OutboxClaim) {
    return and(
      eq(table.id, claim.id),
      eq(table.tenantId, claim.tenantId),
      eq(table.claimToken, claim.claimToken),
      eq(table.status, opts.processingStatus)
    );
  }

  function rowToProjection(raw: Record<string, unknown>): OutboxRow<TPayload, TStatus> {
    return {
      id: raw.id as string,
      tenantId: raw.tenantId as string,
      status: raw.status as TStatus,
      payload: (raw.payload ?? null) as TPayload,
      payloadVersion: (raw.payloadVersion as number | null) ?? 1,
      attempts: (raw.attempts as number | null) ?? 0,
      nextRetryAt: (raw.nextRetryAt as string | null) ?? null,
      lastError: (raw.lastError as NormalizedOutboxError | null) ?? null,
      priority: (raw.priority as number | null) ?? 0,
      claimToken: (raw.claimToken as string | null) ?? null,
      lockedAt: (raw.lockedAt as string | null) ?? null,
      createdAt: raw.createdAt as string,
      updatedAt: raw.updatedAt as string,
    };
  }

  const claimRow: OutboxKernel<TStatus, TPayload>['claimRow'] = (db, args) => {
    const nowIso = args.nowIso ?? new Date().toISOString();
    const claimToken = `${args.workerId}:${nanoid(8)}`;
    // The conditional UPDATE is the atomic guard: a row another worker took no longer matches.
    const updated = updateOf(db, table)
      .set({
        status: opts.processingStatus,
        claimToken,
        lockedAt: nowIso,
        nextRetryAt: null,
        updatedAt: nowIso,
      })
      .where(
        and(
          eq(table.id, args.rowId),
          eq(table.tenantId, args.tenantId),
          eq(table.status, args.fromStatus as unknown as string),
          isNull(table.claimToken),
          or(isNull(table.nextRetryAt), lte(table.nextRetryAt, nowIso))
        )
      )
      .run() as { changes: number };
    if (updated.changes === 0) return null;
    const claimed = selectAll(db).from(table).where(eq(table.id, args.rowId)).get() as Record<
      string,
      unknown
    >;
    return { ...rowToProjection(claimed), claimToken };
  };

  return {
    async enqueue(db, args) {
      const id = nanoid();
      const nowIso = new Date().toISOString();
      await insertInto(db, table)
        .values({
          id,
          tenantId: args.tenantId,
          status: opts.initialStatus,
          payload: args.payload as unknown,
          payloadVersion: args.payloadVersion ?? 1,
          attempts: 0,
          nextRetryAt: null,
          lastError: null,
          priority: args.priority ?? 0,
          claimToken: null,
          lockedAt: null,
          createdAt: nowIso,
          updatedAt: nowIso,
        })
        .run();
      return { id };
    },

    async claimNext(db, args) {
      const nowIso = args.nowIso ?? new Date().toISOString();
      realignAfterClockStep(db, nowIso);
      let candidate = (await selectAll(db)
        .from(table)
        .where(
          and(
            eq(table.tenantId, args.tenantId),
            eq(table.status, opts.initialStatus as unknown as string),
            isNull(table.claimToken),
            or(isNull(table.nextRetryAt), lte(table.nextRetryAt, nowIso))
          )
        )
        .orderBy(desc(table.priority), asc(table.createdAt))
        .limit(1)
        .get()) as Record<string, unknown> | undefined;

      if (!candidate) {
        // Also consider rows in `retrying` whose nextRetryAt is due.
        candidate = (await selectAll(db)
          .from(table)
          .where(
            and(
              eq(table.tenantId, args.tenantId),
              eq(table.status, opts.retryingStatus as unknown as string),
              isNull(table.claimToken),
              or(isNull(table.nextRetryAt), lte(table.nextRetryAt, nowIso))
            )
          )
          .orderBy(desc(table.priority), asc(table.createdAt))
          .limit(1)
          .get()) as Record<string, unknown> | undefined;
      }

      if (!candidate) return null;

      return claimRow(db, {
        ...args,
        nowIso,
        rowId: candidate.id as string,
        fromStatus: candidate.status as TStatus,
      });
    },

    claimRow,

    realignAfterClockStep,

    mutateIfOwned(db, claim, mutate) {
      // The immediate write lock covers both the ownership check and all local
      // effects. No network work or await may escape into this transaction.
      return db.transaction(
        tx => {
          const row = selectAll(tx).from(table).where(owned(claim)).get();
          if (!row) return false;
          mutate(tx);
          return true;
        },
        { behavior: 'immediate' }
      );
    },

    complete(db, args) {
      const result = updateOf(db, table)
        .set({
          status: opts.succeededStatus,
          claimToken: null,
          lockedAt: null,
          nextRetryAt: null,
          updatedAt: new Date().toISOString(),
        })
        .where(owned(args))
        .run() as { changes: number };
      return result.changes === 1;
    },

    defer(db, args) {
      if (opts.terminalStatuses.includes(args.status) || args.status === opts.processingStatus) {
        throw new Error(`Cannot defer outbox row to status '${args.status}'`);
      }
      const nowIso = args.nowIso ?? new Date().toISOString();
      const result = updateOf(db, table)
        .set({
          status: args.status,
          claimToken: null,
          lockedAt: null,
          nextRetryAt: args.nextRetryAt,
          lastError: args.error ?? null,
          updatedAt: nowIso,
        })
        .where(owned(args))
        .run() as { changes: number };
      return result.changes === 1;
    },

    fail(db, args) {
      return db.transaction(
        tx => {
          const row = selectAll(tx).from(table).where(owned(args)).get() as
            | Record<string, unknown>
            | undefined;
          if (!row) return { applied: false as const };
          const nowIso = args.nowIso ?? new Date().toISOString();
          const attempts = (row.attempts as number | null) ?? 0;
          const nextAttempts = attempts + 1;
          const delayMs = args.error.recoverable ? opts.retryPolicy.nextDelayMs(attempts) : null;
          const exhausted = delayMs === null || nextAttempts >= opts.retryPolicy.maxAttempts;
          const status = exhausted ? opts.deadLetterStatus : opts.retryingStatus;
          const nextRetryAt = exhausted
            ? null
            : new Date(Date.parse(nowIso) + delayMs).toISOString();
          const result = updateOf(tx, table)
            .set({
              status,
              attempts: nextAttempts,
              lastError: args.error,
              claimToken: null,
              lockedAt: null,
              nextRetryAt,
              updatedAt: nowIso,
            })
            .where(owned(args))
            .run() as { changes: number };
          return result.changes === 1
            ? { applied: true as const, nextRetryAt, status }
            : { applied: false as const };
        },
        { behavior: 'immediate' }
      );
    },

    deadLetter(db, args) {
      const result = updateOf(db, table)
        .set({
          status: opts.deadLetterStatus,
          claimToken: null,
          lockedAt: null,
          nextRetryAt: null,
          updatedAt: new Date().toISOString(),
        })
        .where(owned(args))
        .run() as { changes: number };
      return result.changes === 1;
    },

    async peek(db, args) {
      const limit = args.limit ?? 10;
      const rows = (await selectAll(db)
        .from(table)
        .where(eq(table.tenantId, args.tenantId))
        .orderBy(desc(table.priority), asc(table.createdAt))
        .limit(limit)
        .all()) as Record<string, unknown>[];
      return rows.map(rowToProjection);
    },
  };
}
