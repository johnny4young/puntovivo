/**
 * Sync router — local outbox push processing.
 *
 * `sync.push` (tenant): process one batch of pending `sync_outbox` rows with
 * the service the desktop drain also uses. This is local bookkeeping, not
 * delivery to a remote peer.
 *
 * @module trpc/routers/sync/push
 */

import { cashierManagerOrAdminProcedure } from '../../middleware/roles.js';
import { pushSyncInput } from '../../schemas/sync.js';
import { getSyncOverview, processSyncOutbox } from '../../../services/sync/process-outbox.js';

export const syncPushProcedures = {
  /**
   * Process pending sync_outbox rows and mark them as synced
   * locally; this does not deliver to a remote peer.
   */
  push: cashierManagerOrAdminProcedure.input(pushSyncInput).mutation(async ({ ctx, input }) => {
    const result = await processSyncOutbox(ctx.db, ctx.tenantId, { limit: input.limit });
    return { ...result, ...(await getSyncOverview(ctx.db, ctx.tenantId)) };
  }),
};
