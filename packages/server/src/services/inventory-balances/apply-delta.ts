import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import { inventoryBalances, products } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { QUANTITY_EPSILON } from '../../lib/quantity.js';
import {
  assertCatalogStockMutationAllowed,
  assertServiceStockMutationAllowed,
  assertSerialStockMutationAllowed,
} from '../products/lot-tracking.js';
import { getTimestamp } from './helpers.js';
import {
  applyProductValueDelta,
  readProductValuation,
  type InventoryValueDelta,
  type AppliedInventoryValueDelta,
} from '../product-valuation.js';

/**
 * Applies a signed delta to the (tenant, site, product) balance row inside an
 * existing transaction and returns the new on-hand, or null when it is a no-op
 * (no site, zero delta). A missing row opens at `initialOnHandIfMissing` or 0;
 * never pass the tenant-wide total, which counts every other site twice.
 * Non-finite inputs fail closed. Negative balances are the caller's concern;
 * a residue within QUANTITY_EPSILON is stored as exactly zero.
 */
export function applyInventoryBalanceDelta(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string | null | undefined;
    productId: string;
    delta: number;
    /** Opening on-hand for a missing row; 0 when omitted. */
    initialOnHandIfMissing?: number;
    /**
     * True only when the caller writes the corresponding product_serials
     * identity changes in this same transaction.
     */
    serialAware?: boolean;
    /**
     * True only for a sale reversal crediting exactly what the sale-time
     * snapshot proves this line debited. A product converted to a service
     * after the sale still owes those units back; every other writer stays
     * fail-closed.
     */
    serviceReversal?: boolean;
    /** Exact signed amounts supplied by a transformation, transfer, or frozen reversal. */
    valueDelta?: InventoryValueDelta;
    /** Freeze the actual debit/credit in the owning command's immutable snapshot. */
    onValueDelta?: (values: AppliedInventoryValueDelta | null) => void;
    now?: string;
  }
): number | null {
  if (!args.siteId) {
    return null;
  }
  if (!Number.isFinite(args.delta)) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'INVENTORY_QUANTITY_OUT_OF_RANGE',
      message: 'Inventory delta must be finite',
    });
  }
  if (args.delta === 0) {
    return null;
  }

  // re-check at the central mutation boundary. A sale or purchase
  // may resolve a standard product before a concurrent matrix conversion;
  // checking again inside the caller's transaction prevents that stale read
  // from restoring stock to the newly catalog-only parent.
  const product = tx
    .select({
      catalogType: products.catalogType,
      tracksSerials: products.tracksSerials,
      tracksStock: products.tracksStock,
    })
    .from(products)
    .where(and(eq(products.tenantId, args.tenantId), eq(products.id, args.productId)))
    .get();
  if (product) {
    assertCatalogStockMutationAllowed({
      catalogType: product.catalogType,
      delta: args.delta,
    });
    // fail closed for service items here rather than in each
    // writer: purchases, adjustments, entries, transfers and imports all
    // funnel through this boundary, and a service that acquires stock can
    // never be sold down again (the sale path skips it), so the row would
    // be permanently orphaned.
    assertServiceStockMutationAllowed({
      tracksStock: product.tracksStock || args.serviceReversal === true,
      delta: args.delta,
    });
    assertSerialStockMutationAllowed({
      tracksSerials: product.tracksSerials,
      serialAware: args.serialAware === true,
      delta: args.delta,
    });
  }

  const now = args.now ?? getTimestamp();

  // A site with no balance row holds nothing: the tenant total is the sum of
  // the rows that exist, so seeding from it would count other sites twice.
  const seedOnHand = args.initialOnHandIfMissing ?? 0;
  if (!Number.isFinite(seedOnHand)) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'INVENTORY_QUANTITY_OUT_OF_RANGE',
      message: 'Inventory opening balance must be finite',
    });
  }
  if (!Number.isFinite(roundQuantity(seedOnHand + args.delta, 12))) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'INVENTORY_QUANTITY_OUT_OF_RANGE',
      message: 'Inventory operation would produce a non-finite opening balance',
    });
  }

  tx.insert(inventoryBalances)
    .values({
      id: nanoid(),
      tenantId: args.tenantId,
      siteId: args.siteId,
      productId: args.productId,
      onHand: seedOnHand,
      reserved: 0,
      syncStatus: 'pending',
      syncVersion: 0,
      createdAt: now,
      updatedAt: now,
    })
    .onConflictDoNothing({
      target: [inventoryBalances.tenantId, inventoryBalances.siteId, inventoryBalances.productId],
    })
    .run();

  const existing = tx
    .select({ onHand: inventoryBalances.onHand })
    .from(inventoryBalances)
    .where(
      and(
        eq(inventoryBalances.tenantId, args.tenantId),
        eq(inventoryBalances.siteId, args.siteId),
        eq(inventoryBalances.productId, args.productId)
      )
    )
    .get();

  if (existing && !Number.isFinite(existing.onHand)) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'INVENTORY_QUANTITY_OUT_OF_RANGE',
      message: 'Stored inventory balance must be finite',
    });
  }

  // Canonicalise sub-epsilon residue at the mutation boundary, the one place
  // every writer passes through.
  //
  // Every stock guard in the application accepts a debit that overshoots the
  // recorded balance by up to QUANTITY_EPSILON, because a balance that has
  // crossed SQLite and repeated unit arithmetic carries IEEE-754 residue. The
  // debit that follows subtracts the FULL requested amount, so a balance of
  // 0.9999995 debited by 1 lands on -0.0000005 and simply sticks: this
  // function deliberately does not enforce non-negative balances, and nothing
  // downstream clears it. Four separate callers reproduced that same defect
  // before this seam existed, each having to remember to derive its delta from
  // settleDebitedBalance, so the remedy belongs here rather than in every
  // caller.
  //
  // This is canonicalisation, not clamping. The tolerance sits three orders of
  // magnitude below the smallest quantity the forms expose, so it cannot hide
  // an operational unit, and a genuine shortfall stays negative and visible.
  const previousOnHand = existing?.onHand ?? seedOnHand;
  const rawNextOnHand = previousOnHand + args.delta;
  const nextOnHand = roundQuantity(
    Math.abs(rawNextOnHand) <= QUANTITY_EPSILON ? 0 : rawNextOnHand,
    12
  );
  // What the balance ACTUALLY moved by. It differs from args.delta only when
  // the line above absorbed residue, and the exact-valuation guard rejects a
  // product whose stored quantity disagrees with the summed balances, so the
  // valuation has to be advanced by the settled amount rather than the
  // requested one.
  const effectiveDelta = roundQuantity(nextOnHand - previousOnHand, 12);
  if (!Number.isFinite(nextOnHand)) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'INVENTORY_QUANTITY_OUT_OF_RANGE',
      message: 'Inventory operation would produce a non-finite balance',
    });
  }

  const valuation = readProductValuation(tx, args.tenantId, args.productId);
  tx.update(inventoryBalances)
    .set({
      onHand: nextOnHand,
      syncStatus: 'pending',
      // Advance the business revision independently from sync transport state.
      // Blind counts use it to detect net-zero activity across operations.
      version: sql`${inventoryBalances.version} + 1`,
      updatedAt: now,
    })
    .where(
      and(
        eq(inventoryBalances.tenantId, args.tenantId),
        eq(inventoryBalances.siteId, args.siteId),
        eq(inventoryBalances.productId, args.productId)
      )
    )
    .run();

  const appliedValue = valuation
    ? applyProductValueDelta(tx, valuation, effectiveDelta, args.valueDelta)
    : null;
  args.onValueDelta?.(appliedValue);

  return nextOnHand;
}
