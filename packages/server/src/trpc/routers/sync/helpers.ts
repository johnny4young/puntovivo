import { canUseScopedOperatorSyncPayload } from '../../../services/sync/operator-policy.js';
import { throwServerError, ServerErrorWithCode } from '../../../lib/errorCodes.js';
import { TRPCError } from '@trpc/server';
import { syncConflictResolutionAvailability } from '../../../services/sync/contract.js';
/**
 * Sync router shared helpers.
 *
 * Leaf module: conflict availability for the operator screens, plus the
 * shared entity and overview helpers of `services/sync`. Imported by the
 * per-concern record modules (status / queue / conflicts); never imports them
 * back.
 *
 * @module trpc/routers/sync/helpers
 */

import type Database from 'better-sqlite3';
import type { DatabaseInstance } from '../../../db/index.js';
import { findEntity, getSyncEntityConfiguration } from '../../../services/sync/entities.js';
import {
  getSyncOverview,
  PENDING_STATUSES,
  SETTLED_STATUSES,
} from '../../../services/sync/process-outbox.js';

export {
  findEntity,
  getSyncEntityConfiguration,
  getSyncOverview,
  PENDING_STATUSES,
  SETTLED_STATUSES,
};
export { markEntityAsSynced, syncEntityConfig } from '../../../services/sync/entities.js';
export { getLastSyncKey, saveLastSyncAt } from '../../../services/sync/process-outbox.js';

function getSqliteClient(db: DatabaseInstance) {
  return (db as DatabaseInstance & { $client: Database.Database }).$client;
}

export function getConflictLocalRecordExists(
  db: DatabaseInstance,
  tenantId: string,
  conflict: { entityType: string; entityId: string }
) {
  const config = getSyncEntityConfiguration(conflict.entityType);

  if (!config) {
    return null;
  }

  return Boolean(findEntity(db, config, tenantId, conflict.entityId));
}

/**
 * Stream original queued snapshots under the caller's writer transaction without materializing the queue.
 * Settled rows are history, not intent a resolution could discard, so they are left out.
 */
export function* iterateSyncEntityPayloads(
  db: DatabaseInstance,
  tenantId: string,
  entityType: string,
  entityId: string
): Generator<Record<string, unknown>> {
  const rows = getSqliteClient(db)
    .prepare(
      `SELECT payload FROM sync_outbox WHERE tenant_id = ? AND entity_type = ? AND entity_id = ?
       AND status NOT IN (${SETTLED_STATUSES.map(() => '?').join(', ')})`
    )
    .iterate(tenantId, entityType, entityId, ...SETTLED_STATUSES);
  for (const raw of rows) {
    let value: unknown;
    try {
      value = JSON.parse((raw as { payload: string }).payload);
    } catch {
      value = null;
    }
    if (!value || typeof value !== 'object' || Array.isArray(value)) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SYNC_REMOTE_APPLY_BLOCKED',
        message: 'Queued evidence cannot be safely reconciled',
      });
    }
    yield value as Record<string, unknown>;
  }
}

/** Mirror the write-side refusal to discard newer value-bearing intent behind an older conflict. */
export function getConflictResolutionAvailability(
  db: DatabaseInstance,
  tenantId: string,
  conflict: {
    entityId: string;
    entityType: string;
    localData?: Record<string, unknown> | null;
    remoteData?: Record<string, unknown> | null;
  },
  localRecordExists: boolean | null
) {
  const base = syncConflictResolutionAvailability(conflict, localRecordExists);
  const scope = { tenantId, entityType: conflict.entityType, entityId: conflict.entityId };
  const localSafe = canUseScopedOperatorSyncPayload({ ...scope, data: conflict.localData });
  const remoteSafe =
    localSafe && canUseScopedOperatorSyncPayload({ ...scope, data: conflict.remoteData });
  const available = {
    local: base.local && localSafe,
    remote: base.remote && remoteSafe,
    merged: base.merged && remoteSafe,
  };
  if (!available.local && !available.remote && !available.merged) return available;
  try {
    for (const payload of iterateSyncEntityPayloads(
      db,
      tenantId,
      conflict.entityType,
      conflict.entityId
    )) {
      if (!canUseScopedOperatorSyncPayload({ ...scope, data: payload })) {
        return { local: false, remote: false, merged: false };
      }
    }
  } catch (error) {
    if (
      !(error instanceof TRPCError) ||
      !(error.cause instanceof ServerErrorWithCode) ||
      error.cause.errorCode !== 'SYNC_REMOTE_APPLY_BLOCKED'
    )
      throw error;
    return { local: false, remote: false, merged: false };
  }
  return available;
}
