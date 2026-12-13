/**
 * Service helpers for per-site inventory balances.
 *
 * Thin re-export barrel.  Slice 20 decomposed the original 553-LOC
 * service into per-concern modules under `inventory-balances/`; this file
 * keeps the public surface stable so every importer resolves through
 * `services/inventory-balances.js` unchanged.
 */
export type {
  InventoryBalanceListItem,
  InventoryBalancesSummary,
} from './inventory-balances/types.js';
export { getPrimarySiteId } from './inventory-balances/helpers.js';
export {
  ensureInventoryBalancesForProducts,
  ensureInventoryBalancesForSite,
  ensurePrimaryInventoryBalanceSnapshot,
} from './inventory-balances/seed.js';
export { applyInventoryBalanceDelta } from './inventory-balances/apply-delta.js';
export {
  productStockTotalSql,
  getProductStockTotal,
  getProductStockTotals,
} from './inventory-balances/derive.js';
export {
  listCountableProductsBySite,
  listInventoryBalancesBySite,
  summarizeInventoryBalances,
} from './inventory-balances/queries.js';
