/**
 * /  /  — Reports namespace (`reports.*`) aggregator.
 *
 * Holds read-only aggregate surfaces that are NOT tied to a single
 * resource router. Sub-routers shipped so far:
 * - `reports.fiscal.*` ( + ) — fiscal documents list
 * + retry mutation, used by the Fiscal Documents page and the
 * Operations Center Fiscal Health tab.
 * - `reports.cash.*` () — tenant-wide cash reconciliation
 * for the Operations Center Cash tab.
 * - `reports.inventory.*` () — per-product cache-vs-cache
 * discrepancy scan for the Operations Center Inventory tab.
 * - `reports.diagnostics.*` () — admin-only bulk export of
 * `operation_events` + outboxes for support tickets, surfaced as
 * the Operations Center Diagnostics tab.
 * - `reports.profit.*` () — realized margin / COGS report over
 * the `sale_item_lots` ledger, surfaced as the admin Profitability
 * page.
 * - `reports.receivables.*` — read-only listing of customers whose
 * receivable ledger sums below zero.
 *
 * @module trpc/routers/reports
 */

import { router } from '../../init.js';
import { accountingReportsRouter } from './accounting.js';
import { cashReportsRouter } from './cash.js';
import { dayCloseReportsRouter } from './dayClose.js';
import { diagnosticsReportsRouter } from './diagnostics/index.js';
import { fiscalReportsRouter } from './fiscal.js';
import { inventoryReportsRouter } from './inventory.js';
import { profitReportsRouter } from './profit.js';
import { receivablesReportsRouter } from './receivables.js';

export const reportsRouter = router({
  accounting: accountingReportsRouter,
  cash: cashReportsRouter,
  dayClose: dayCloseReportsRouter,
  diagnostics: diagnosticsReportsRouter,
  fiscal: fiscalReportsRouter,
  inventory: inventoryReportsRouter,
  profit: profitReportsRouter,
  receivables: receivablesReportsRouter,
});

export type ReportsRouter = typeof reportsRouter;
