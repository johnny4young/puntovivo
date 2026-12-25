/**
 * Authenticated desktop sync summaries and trigger.
 * Domain mutations and outbox payloads are not renderer IPC capabilities.
 * @module main/server-host/desktop-sync
 */
import { getSyncOverview, processSyncOutbox } from '@puntovivo/server';
import type { DesktopSyncStatusResult, DesktopSyncTriggerResult } from './contract.ts';
import type { SyncDatabase } from './desktop-sync-helpers.ts';

const DRAIN_BATCH_SIZE = 500;

export async function getDesktopSyncStatus(
  database: SyncDatabase,
  tenantId: string
): Promise<DesktopSyncStatusResult> {
  const overview = await getSyncOverview(database, tenantId);
  return {
    isOnline: true,
    lastSync: overview.lastSyncAt,
    pendingItems: overview.pendingCount,
    conflicts: overview.conflictsCount,
  };
}

export async function handleDesktopTriggerSync(
  database: SyncDatabase,
  tenantId: string
): Promise<DesktopSyncTriggerResult> {
  // One trigger drains the queue: the renderer stops triggering on its own
  // while any conflict is pending.
  const { success, synced, errors } = await processSyncOutbox(database, tenantId, {
    limit: DRAIN_BATCH_SIZE,
    drain: true,
  });
  return { success, synced, errors, ...(await getDesktopSyncStatus(database, tenantId)) };
}
