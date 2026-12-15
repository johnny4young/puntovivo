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
import {
  computeProfitMarginReportChunked,
  type ProfitMarginReportInput,
} from '../../../services/reports/profit-margin.js';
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
    let window: Pick<ProfitMarginReportInput, 'fromDate' | 'toDate' | 'toDateExclusive'>;
    if (input.fromDay && input.toDay) {
      const locale = await resolveTenantLocale(ctx.db, ctx.tenantId);
      window = {
        fromDate: resolveUtcDayWindow(input.fromDay, locale.timezone).startIso,
        toDate: resolveUtcDayWindow(input.toDay, locale.timezone).endExclusiveIso,
        toDateExclusive: true,
      };
    } else {
      // Stored timestamps are UTC ISO text, so offsets must be normalized before comparing.
      window = {
        fromDate: new Date(input.fromDate!).toISOString(),
        toDate: new Date(input.toDate!).toISOString(),
      };
    }
    // The report yields between reads, so it reports the state at this instant:
    // later sales and returns stay out, and later voids do not remove a sale.
    const now = new Date().toISOString();
    if (window.toDate > now) window = { fromDate: window.fromDate, toDate: now };
    return computeProfitMarginReportChunked(ctx.db, {
      tenantId: ctx.tenantId,
      ...window,
      asOf: now,
      limit: input.limit,
      ...filterFields,
    });
  }),
});

export type ProfitReportsRouter = typeof profitReportsRouter;
