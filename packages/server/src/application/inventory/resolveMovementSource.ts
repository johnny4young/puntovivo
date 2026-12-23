import { TRPCError } from '@trpc/server';
import { and, eq, inArray, or } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  inventoryLots,
  inventoryMovements,
  products,
  purchaseItemLots,
  purchaseItems,
  purchaseReturns,
  purchases,
  sales,
  sites,
  transferOrders,
} from '../../db/schema.js';
import { siteOfSale } from '../../trpc/middleware/pairedRecordSite.js';
import type { ResolveMovementSourceOutput } from '../../trpc/schemas/inventory.js';
import {
  getUntouchedLotBlockedReason,
  LOT_COST_ADJUSTMENT_REFERENCE_PREFIX,
} from './adjustUntouchedLotUnitCost.js';

export interface ResolveMovementSourceContext {
  db: DatabaseInstance;
  tenantId: string;
  pairedSiteId?: string | null | undefined;
}

type MovementSource = NonNullable<ResolveMovementSourceOutput['source']>;

/** A paired terminal gets no link, label or id of a document that belongs to another site. */
function isVisible(ctx: ResolveMovementSourceContext, siteIds: Array<string | null | undefined>) {
  return (
    !ctx.pairedSiteId || siteIds.includes(ctx.pairedSiteId) || siteIds.every(siteId => !siteId)
  );
}

function findSale(ctx: ResolveMovementSourceContext, ref: string): MovementSource | null {
  const sale = ctx.db
    .select({ id: sales.id, label: sales.saleNumber })
    .from(sales)
    .where(and(eq(sales.tenantId, ctx.tenantId), or(eq(sales.id, ref), eq(sales.saleNumber, ref))))
    .get();
  if (!sale || !isVisible(ctx, [siteOfSale(ctx.db, ctx.tenantId, sale.id)])) return null;
  return { kind: 'sale', ...sale };
}

function findPurchase(ctx: ResolveMovementSourceContext, ref: string): MovementSource | null {
  const purchase = ctx.db
    .select({ id: purchases.id, label: purchases.purchaseNumber, siteId: purchases.siteId })
    .from(purchases)
    .where(
      and(
        eq(purchases.tenantId, ctx.tenantId),
        or(eq(purchases.id, ref), eq(purchases.purchaseNumber, ref))
      )
    )
    .get();
  if (!purchase || !isVisible(ctx, [purchase.siteId])) return null;
  return { kind: 'purchase', id: purchase.id, label: purchase.label };
}

function findTransfer(ctx: ResolveMovementSourceContext, ref: string): MovementSource | null {
  const transfer = ctx.db
    .select({
      id: transferOrders.id,
      fromSiteId: transferOrders.fromSiteId,
      toSiteId: transferOrders.toSiteId,
    })
    .from(transferOrders)
    .where(and(eq(transferOrders.tenantId, ctx.tenantId), eq(transferOrders.id, ref)))
    .get();
  if (!transfer || !isVisible(ctx, [transfer.fromSiteId, transfer.toSiteId])) return null;
  const nameById = new Map(
    ctx.db
      .select({ id: sites.id, name: sites.name })
      .from(sites)
      .where(
        and(
          eq(sites.tenantId, ctx.tenantId),
          inArray(sites.id, [transfer.fromSiteId, transfer.toSiteId])
        )
      )
      .all()
      .map(site => [site.id, site.name] as const)
  );
  return {
    kind: 'transfer',
    id: transfer.id,
    label: `${nameById.get(transfer.fromSiteId)} → ${nameById.get(transfer.toSiteId)}`,
  };
}

function findSource(
  ctx: ResolveMovementSourceContext,
  type: typeof inventoryMovements.$inferSelect.type,
  ref: string
): MovementSource | null {
  if (type === 'sale') return findSale(ctx, ref);
  if (type === 'purchase') return findPurchase(ctx, ref);
  if (type === 'transfer') return findTransfer(ctx, ref);
  if (type !== 'return') return null;
  // A supplier return references its own id; a voided purchase and a customer return reference the document.
  const purchaseReturn = ctx.db
    .select({ purchaseId: purchaseReturns.purchaseId })
    .from(purchaseReturns)
    .where(and(eq(purchaseReturns.tenantId, ctx.tenantId), eq(purchaseReturns.id, ref)))
    .get();
  return findPurchase(ctx, purchaseReturn?.purchaseId ?? ref) ?? findSale(ctx, ref);
}

function findLotIds(
  ctx: ResolveMovementSourceContext,
  movement: { type: string; productId: string },
  ref: string,
  source: MovementSource | null
): string[] {
  if (movement.type === 'adjustment') {
    return ref.startsWith(LOT_COST_ADJUSTMENT_REFERENCE_PREFIX)
      ? [ref.slice(LOT_COST_ADJUSTMENT_REFERENCE_PREFIX.length)]
      : [];
  }
  if (movement.type !== 'purchase') return [];
  // A direct lot receipt has no document: its reference is the lot id.
  if (!source) return [ref];
  return ctx.db
    .select({ lotId: purchaseItemLots.inventoryLotId })
    .from(purchaseItemLots)
    .innerJoin(purchaseItems, eq(purchaseItems.id, purchaseItemLots.purchaseItemId))
    .where(
      and(
        eq(purchaseItemLots.tenantId, ctx.tenantId),
        eq(purchaseItems.purchaseId, source.id),
        eq(purchaseItems.productId, movement.productId)
      )
    )
    .all()
    .map(row => row.lotId);
}

export function resolveMovementSource(
  ctx: ResolveMovementSourceContext,
  movementId: string
): ResolveMovementSourceOutput {
  const movement = ctx.db
    .select({
      productId: inventoryMovements.productId,
      type: inventoryMovements.type,
      reference: inventoryMovements.reference,
      tracksLots: products.tracksLots,
    })
    .from(inventoryMovements)
    .innerJoin(
      products,
      and(eq(products.id, inventoryMovements.productId), eq(products.tenantId, ctx.tenantId))
    )
    .where(
      and(eq(inventoryMovements.id, movementId), eq(inventoryMovements.tenantId, ctx.tenantId))
    )
    .get();
  if (!movement) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Inventory movement not found' });
  }

  const ref = movement.reference?.trim();
  if (!ref) return { source: null, lots: [] };

  const source = findSource(ctx, movement.type, ref);
  const lotIds = movement.tracksLots ? findLotIds(ctx, movement, ref, source) : [];
  if (lotIds.length === 0) return { source, lots: [] };

  const lots = ctx.db
    .select()
    .from(inventoryLots)
    .where(
      and(
        eq(inventoryLots.tenantId, ctx.tenantId),
        eq(inventoryLots.productId, movement.productId),
        inArray(inventoryLots.id, lotIds),
        ctx.pairedSiteId ? eq(inventoryLots.siteId, ctx.pairedSiteId) : undefined
      )
    )
    .orderBy(inventoryLots.lotNumber)
    .all()
    .map(lot => ({
      id: lot.id,
      lotNumber: lot.lotNumber,
      onHand: lot.onHand,
      unitCost: lot.unitCost,
      carryingValueCents: lot.carryingValueCents,
      valuationVersion: lot.valuationVersion,
      blockedReason: getUntouchedLotBlockedReason(ctx.db, ctx.tenantId, lot),
    }));
  return { source, lots };
}
