/** manager/admin comprehensive day-close report namespace. */

import { tryBroadcastCompanionInvalidation } from '../../../services/companion/invalidation.js';
import { dispatchOwnerPush } from '../../../services/push/notify.js';
import { computeComprehensiveDayCloseReport } from '../../../services/reports/comprehensive-day-close.js';
import { computeDayCloseChecklist } from '../../../services/reports/day-close-checklist.js';
import {
  getDayCloseSignoff,
  getDayCloseSignoffMetadata,
  signDayClose,
} from '../../../services/reports/day-close-signoff.js';
import { router } from '../../init.js';
import { asCriticalCommandContext } from '../../middleware/commandEnvelope.js';
import { criticalCommandManagerOrAdminProcedure } from '../../middleware/criticalCommand.js';
import { managerOrAdminProcedure } from '../../middleware/roles.js';
import { assertNotPairedDeviceForTenantWideAction } from '../../middleware/tenantSite.js';
import {
  comprehensiveDayCloseReportOutput,
  dayCloseChecklistOutput,
  dayClosePreviewInput,
  dayCloseSignOffInput,
  dayCloseSignoffMetadataOutput,
  dayCloseSignoffOutput,
} from '../../schemas/reports.js';

export const dayCloseReportsRouter = router({
  preview: managerOrAdminProcedure
    .input(dayClosePreviewInput)
    .output(comprehensiveDayCloseReportOutput)
    .query(({ ctx, input }) => {
      assertNotPairedDeviceForTenantWideAction(ctx);
      return computeComprehensiveDayCloseReport(ctx.db, {
        tenantId: ctx.tenantId,
        date: input.date,
      });
    }),
  /** Registers and parked sales behind the guided close, row by row. */
  checklist: managerOrAdminProcedure
    .input(dayClosePreviewInput)
    .output(dayCloseChecklistOutput)
    .query(({ ctx, input }) => {
      assertNotPairedDeviceForTenantWideAction(ctx);
      return computeDayCloseChecklist(ctx.db, { tenantId: ctx.tenantId, date: input.date });
    }),
  signoff: managerOrAdminProcedure
    .input(dayClosePreviewInput)
    .output(dayCloseSignoffOutput.nullable())
    .query(({ ctx, input }) => {
      assertNotPairedDeviceForTenantWideAction(ctx);
      return getDayCloseSignoff(ctx.db, ctx.tenantId, input.date);
    }),
  /**
   * Same evidence, same hash verification, without the report snapshot.
   * The companion asks only whether the day is signed and by whom, and a
   * phone on a weak connection should not pull the payments, cash and
   * fiscal blocks to render one line.
   */
  signoffMetadata: managerOrAdminProcedure
    .input(dayClosePreviewInput)
    .output(dayCloseSignoffMetadataOutput.nullable())
    .query(({ ctx, input }) => {
      assertNotPairedDeviceForTenantWideAction(ctx);
      return getDayCloseSignoffMetadata(ctx.db, ctx.tenantId, input.date);
    }),
  signOff: criticalCommandManagerOrAdminProcedure
    .input(dayCloseSignOffInput)
    .output(dayCloseSignoffMetadataOutput)
    .mutation(async ({ ctx, input }) => {
      assertNotPairedDeviceForTenantWideAction(ctx);
      const criticalCtx = asCriticalCommandContext(ctx);
      const signed = await signDayClose(criticalCtx.db, {
        tenantId: criticalCtx.tenantId,
        actorId: criticalCtx.user.id,
        date: input.date,
        operationId: criticalCtx.envelope.operationId,
        signature: input.signature,
      });
      tryBroadcastCompanionInvalidation({
        sse: criticalCtx.req?.server?.sse,
        tenantId: criticalCtx.tenantId,
        scope: 'day_close',
        log: criticalCtx.req?.server?.log,
      });
      dispatchOwnerPush(criticalCtx.db, {
        kind: 'day_sealed',
        tenantId: criticalCtx.tenantId,
        actorId: criticalCtx.user.id,
        date: input.date,
      });
      return signed;
    }),
});

export type DayCloseReportsRouter = typeof dayCloseReportsRouter;
