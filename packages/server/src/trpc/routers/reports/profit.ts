/**
 * Profit / margin reports sub-router (`reports.profit.*`).
 *
 * Read-only gross-margin surface for Profitability and Day Close. COGS is
 * sourced from the per-lot ledger (`sale_item_lots`) for lot-tracked lines and
 * the `cost_at_sale` snapshot otherwise — see
 * `services/reports/profit-margin.ts` for the correctness invariants.
 *
 * Admin-only by default: managers are rejected unless the tenant explicitly
 * opts in via `cashClose.allowManagersProfitInDayClose`.
 *
 * @module trpc/routers/reports/profit
 */

import { throwServerError } from '../../../lib/errorCodes.js';
import { router } from '../../init.js';
import { managerOrAdminProcedure } from '../../middleware/roles.js';
import { resolveReportScopedSiteId } from '../../middleware/tenantSite.js';
import { profitMarginInput } from '../../schemas/reports.js';
import { resolveCashCloseSettings } from '../../../services/cash-close-settings.js';
import { resolveUtcDayWindow } from '../../../services/reports/day-window.js';
import { computeProfitMarginReportChunked } from '../../../services/reports/profit-margin.js';
import { resolveTenantLocale } from '../../../services/tenant-locale.js';

export const profitReportsRouter = router({
  /**
   * Realized gross & net margin over a date range: summary (revenue / COGS /
   * gross profit / commissions / net profit / margins), per-product breakdown,
   * per-payment-method breakdown, and per-channel breakdown (e.g. Nequi vs bank).
   */
  margin: managerOrAdminProcedure.input(profitMarginInput).query(async ({ ctx, input }) => {
    if (ctx.user?.role !== 'admin') {
      const cashCloseSettings = await resolveCashCloseSettings(ctx.db, ctx.tenantId);
      if (!cashCloseSettings.allowManagersProfitInDayClose) {
        throwServerError({
          trpcCode: 'FORBIDDEN',
          errorCode: 'PROFIT_REPORT_FORBIDDEN',
          message: 'Profitability report is restricted to admins by default',
        });
      }
    }
    const scopedSiteId = await resolveReportScopedSiteId(ctx, input.siteId);
    const filterFields = {
      ...(scopedSiteId ? { siteId: scopedSiteId } : {}),
      ...(input.paymentMethod ? { paymentMethod: input.paymentMethod } : {}),
    };
    // Clamp live/future upper bounds to request start so mid-query writes across
    // monthly chunk yields cannot half-enter later slices.
    const requestStartIso = new Date().toISOString();
    if (input.fromDay && input.toDay) {
      const locale = await resolveTenantLocale(ctx.db, ctx.tenantId);
      const { startIso } = resolveUtcDayWindow(input.fromDay, locale.timezone);
      const { endExclusiveIso } = resolveUtcDayWindow(input.toDay, locale.timezone);
      const clampedTo =
        startIso <= requestStartIso && endExclusiveIso > requestStartIso
          ? requestStartIso
          : endExclusiveIso;
      return computeProfitMarginReportChunked(ctx.db, {
        tenantId: ctx.tenantId,
        fromDate: startIso,
        toDate: clampedTo,
        toDateExclusive: clampedTo === endExclusiveIso,
        limit: input.limit,
        ...filterFields,
      });
    }
    const fromIso = new Date(input.fromDate!).toISOString();
    const rawToIso = new Date(input.toDate!).toISOString();
    const toIso =
      fromIso <= requestStartIso && rawToIso > requestStartIso ? requestStartIso : rawToIso;
    return computeProfitMarginReportChunked(ctx.db, {
      tenantId: ctx.tenantId,
      // Stored timestamps are UTC ISO text, so offsets must be normalized before comparing.
      fromDate: fromIso,
      toDate: toIso,
      limit: input.limit,
      ...filterFields,
    });
  }),
});

export type ProfitReportsRouter = typeof profitReportsRouter;
