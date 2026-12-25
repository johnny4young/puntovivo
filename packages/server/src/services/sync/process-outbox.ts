/**
 * Local processing of the sync outbox, shared by `sync.push` and the desktop
 * drain. This is local bookkeeping, not delivery to a remote peer.
 *
 * @module services/sync/process-outbox
 */

import { setImmediate as yieldToEventLoop } from 'node:timers/promises';
import { and, asc, desc, eq, inArray, notInArray, sql, type SQL } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import { appSettings, syncConflicts, syncOutbox } from '../../db/schema.js';
import { SYNC_ENTITY_TYPES, resolveSyncTransportPolicy } from './contract.js';
import { resolveSyncOutboxStatus } from './enqueue.js';
import { findEntity, getSyncEntityConfiguration, markEntityAsSynced } from './entities.js';

const LAST_SYNC_KEY_PREFIX = 'sync_last_sync:';

/**
 * Statuses that count as "still pending" — local processing has not yet
 * reached a final state. These counts do not establish remote delivery.
 * `processSyncOutbox` never writes `submitting` (it settles each row inside one
 * IMMEDIATE transaction); the status is still counted as pending so any
 * legacy or kernel-claimed row keeps blocking closeout flows.
 */
export const PENDING_STATUSES = ['queued', 'submitting', 'retrying'] as const;

/** Finished rows kept as history until retention removes them; no longer pending intent. */
export const SETTLED_STATUSES = ['synced', 'local_only'] as const;

const SETTLE_BATCH_SIZE = 500;
const ROWS_PER_TURN = 25;
/** Below the 90 s the desktop host waits for accepted calls before it closes the server. */
const DRAIN_BUDGET_MS = 30_000;

const localOnlyTypes = SYNC_ENTITY_TYPES.filter(
  type => resolveSyncTransportPolicy(type) === 'local_only'
);
const transportableTypes = SYNC_ENTITY_TYPES.filter(
  type => resolveSyncTransportPolicy(type) === 'outbound' && getSyncEntityConfiguration(type)
);

export function getLastSyncKey(tenantId: string) {
  return `${LAST_SYNC_KEY_PREFIX}${tenantId}`;
}

async function getLastSyncAt(db: DatabaseInstance, tenantId: string) {
  const row = await db
    .select({ value: appSettings.value })
    .from(appSettings)
    .where(eq(appSettings.key, getLastSyncKey(tenantId)))
    .get();

  return typeof row?.value === 'string' ? row.value : null;
}

export function saveLastSyncAt(db: DatabaseInstance, tenantId: string, value: string) {
  const key = getLastSyncKey(tenantId);
  const existing = db
    .select({ key: appSettings.key, value: appSettings.value })
    .from(appSettings)
    .where(eq(appSettings.key, key))
    .get();

  if (existing) {
    // All writers supply canonical UTC ISO timestamps. Preserve the later
    // committed marker if the wall clock moves backward between pushes.
    const nextValue =
      typeof existing.value === 'string' && existing.value > value ? existing.value : value;
    db.update(appSettings)
      .set({
        value: nextValue,
        updatedAt: nextValue,
      })
      .where(eq(appSettings.key, key))
      .run();
    return;
  }

  db.insert(appSettings).values({ key, value, updatedAt: value }).run();
}

export async function getSyncOverview(db: DatabaseInstance, tenantId: string) {
  const pendingFilter = and(
    eq(syncOutbox.tenantId, tenantId),
    inArray(syncOutbox.status, [...PENDING_STATUSES])
  );

  const [
    pendingCountRow,
    retryingCountRow,
    failedCountRow,
    oldestPendingRow,
    conflictCountRow,
    lastSyncAt,
  ] = await Promise.all([
    db
      .select({ count: sql<number>`count(*)` })
      .from(syncOutbox)
      .where(pendingFilter)
      .get(),
    db
      .select({ count: sql<number>`count(*)` })
      .from(syncOutbox)
      .where(and(eq(syncOutbox.tenantId, tenantId), eq(syncOutbox.status, 'retrying')))
      .get(),
    db
      .select({ count: sql<number>`count(*)` })
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, tenantId),
          inArray(syncOutbox.status, ['retrying', 'dead_letter']),
          sql`${syncOutbox.lastError} is not null`
        )
      )
      .get(),
    db
      .select({ createdAt: sql<string | null>`min(${syncOutbox.createdAt})` })
      .from(syncOutbox)
      .where(pendingFilter)
      .get(),
    db
      .select({ count: sql<number>`count(*)` })
      .from(syncConflicts)
      .where(and(eq(syncConflicts.tenantId, tenantId), eq(syncConflicts.status, 'pending')))
      .get(),
    getLastSyncAt(db, tenantId),
  ]);

  const pendingCount = pendingCountRow?.count ?? 0;
  const retryingCount = retryingCountRow?.count ?? 0;
  const failedCount = failedCountRow?.count ?? 0;
  const conflictsCount = conflictCountRow?.count ?? 0;
  const oldestPendingAt = oldestPendingRow?.createdAt ?? null;

  return {
    pendingCount,
    retryingCount,
    failedCount,
    conflictsCount,
    externalSyncEnabled: true,
    lastSyncAt,
    oldestPendingAt,
    status: conflictsCount > 0 ? 'conflict' : pendingCount > 0 ? 'pending' : 'synced',
  } as const;
}

function hasPendingConflict(
  db: DatabaseInstance,
  tenantId: string,
  entityType: string,
  entityId: string
) {
  const conflict = db
    .select({ id: syncConflicts.id })
    .from(syncConflicts)
    .where(
      and(
        eq(syncConflicts.tenantId, tenantId),
        eq(syncConflicts.entityType, entityType),
        eq(syncConflicts.entityId, entityId),
        eq(syncConflicts.status, 'pending')
      )
    )
    .get();

  return conflict?.id ?? null;
}

function ensureSyncConflict(
  db: DatabaseInstance,
  {
    tenantId,
    entityType,
    entityId,
    localData,
    remoteData,
  }: {
    tenantId: string;
    entityType: string;
    entityId: string;
    localData: Record<string, unknown>;
    remoteData: Record<string, unknown>;
  }
) {
  const existingConflictId = hasPendingConflict(db, tenantId, entityType, entityId);
  if (existingConflictId) {
    return existingConflictId;
  }

  const conflictId = nanoid();
  db.insert(syncConflicts)
    .values({
      id: conflictId,
      tenantId,
      entityType,
      entityId,
      localData,
      remoteData,
      status: 'pending',
      createdAt: new Date().toISOString(),
    })
    .run();

  return conflictId;
}

/**
 * Mark a `sync_outbox` row as failed: bump attempts, capture the
 * normalized error, transition to `retrying`. Used by `sync.push`
 * when a row hits a recoverable obstacle.
 */
function markOutboxFailure(
  db: DatabaseInstance,
  tenantId: string,
  outboxId: string,
  message: string,
  now: string = new Date().toISOString()
) {
  db.update(syncOutbox)
    .set({
      status: 'retrying',
      attempts: sql`${syncOutbox.attempts} + 1`,
      lastError: { kind: 'UNKNOWN', message },
      updatedAt: now,
    })
    .where(and(eq(syncOutbox.id, outboxId), eq(syncOutbox.tenantId, tenantId)))
    .run();
}

function processableRows(tenantId: string, types: SQL) {
  return and(
    eq(syncOutbox.tenantId, tenantId),
    inArray(syncOutbox.status, ['queued', 'retrying']),
    types
  );
}

/** Settle one bounded batch of rows whose type can never be transported. */
function settleUntransportableRows(db: DatabaseInstance, tenantId: string) {
  // Retention purges `local_only` rows by `updated_at`, so both updates renew it.
  const now = new Date().toISOString();
  const batchOf = (types: SQL) =>
    inArray(
      syncOutbox.id,
      db
        .select({ id: syncOutbox.id })
        .from(syncOutbox)
        .where(processableRows(tenantId, types))
        .limit(SETTLE_BATCH_SIZE)
    );

  const localOnly = db
    .update(syncOutbox)
    .set({ status: 'local_only', lastError: null, updatedAt: now })
    .where(batchOf(inArray(syncOutbox.entityType, localOnlyTypes)))
    .run();
  const unsupported = db
    .update(syncOutbox)
    .set({
      status: 'dead_letter',
      attempts: sql`${syncOutbox.attempts} + 1`,
      lastError: sql`json_object('kind', 'UNSUPPORTED_ENTITY', 'message', 'Unsupported sync entity type: ' || ${syncOutbox.entityType})`,
      updatedAt: now,
    })
    .where(batchOf(notInArray(syncOutbox.entityType, [...localOnlyTypes, ...transportableTypes])))
    .returning({ entityType: syncOutbox.entityType })
    .all();

  return {
    unsupportedTypes: unsupported.map(row => row.entityType),
    hasMore: Math.max(localOnly.changes, unsupported.length) === SETTLE_BATCH_SIZE,
  };
}

/** Rows held by a pending conflict sort last, so they never starve the healthy ones. */
async function selectBatch(db: DatabaseInstance, tenantId: string, limit: number) {
  // Concatenated on purpose: `sync_conflicts` has no entity index, and the
  // row-value form of this IN gets slower with every pending conflict.
  const blocked = sql<number>`(${syncOutbox.entityType} || ':' || ${syncOutbox.entityId}) in (
    select ${syncConflicts.entityType} || ':' || ${syncConflicts.entityId}
    from ${syncConflicts}
    where ${syncConflicts.tenantId} = ${tenantId} and ${syncConflicts.status} = 'pending'
  )`.as('blocked');
  return db
    .select({ id: syncOutbox.id, attempts: syncOutbox.attempts, blocked })
    .from(syncOutbox)
    .where(processableRows(tenantId, inArray(syncOutbox.entityType, transportableTypes)))
    .orderBy(asc(blocked), desc(syncOutbox.priority), syncOutbox.createdAt)
    .limit(limit)
    .all();
}

function processRow(
  db: DatabaseInstance,
  tenantId: string,
  { id, attempts }: { id: string; attempts: number }
) {
  const row = and(eq(syncOutbox.id, id), eq(syncOutbox.tenantId, tenantId));
  // Processing is local SQLite work. An IMMEDIATE writer transaction lets us
  // recheck the selected row and commit every resulting effect atomically,
  // without introducing a durable `submitting` claim that needs crash replay.
  return db.transaction(
    () => {
      const current = db
        .select({
          status: syncOutbox.status,
          attempts: syncOutbox.attempts,
          entityType: syncOutbox.entityType,
          entityId: syncOutbox.entityId,
          operation: syncOutbox.operation,
          payload: syncOutbox.payload,
        })
        .from(syncOutbox)
        .where(row)
        .get();
      if (!current || (current.status !== 'queued' && current.status !== 'retrying')) {
        return { kind: 'skipped' } as const;
      }
      // A concurrent run failed it after this batch was selected.
      if (current.attempts > attempts) return { kind: 'skipped' } as const;
      const config = getSyncEntityConfiguration(current.entityType);
      if (!config) return { kind: 'skipped' } as const;
      const { entityType, entityId } = current;
      const now = new Date().toISOString();

      const existingConflictId = hasPendingConflict(db, tenantId, entityType, entityId);
      if (existingConflictId) {
        const message = `Pending conflict blocks ${entityType}:${entityId}`;
        markOutboxFailure(db, tenantId, id, message, now);
        return { kind: 'failure', message, conflictId: existingConflictId } as const;
      }

      if (current.operation !== 'delete' && !findEntity(db, config, tenantId, entityId)) {
        const message = `Unable to sync ${entityType}:${entityId} because the local record is missing`;
        const conflictId = ensureSyncConflict(db, {
          tenantId,
          entityType,
          entityId,
          localData: (current.payload ?? {}) as Record<string, unknown>,
          remoteData: {},
        });
        markOutboxFailure(db, tenantId, id, message, now);
        return { kind: 'failure', message, conflictId } as const;
      }

      // The row may predate its product's pharmacy profile. Asked after the
      // lookup: a lot that no longer exists must open a conflict, not hide here.
      if (resolveSyncOutboxStatus(db, tenantId, entityType, entityId) === 'local_only') {
        db.update(syncOutbox)
          .set({ status: 'local_only', lastError: null, updatedAt: now })
          .where(row)
          .run();
        return { kind: 'held' } as const;
      }

      if (current.operation !== 'delete') {
        // Raw entity helpers use the root SQLite handle, which shares this
        // connection's active writer transaction (see sync.resolve).
        markEntityAsSynced(db, config, tenantId, entityId, now);
      }
      db.update(syncOutbox)
        .set({ status: 'synced', lastError: null, updatedAt: now })
        .where(row)
        .run();
      saveLastSyncAt(db, tenantId, now);
      return { kind: 'processed' } as const;
    },
    { behavior: 'immediate' }
  );
}

export interface ProcessSyncOutboxOptions {
  /** Rows selected per batch. */
  limit: number;
  /**
   * Keep taking batches until no healthy row is left, skipping rows already held
   * by a conflict. Otherwise one batch runs and reports the held rows it reaches.
   */
  drain?: boolean;
  /** Time after which a drain takes no further batch; the rest stays pending. */
  budgetMs?: number;
}

/**
 * Process a tenant's pending rows: mark them synced, retain them locally, open
 * a conflict when the local record is missing, or dead-letter an unsupported type.
 *
 * `errors` covers rows that stay pending; dead-lettered ones are finished and go
 * in `deadLettered`. `hasMore` means healthy rows are left: every pass settles or
 * blocks what it takes, so a caller may repeat until it is false.
 */
export async function processSyncOutbox(
  db: DatabaseInstance,
  tenantId: string,
  { limit, drain = false, budgetMs = DRAIN_BUDGET_MS }: ProcessSyncOutboxOptions
) {
  const deadline = performance.now() + budgetMs;
  const mayContinue = () => drain && performance.now() < deadline;
  const processedIds: string[] = [];
  const conflictIds: string[] = [];
  const unsupportedTypes = new Set<string>();
  const errors: string[] = [];
  let unsettledTypes: boolean;

  for (;;) {
    const settled = settleUntransportableRows(db, tenantId);
    for (const type of settled.unsupportedTypes) unsupportedTypes.add(type);
    unsettledTypes = drain && settled.hasMore;
    if (!settled.hasMore || !mayContinue()) break;
    await yieldToEventLoop();
  }

  let attempted = 0;
  let hasMore: boolean;
  do {
    const batch = await selectBatch(db, tenantId, limit);
    hasMore = batch.length === limit;
    for (const { id, attempts, blocked } of batch) {
      // Blocked rows sort last, so reaching one means no healthy row is left.
      if (blocked) {
        hasMore = false;
        // An earlier batch or pass may have just failed them; do not attempt them twice.
        if (drain) break;
      }
      attempted += 1;

      const outcome = processRow(db, tenantId, { id, attempts });
      if (outcome.kind === 'processed') {
        processedIds.push(id);
      } else if (outcome.kind === 'failure') {
        errors.push(outcome.message);
        conflictIds.push(outcome.conflictId);
      }
      // better-sqlite3 is synchronous: only a macrotask lets requests in.
      if (attempted % ROWS_PER_TURN === 0) await yieldToEventLoop();
    }
    if (hasMore) await yieldToEventLoop();
  } while (hasMore && mayContinue());

  return {
    success: errors.length === 0,
    synced: processedIds.length,
    processedIds,
    conflictIds,
    errors,
    deadLettered: [...unsupportedTypes].map(type => `Unsupported sync entity type: ${type}`),
    hasMore: hasMore || unsettledTypes,
  };
}
