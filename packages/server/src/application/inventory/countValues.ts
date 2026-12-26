/** Financial authority for a physical count under the existing tenant-global cost policy. */
import { TRPCError } from '@trpc/server';
import type { DatabaseInstance } from '../../db/index.js';
import { ServerErrorWithCode } from '../../lib/errorCodes.js';
import {
  readProductValuation,
  type ProductValuationState,
} from '../../services/product-valuation.js';
import { toInventoryCents } from '../../services/inventory-valuation.js';

/** Null means historical proof is unavailable (or an identity-owned product), never zero value. */
export interface CountValueSnapshot {
  expectedValuationVersion: number | null;
  expectedValuationQuantity: number | null;
  expectedInventoryValueCents: number | null;
  expectedCogsValueCents: number | null;
  cogsUnitCostSnapshot: number | null;
}

export type CountApprovalValuationResult =
  | { ok: true; valuation: ProductValuationState | null }
  | { ok: false; errorCode: 'INVENTORY_COUNT_VALUE_CHANGED'; message: string };

/** Observe only; opening a count must not adopt/revalue a product or advance its revision. */
export function snapshotCountValue(
  db: DatabaseInstance,
  tenantId: string,
  productId: string
): CountValueSnapshot {
  const value = readProductValuation(db, tenantId, productId);
  return {
    expectedValuationVersion: value?.version ?? null,
    expectedValuationQuantity: value?.quantity ?? null,
    expectedInventoryValueCents: value ? toInventoryCents(value.inventoryValue) : null,
    expectedCogsValueCents: value ? toInventoryCents(value.cogsValue) : null,
    cogsUnitCostSnapshot: value?.cost ?? null,
  };
}

/**
 * Verify that an aggregate line still has an intact global valuation pool at approval.
 * Other-site sales, receipts, and catalog cost updates are absorbed under live
 * transactional valuation instead of invalidating this site's physical count.
 */
export function readCountApprovalValuation(
  db: DatabaseInstance,
  tenantId: string,
  line: CountValueSnapshot & {
    productId: string;
    trackingMode: 'aggregate' | 'lots' | 'serials';
  }
): CountApprovalValuationResult {
  if (line.trackingMode !== 'aggregate') return { ok: true, valuation: null };
  if (line.expectedValuationVersion === null) {
    return {
      ok: false,
      errorCode: 'INVENTORY_COUNT_VALUE_CHANGED',
      message:
        'The count has an unverified global value basis; recount or cancel the affected line',
    };
  }
  try {
    const current = readProductValuation(db, tenantId, line.productId);
    if (!current) {
      return {
        ok: false,
        errorCode: 'INVENTORY_COUNT_VALUE_CHANGED',
        message:
          'The count has an unverified global value basis; recount or cancel the affected line',
      };
    }
    return { ok: true, valuation: current };
  } catch (error) {
    if (
      error instanceof TRPCError &&
      error.cause instanceof ServerErrorWithCode &&
      (error.cause.errorCode === 'INVENTORY_VALUE_CHANGED' ||
        error.cause.errorCode === 'INVENTORY_VALUE_INVALID' ||
        error.cause.errorCode === 'INVENTORY_QUANTITY_OUT_OF_RANGE')
    ) {
      return {
        ok: false,
        errorCode: 'INVENTORY_COUNT_VALUE_CHANGED',
        message: error.cause.message,
      };
    }
    throw error;
  }
}
