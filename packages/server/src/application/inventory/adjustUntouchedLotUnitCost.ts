import { and, eq, inArray, ne, or } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  inventoryCountIdentities,
  inventoryCountLines,
  inventoryCountSessions,
  inventoryLotEvents,
  inventoryLots,
  inventoryMovements,
  inventoryTransformationInputs,
  inventoryTransformationOutputs,
  pharmacyFneLedger,
  pharmacyLotFractionations,
  pharmacyRecallLots,
  purchaseItemLots,
  purchaseItems,
  purchaseReturnItemLots,
  purchases,
  saleItemLots,
  saleReturnItemLots,
  transferOrderItemLots,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney, tryRoundMoneyToSafeCents } from '../../lib/money.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { getProductStockTotal } from '../../services/inventory-balances.js';
import { legacyInventoryValue, toInventoryCents } from '../../services/inventory-valuation.js';
import { inventoryValueGuard } from '../../services/inventory-value-errors.js';
import {
  assertTenantBusinessClockCurrent,
  type TenantBusinessClock,
} from '../../services/pharmacy/index.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import type { UntouchedLotBlockedReason } from '../../trpc/schemas/inventory.js';
import type { AdjustUntouchedUnitCostInput } from '../../trpc/schemas/inventoryLots.js';
import { hasLinkedPayableForPurchases } from '../provider-payables/hasLinkedPayableForPurchases.js';

const LOT_QTY_EPSILON = 1e-6;

export interface LotEligibilitySubject {
  id: string;
  siteId: string;
  productId: string;
  lotNumber: string;
  onHand: number;
  unitCost: number;
  carryingValueCents: number | null;
  valuationQuantity: number | null;
  status: string;
}

export interface UntouchedLotEligibility {
  canAdjustUnitCost: boolean;
  blockedReason: UntouchedLotBlockedReason | null;
  hasLinkedPayable: boolean;
}

export interface AdjustUntouchedLotUnitCostContext {
  db: DatabaseInstance;
  tenantId: string;
  user: { id: string };
  deviceId: string;
  envelope: { operationId: string; idempotencyKey: string };
  businessClock?: TenantBusinessClock;
  completeInTransaction: (db: DatabaseInstance, resultRef: unknown) => void;
}

export interface AdjustUntouchedLotUnitCostResult {
  lotId: string;
  lotNumber: string;
  siteId: string;
  productId: string;
  onHand: number;
  previousUnitCost: number;
  unitCost: number;
  previousValueCents: number;
  carryingValueCents: number;
  deltaCents: number;
  movementId: string;
}

/**
 * Shared synchronous eligibility check used by both movement-source reads and
 * the IMMEDIATE write transaction so UI gating and server enforcement never drift.
 */
export function evaluateUntouchedLotEligibility(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  lot: LotEligibilitySubject
): UntouchedLotEligibility {
  const purchaseLotRows = db
    .select({
      id: purchaseItemLots.id,
      baseQuantity: purchaseItemLots.baseQuantity,
      totalCostCents: purchaseItemLots.totalCostCents,
      purchaseId: purchases.id,
      purchaseStatus: purchases.status,
    })
    .from(purchaseItemLots)
    .innerJoin(purchaseItems, eq(purchaseItems.id, purchaseItemLots.purchaseItemId))
    .innerJoin(
      purchases,
      and(eq(purchases.id, purchaseItems.purchaseId), eq(purchases.tenantId, tenantId))
    )
    .where(
      and(eq(purchaseItemLots.tenantId, tenantId), eq(purchaseItemLots.inventoryLotId, lot.id))
    )
    .all();

  const linkedPurchaseIds = [...new Set(purchaseLotRows.map(row => row.purchaseId))];
  const hasLinkedPayable = hasLinkedPayableForPurchases(db, tenantId, linkedPurchaseIds);

  const recallRow = db
    .select({ recallId: pharmacyRecallLots.recallId })
    .from(pharmacyRecallLots)
    .where(and(eq(pharmacyRecallLots.tenantId, tenantId), eq(pharmacyRecallLots.lotId, lot.id)))
    .get();
  if (lot.status === 'recalled' || recallRow) {
    return { canAdjustUnitCost: false, blockedReason: 'recalled', hasLinkedPayable };
  }

  if (purchaseLotRows.length === 1 && purchaseLotRows[0]!.purchaseStatus === 'voided') {
    return { canAdjustUnitCost: false, blockedReason: 'voided_purchase', hasLinkedPayable };
  }

  const hasSaleConsumption = Boolean(
    db
      .select({ id: saleItemLots.id })
      .from(saleItemLots)
      .where(and(eq(saleItemLots.tenantId, tenantId), eq(saleItemLots.lotId, lot.id)))
      .get()
  );
  const hasSaleReturn = Boolean(
    db
      .select({ id: saleReturnItemLots.id })
      .from(saleReturnItemLots)
      .where(and(eq(saleReturnItemLots.tenantId, tenantId), eq(saleReturnItemLots.lotId, lot.id)))
      .get()
  );
  const hasTransfer = Boolean(
    db
      .select({ id: transferOrderItemLots.id })
      .from(transferOrderItemLots)
      .where(
        and(
          eq(transferOrderItemLots.tenantId, tenantId),
          or(
            eq(transferOrderItemLots.sourceLotId, lot.id),
            eq(transferOrderItemLots.destinationLotId, lot.id)
          )
        )
      )
      .get()
  );
  const hasPurchaseReturn = Boolean(
    db
      .select({ id: purchaseReturnItemLots.id })
      .from(purchaseReturnItemLots)
      .where(
        and(
          eq(purchaseReturnItemLots.tenantId, tenantId),
          eq(purchaseReturnItemLots.inventoryLotId, lot.id)
        )
      )
      .get()
  );
  const hasTransformationInput = Boolean(
    db
      .select({ id: inventoryTransformationInputs.id })
      .from(inventoryTransformationInputs)
      .where(
        and(
          eq(inventoryTransformationInputs.tenantId, tenantId),
          eq(inventoryTransformationInputs.lotId, lot.id)
        )
      )
      .get()
  );
  const hasTransformationOutput = Boolean(
    db
      .select({ id: inventoryTransformationOutputs.id })
      .from(inventoryTransformationOutputs)
      .where(
        and(
          eq(inventoryTransformationOutputs.tenantId, tenantId),
          eq(inventoryTransformationOutputs.lotId, lot.id)
        )
      )
      .get()
  );
  const hasFractionation = Boolean(
    db
      .select({ id: pharmacyLotFractionations.id })
      .from(pharmacyLotFractionations)
      .where(
        and(
          eq(pharmacyLotFractionations.tenantId, tenantId),
          or(
            eq(pharmacyLotFractionations.sourceLotId, lot.id),
            eq(pharmacyLotFractionations.targetLotId, lot.id)
          )
        )
      )
      .get()
  );
  // Controlled-medicine receipt rows log movementType='receipt'; any other
  // FNE ledger movement indicates dispensation, destruction, return, or adjustment.
  const hasFneActivity = Boolean(
    db
      .select({ id: pharmacyFneLedger.id })
      .from(pharmacyFneLedger)
      .where(
        and(
          eq(pharmacyFneLedger.tenantId, tenantId),
          eq(pharmacyFneLedger.lotId, lot.id),
          ne(pharmacyFneLedger.movementType, 'receipt')
        )
      )
      .get()
  );
  const hasOutflowEvent = Boolean(
    db
      .select({ id: inventoryLotEvents.id })
      .from(inventoryLotEvents)
      .where(
        and(
          eq(inventoryLotEvents.tenantId, tenantId),
          eq(inventoryLotEvents.lotId, lot.id),
          inArray(inventoryLotEvents.eventType, ['destruction', 'supplier_return'])
        )
      )
      .get()
  );

  const countRows = db
    .select({
      sessionStatus: inventoryCountSessions.status,
      expectedQuantity: inventoryCountIdentities.expectedQuantity,
      countedQuantity: inventoryCountIdentities.countedQuantity,
      appliedValueDeltaCents: inventoryCountIdentities.appliedValueDeltaCents,
    })
    .from(inventoryCountIdentities)
    .innerJoin(
      inventoryCountLines,
      and(
        eq(inventoryCountLines.id, inventoryCountIdentities.lineId),
        eq(inventoryCountLines.tenantId, tenantId)
      )
    )
    .innerJoin(
      inventoryCountSessions,
      and(
        eq(inventoryCountSessions.id, inventoryCountLines.sessionId),
        eq(inventoryCountSessions.tenantId, tenantId)
      )
    )
    .where(
      and(
        eq(inventoryCountIdentities.tenantId, tenantId),
        eq(inventoryCountIdentities.kind, 'lots'),
        eq(inventoryCountIdentities.sourceId, lot.id)
      )
    )
    .all();

  const hasApprovedCountVariance = countRows.some(
    row =>
      row.sessionStatus === 'approved' &&
      ((row.countedQuantity !== null &&
        Math.abs(row.countedQuantity - row.expectedQuantity) > LOT_QTY_EPSILON) ||
        (row.appliedValueDeltaCents !== null && row.appliedValueDeltaCents !== 0))
  );

  if (
    hasSaleConsumption ||
    hasSaleReturn ||
    hasTransfer ||
    hasPurchaseReturn ||
    hasTransformationInput ||
    hasTransformationOutput ||
    hasFractionation ||
    hasFneActivity ||
    hasOutflowEvent ||
    hasApprovedCountVariance
  ) {
    return { canAdjustUnitCost: false, blockedReason: 'consumed', hasLinkedPayable };
  }

  // Updating unit_cost advances custody_version via trigger, which would
  // invalidate an in-progress or submitted physical count on this lot.
  const hasActiveCount = countRows.some(
    row => row.sessionStatus !== 'approved' && row.sessionStatus !== 'rejected'
  );
  if (hasActiveCount) {
    return { canAdjustUnitCost: false, blockedReason: 'active_count', hasLinkedPayable };
  }

  if (lot.status !== 'active' || !(lot.onHand > 0)) {
    return { canAdjustUnitCost: false, blockedReason: 'not_active', hasLinkedPayable };
  }

  if (lot.carryingValueCents === null || lot.valuationQuantity === null) {
    return {
      canAdjustUnitCost: false,
      blockedReason: 'legacy_valuation_unadopted',
      hasLinkedPayable,
    };
  }

  const directReceiptRows = db
    .select({
      id: inventoryMovements.id,
      quantity: inventoryMovements.quantity,
    })
    .from(inventoryMovements)
    .where(
      and(
        eq(inventoryMovements.tenantId, tenantId),
        eq(inventoryMovements.productId, lot.productId),
        eq(inventoryMovements.type, 'purchase'),
        eq(inventoryMovements.reference, lot.id)
      )
    )
    .all();

  if (
    (purchaseLotRows.length > 0 && directReceiptRows.length > 0) ||
    purchaseLotRows.length > 1 ||
    directReceiptRows.length > 1
  ) {
    return { canAdjustUnitCost: false, blockedReason: 'blended_lot', hasLinkedPayable };
  }

  if (Math.abs(lot.valuationQuantity - lot.onHand) > LOT_QTY_EPSILON) {
    return { canAdjustUnitCost: false, blockedReason: 'origin_not_verifiable', hasLinkedPayable };
  }

  if (purchaseLotRows.length === 1) {
    const origin = purchaseLotRows[0]!;
    if (Math.abs(origin.baseQuantity - lot.onHand) > LOT_QTY_EPSILON) {
      return {
        canAdjustUnitCost: false,
        blockedReason: 'origin_not_verifiable',
        hasLinkedPayable,
      };
    }
    if (origin.totalCostCents === null) {
      return {
        canAdjustUnitCost: false,
        blockedReason: 'legacy_valuation_unadopted',
        hasLinkedPayable,
      };
    }
    if (hasLinkedPayable) {
      return { canAdjustUnitCost: false, blockedReason: 'payable_linked', hasLinkedPayable: true };
    }
    return { canAdjustUnitCost: true, blockedReason: null, hasLinkedPayable: false };
  }

  if (directReceiptRows.length === 1) {
    const receipt = directReceiptRows[0]!;
    if (Math.abs(receipt.quantity - lot.onHand) > LOT_QTY_EPSILON) {
      return {
        canAdjustUnitCost: false,
        blockedReason: 'origin_not_verifiable',
        hasLinkedPayable,
      };
    }
    return { canAdjustUnitCost: true, blockedReason: null, hasLinkedPayable: false };
  }

  return { canAdjustUnitCost: false, blockedReason: 'origin_not_verifiable', hasLinkedPayable };
}

function throwBlockedAdjustment(lotId: string, blockedReason: UntouchedLotBlockedReason): never {
  if (blockedReason === 'consumed') {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'LOT_UNIT_COST_ADJUSTMENT_CONSUMED',
      message: 'This lot already has sales, transfers, returns, or count variances',
      details: { lotId, blockedReason },
    });
  }
  if (blockedReason === 'payable_linked') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'LOT_UNIT_COST_ADJUSTMENT_PAYABLE_LINKED',
      message: 'Cannot adjust unit cost for a lot whose purchase is linked to a supplier invoice',
      details: { lotId, blockedReason },
    });
  }
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'LOT_UNIT_COST_ADJUSTMENT_BLOCKED',
    message: 'This lot is not eligible for a direct unit cost adjustment',
    details: { lotId, blockedReason },
  });
}

export function adjustUntouchedLotUnitCost(
  ctx: AdjustUntouchedLotUnitCostContext,
  input: AdjustUntouchedUnitCostInput
): AdjustUntouchedLotUnitCostResult {
  const roundedUnitCost = tryRoundMoneyToSafeCents(input.newUnitCost);
  if (roundedUnitCost === null || roundedUnitCost < 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'LOT_COST_INVALID',
      message: 'Lot unit cost must fit the exact supported cent range',
      details: { lotId: input.lotId },
    });
  }
  const now = ctx.businessClock?.nowIso ?? new Date().toISOString();
  const reason = input.reason.trim();

  return ctx.db.transaction(
    tx => {
      if (ctx.businessClock) {
        assertTenantBusinessClockCurrent(tx, ctx.tenantId, ctx.businessClock);
      }

      const lot = tx
        .select()
        .from(inventoryLots)
        .where(and(eq(inventoryLots.id, input.lotId), eq(inventoryLots.tenantId, ctx.tenantId)))
        .get();
      if (!lot) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'LOT_NOT_FOUND',
          message: 'Inventory lot not found for this tenant',
          details: { lotId: input.lotId },
        });
      }

      const eligibility = evaluateUntouchedLotEligibility(tx, ctx.tenantId, lot);
      if (!eligibility.canAdjustUnitCost || eligibility.blockedReason !== null) {
        throwBlockedAdjustment(lot.id, eligibility.blockedReason ?? 'origin_not_verifiable');
      }

      const oldValueCents = lot.carryingValueCents!;
      const newValueCents = inventoryValueGuard(
        () => toInventoryCents(legacyInventoryValue(lot.onHand, roundedUnitCost)),
        'LOT_COST_INVALID'
      );
      const deltaCents = newValueCents - oldValueCents;

      if (roundMoney(roundedUnitCost) === roundMoney(lot.unitCost) && deltaCents === 0) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'LOT_UNIT_COST_UNCHANGED',
          message: 'The new unit cost matches the current lot cost',
          details: { lotId: lot.id, unitCost: lot.unitCost },
        });
      }

      tx.update(inventoryLots)
        .set({
          unitCost: roundedUnitCost,
          carryingValueCents: newValueCents,
          valuationQuantity: lot.onHand,
          syncStatus: 'pending',
          syncVersion: (lot.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(and(eq(inventoryLots.id, lot.id), eq(inventoryLots.tenantId, ctx.tenantId)))
        .run();

      const updatedVersion =
        tx
          .select({ valuationVersion: inventoryLots.valuationVersion })
          .from(inventoryLots)
          .where(and(eq(inventoryLots.id, lot.id), eq(inventoryLots.tenantId, ctx.tenantId)))
          .get()?.valuationVersion ?? lot.valuationVersion;

      const currentTotalStock = getProductStockTotal(tx, ctx.tenantId, lot.productId);
      const movementId = nanoid();

      tx.insert(inventoryMovements)
        .values({
          id: movementId,
          tenantId: ctx.tenantId,
          productId: lot.productId,
          siteId: lot.siteId,
          type: 'adjustment',
          quantity: 0,
          previousStock: currentTotalStock,
          newStock: currentTotalStock,
          inventoryValueDeltaCents: deltaCents,
          cogsValueDeltaCents: deltaCents,
          reference: `lot-cost-adjustment:${lot.id}`,
          notes: reason,
          createdBy: ctx.user.id,
          syncStatus: 'pending',
          syncVersion: 1,
          createdAt: now,
        })
        .run();

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'inventory_lot.adjust_unit_cost',
        resourceType: 'inventory_lot',
        resourceId: lot.id,
        before: {
          unitCost: lot.unitCost,
          carryingValueCents: oldValueCents,
          onHand: lot.onHand,
        },
        after: {
          unitCost: roundedUnitCost,
          carryingValueCents: newValueCents,
          onHand: lot.onHand,
        },
        metadata: {
          lotNumber: lot.lotNumber,
          productId: lot.productId,
          siteId: lot.siteId,
          movementId,
          deltaCents,
          reason,
        },
        operationId: ctx.envelope.operationId,
      });

      const syncContext = {
        db: tx,
        tenantId: ctx.tenantId,
        envelope: ctx.envelope,
        deviceId: ctx.deviceId,
      };
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_lots',
        entityId: lot.id,
        operation: 'update',
        data: {
          id: lot.id,
          siteId: lot.siteId,
          productId: lot.productId,
          lotNumber: lot.lotNumber,
          onHand: lot.onHand,
          unitCost: roundedUnitCost,
          carryingValueCents: newValueCents,
          valuationQuantity: lot.onHand,
          valuationVersion: updatedVersion,
          status: lot.status,
        },
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_movements',
        entityId: movementId,
        operation: 'create',
        data: {
          id: movementId,
          productId: lot.productId,
          lotId: lot.id,
          quantity: 0,
          inventoryValueDeltaCents: deltaCents,
          cogsValueDeltaCents: deltaCents,
        },
      });

      const result: AdjustUntouchedLotUnitCostResult = {
        lotId: lot.id,
        lotNumber: lot.lotNumber,
        siteId: lot.siteId,
        productId: lot.productId,
        onHand: lot.onHand,
        previousUnitCost: lot.unitCost,
        unitCost: roundedUnitCost,
        previousValueCents: oldValueCents,
        carryingValueCents: newValueCents,
        deltaCents,
        movementId,
      };
      ctx.completeInTransaction(tx, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}
