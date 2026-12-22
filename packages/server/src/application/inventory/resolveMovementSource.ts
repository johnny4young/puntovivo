import { TRPCError } from '@trpc/server';
import { and, eq, inArray } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  cashSessions,
  inventoryLots,
  inventoryMovements,
  products,
  purchaseItemLots,
  purchaseItems,
  purchaseReturns,
  purchases,
  restaurantChecks,
  restaurantServices,
  sales,
  sites,
  transferOrders,
} from '../../db/schema.js';
import type { ResolveMovementSourceOutput } from '../../trpc/schemas/inventory.js';
import { evaluateUntouchedLotEligibility } from './adjustUntouchedLotUnitCost.js';

const LOT_COST_ADJUSTMENT_PREFIX = 'lot-cost-adjustment:';

export interface ResolveMovementSourceContext {
  db: DatabaseInstance;
  tenantId: string;
  pairedSiteId?: string | null | undefined;
  userRole: string;
}

function resolveSaleSiteId(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  saleId: string
): string | null {
  const row = db
    .select({
      drawerSiteId: cashSessions.siteId,
      serviceSiteId: restaurantServices.siteId,
    })
    .from(sales)
    .leftJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, tenantId))
    )
    .leftJoin(
      restaurantChecks,
      and(eq(restaurantChecks.saleId, sales.id), eq(restaurantChecks.tenantId, tenantId))
    )
    .leftJoin(
      restaurantServices,
      and(
        eq(restaurantServices.id, restaurantChecks.serviceId),
        eq(restaurantServices.tenantId, tenantId)
      )
    )
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, tenantId)))
    .get();
  return row?.drawerSiteId ?? row?.serviceSiteId ?? null;
}

function findSaleByReference(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  ref: string
): { id: string; saleNumber: string } | null {
  const byId = db
    .select({ id: sales.id, saleNumber: sales.saleNumber })
    .from(sales)
    .where(and(eq(sales.tenantId, tenantId), eq(sales.id, ref)))
    .get();
  if (byId) return byId;

  return (
    db
      .select({ id: sales.id, saleNumber: sales.saleNumber })
      .from(sales)
      .where(and(eq(sales.tenantId, tenantId), eq(sales.saleNumber, ref)))
      .get() ?? null
  );
}

function findPurchaseByReference(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  ref: string
): { id: string; purchaseNumber: string; siteId: string } | null {
  const byId = db
    .select({
      id: purchases.id,
      purchaseNumber: purchases.purchaseNumber,
      siteId: purchases.siteId,
    })
    .from(purchases)
    .where(and(eq(purchases.tenantId, tenantId), eq(purchases.id, ref)))
    .get();
  if (byId) return byId;

  return (
    db
      .select({
        id: purchases.id,
        purchaseNumber: purchases.purchaseNumber,
        siteId: purchases.siteId,
      })
      .from(purchases)
      .where(and(eq(purchases.tenantId, tenantId), eq(purchases.purchaseNumber, ref)))
      .get() ?? null
  );
}

export function resolveMovementSource(
  ctx: ResolveMovementSourceContext,
  movementId: string
): ResolveMovementSourceOutput {
  const movement = ctx.db
    .select({
      id: inventoryMovements.id,
      productId: inventoryMovements.productId,
      siteId: inventoryMovements.siteId,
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

  const ref = movement.reference?.trim() || null;
  const pairedSiteId = ctx.pairedSiteId ?? null;
  const isManagerOrAdmin = ctx.userRole === 'admin' || ctx.userRole === 'manager';

  let source: ResolveMovementSourceOutput['source'] = null;
  const candidateLotIds: string[] = [];

  if (ref) {
    if (movement.type === 'sale') {
      const sale = findSaleByReference(ctx.db, ctx.tenantId, ref);
      if (sale) {
        const saleSiteId = resolveSaleSiteId(ctx.db, ctx.tenantId, sale.id);
        const canOpen = !pairedSiteId || !saleSiteId || saleSiteId === pairedSiteId;
        source = {
          kind: 'sale',
          id: sale.id,
          parentId: null,
          parentKind: null,
          label: sale.saleNumber,
          canOpen,
        };
      }
    } else if (movement.type === 'purchase') {
      const purchase = findPurchaseByReference(ctx.db, ctx.tenantId, ref);
      if (purchase) {
        const canOpen = isManagerOrAdmin && (!pairedSiteId || purchase.siteId === pairedSiteId);
        source = {
          kind: 'purchase',
          id: purchase.id,
          parentId: null,
          parentKind: null,
          label: purchase.purchaseNumber,
          canOpen,
        };
        if (movement.tracksLots) {
          const linkedLots = ctx.db
            .select({ inventoryLotId: purchaseItemLots.inventoryLotId })
            .from(purchaseItemLots)
            .innerJoin(purchaseItems, eq(purchaseItems.id, purchaseItemLots.purchaseItemId))
            .where(
              and(
                eq(purchaseItemLots.tenantId, ctx.tenantId),
                eq(purchaseItems.purchaseId, purchase.id),
                eq(purchaseItems.productId, movement.productId)
              )
            )
            .all();
          const seen = new Set<string>();
          for (const row of linkedLots) {
            if (!seen.has(row.inventoryLotId)) {
              seen.add(row.inventoryLotId);
              candidateLotIds.push(row.inventoryLotId);
            }
          }
        }
      } else if (movement.tracksLots) {
        // Direct lot receipt via inventoryLots.receive stores the lot id in reference.
        const directLot = ctx.db
          .select({ id: inventoryLots.id, siteId: inventoryLots.siteId })
          .from(inventoryLots)
          .where(
            and(
              eq(inventoryLots.tenantId, ctx.tenantId),
              eq(inventoryLots.id, ref),
              eq(inventoryLots.productId, movement.productId)
            )
          )
          .get();
        if (directLot && (!pairedSiteId || directLot.siteId === pairedSiteId)) {
          candidateLotIds.push(directLot.id);
        }
      }
    } else if (movement.type === 'return') {
      const purchaseReturn = ctx.db
        .select({
          id: purchaseReturns.id,
          purchaseId: purchaseReturns.purchaseId,
          purchaseNumber: purchases.purchaseNumber,
          siteId: purchases.siteId,
        })
        .from(purchaseReturns)
        .innerJoin(
          purchases,
          and(eq(purchases.id, purchaseReturns.purchaseId), eq(purchases.tenantId, ctx.tenantId))
        )
        .where(and(eq(purchaseReturns.tenantId, ctx.tenantId), eq(purchaseReturns.id, ref)))
        .get();

      if (purchaseReturn) {
        const canOpen =
          isManagerOrAdmin && (!pairedSiteId || purchaseReturn.siteId === pairedSiteId);
        source = {
          kind: 'return',
          id: purchaseReturn.id,
          parentId: purchaseReturn.purchaseId,
          parentKind: 'purchase',
          label: purchaseReturn.purchaseNumber,
          canOpen,
        };
      } else {
        // Voided purchases also emit type='return' movements with reference = purchase.id.
        const voidedPurchase = findPurchaseByReference(ctx.db, ctx.tenantId, ref);
        if (voidedPurchase) {
          const canOpen =
            isManagerOrAdmin && (!pairedSiteId || voidedPurchase.siteId === pairedSiteId);
          source = {
            kind: 'return',
            id: voidedPurchase.id,
            parentId: voidedPurchase.id,
            parentKind: 'purchase',
            label: voidedPurchase.purchaseNumber,
            canOpen,
          };
        } else {
          const sale = findSaleByReference(ctx.db, ctx.tenantId, ref);
          if (sale) {
            const saleSiteId = resolveSaleSiteId(ctx.db, ctx.tenantId, sale.id);
            const canOpen = !pairedSiteId || !saleSiteId || saleSiteId === pairedSiteId;
            source = {
              kind: 'return',
              id: sale.id,
              parentId: sale.id,
              parentKind: 'sale',
              label: sale.saleNumber,
              canOpen,
            };
          }
        }
      }
    } else if (movement.type === 'transfer') {
      const transfer = ctx.db
        .select({
          id: transferOrders.id,
          fromSiteId: transferOrders.fromSiteId,
          toSiteId: transferOrders.toSiteId,
        })
        .from(transferOrders)
        .where(and(eq(transferOrders.tenantId, ctx.tenantId), eq(transferOrders.id, ref)))
        .get();
      if (transfer) {
        const siteRows = ctx.db
          .select({ id: sites.id, name: sites.name })
          .from(sites)
          .where(
            and(
              eq(sites.tenantId, ctx.tenantId),
              inArray(sites.id, [transfer.fromSiteId, transfer.toSiteId])
            )
          )
          .all();
        const siteNameById = new Map(siteRows.map(s => [s.id, s.name] as const));
        const fromName = siteNameById.get(transfer.fromSiteId);
        const toName = siteNameById.get(transfer.toSiteId);
        const label = fromName && toName ? `${fromName} → ${toName}` : transfer.id.slice(0, 8);
        const canOpen =
          isManagerOrAdmin &&
          (!pairedSiteId ||
            transfer.fromSiteId === pairedSiteId ||
            transfer.toSiteId === pairedSiteId);
        source = {
          kind: 'transfer',
          id: transfer.id,
          parentId: null,
          parentKind: null,
          label,
          canOpen,
        };
      }
    } else if (movement.type === 'adjustment' && ref.startsWith(LOT_COST_ADJUSTMENT_PREFIX)) {
      const lotId = ref.slice(LOT_COST_ADJUSTMENT_PREFIX.length).trim();
      if (lotId && movement.tracksLots) {
        const lot = ctx.db
          .select({ id: inventoryLots.id, siteId: inventoryLots.siteId })
          .from(inventoryLots)
          .where(
            and(
              eq(inventoryLots.tenantId, ctx.tenantId),
              eq(inventoryLots.id, lotId),
              eq(inventoryLots.productId, movement.productId)
            )
          )
          .get();
        if (lot && (!pairedSiteId || lot.siteId === pairedSiteId)) {
          candidateLotIds.push(lot.id);
        }
      }
    }
  }

  const lots: ResolveMovementSourceOutput['lots'] = [];
  if (movement.tracksLots && candidateLotIds.length > 0) {
    const lotRows = ctx.db
      .select({
        id: inventoryLots.id,
        lotNumber: inventoryLots.lotNumber,
        siteId: inventoryLots.siteId,
        productId: inventoryLots.productId,
        onHand: inventoryLots.onHand,
        unitCost: inventoryLots.unitCost,
        carryingValueCents: inventoryLots.carryingValueCents,
        valuationQuantity: inventoryLots.valuationQuantity,
        status: inventoryLots.status,
      })
      .from(inventoryLots)
      .where(
        and(
          eq(inventoryLots.tenantId, ctx.tenantId),
          inArray(inventoryLots.id, candidateLotIds),
          ...(pairedSiteId ? [eq(inventoryLots.siteId, pairedSiteId)] : [])
        )
      )
      .all();
    const lotById = new Map(lotRows.map(row => [row.id, row] as const));
    for (const lotId of candidateLotIds) {
      const lot = lotById.get(lotId);
      if (!lot) continue;
      const eligibility = evaluateUntouchedLotEligibility(ctx.db, ctx.tenantId, lot);
      lots.push({
        id: lot.id,
        lotNumber: lot.lotNumber,
        siteId: lot.siteId,
        productId: lot.productId,
        onHand: lot.onHand,
        unitCost: lot.unitCost,
        carryingValueCents: lot.carryingValueCents,
        status: lot.status,
        canAdjustUnitCost: isManagerOrAdmin && eligibility.canAdjustUnitCost,
        blockedReason: eligibility.blockedReason,
        hasLinkedPayable: eligibility.hasLinkedPayable,
      });
    }
  }

  return { source, lots };
}
