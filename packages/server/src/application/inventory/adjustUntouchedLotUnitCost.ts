import { and, eq, or, sql } from 'drizzle-orm';
import type { AnySQLiteColumn, SQLiteTable } from 'drizzle-orm/sqlite-core';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  inventoryCountIdentities,
  inventoryCountLines,
  inventoryCountSessions,
  inventoryLots,
  inventoryMovements,
  inventoryTransformationInputs,
  inventoryTransformationOutputs,
  pharmacyLotFractionations,
  pharmacyRecallLots,
  purchaseItemLots,
  purchaseItems,
  purchases,
  saleItemLots,
  transferOrderItemLots,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney, tryRoundMoneyToSafeCents } from '../../lib/money.js';
import { assertVersionedWriteApplied } from '../../lib/optimisticVersion.js';
import { QUANTITY_EPSILON } from '../../lib/quantity.js';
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
import { findLinkedPayableInvoiceId } from '../provider-payables/findLinkedPayableInvoiceId.js';

export const LOT_COST_ADJUSTMENT_REFERENCE_PREFIX = 'lot-cost-adjustment:';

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

type LotUsageTable = SQLiteTable & { tenantId: AnySQLiteColumn };

/**
 * Why the unit cost of a lot can no longer be corrected, or null when it can.
 * Reads and the IMMEDIATE write share it so the UI never offers what the server rejects.
 */
export function getUntouchedLotBlockedReason(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  lot: typeof inventoryLots.$inferSelect
): UntouchedLotBlockedReason | null {
  const isUsedIn = (table: LotUsageTable, lotColumns: AnySQLiteColumn[]) =>
    db
      .select({ found: sql`1` })
      .from(table)
      .where(and(eq(table.tenantId, tenantId), or(...lotColumns.map(column => eq(column, lot.id)))))
      .limit(1)
      .get() !== undefined;

  const purchaseLotRows = db
    .select({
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

  if (lot.status === 'recalled' || isUsedIn(pharmacyRecallLots, [pharmacyRecallLots.lotId])) {
    return 'recalled';
  }
  if (purchaseLotRows.length === 1 && purchaseLotRows[0]!.purchaseStatus === 'voided') {
    return 'voided_purchase';
  }

  const countRows = db
    .select({
      sessionStatus: inventoryCountSessions.status,
      lineStatus: inventoryCountLines.status,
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
      row.lineStatus === 'approved' &&
      ((row.countedQuantity !== null &&
        Math.abs(row.countedQuantity - row.expectedQuantity) > QUANTITY_EPSILON) ||
        (row.appliedValueDeltaCents !== null && row.appliedValueDeltaCents !== 0))
  );

  // These flows can put units back, so the quantity alone would not reveal them.
  // Supplier returns and destruction never do: the received quantity check below catches those.
  if (
    hasApprovedCountVariance ||
    isUsedIn(saleItemLots, [saleItemLots.lotId]) ||
    isUsedIn(transferOrderItemLots, [
      transferOrderItemLots.sourceLotId,
      transferOrderItemLots.destinationLotId,
    ]) ||
    isUsedIn(inventoryTransformationInputs, [inventoryTransformationInputs.lotId]) ||
    isUsedIn(inventoryTransformationOutputs, [inventoryTransformationOutputs.lotId]) ||
    isUsedIn(pharmacyLotFractionations, [
      pharmacyLotFractionations.sourceLotId,
      pharmacyLotFractionations.targetLotId,
    ])
  ) {
    return 'consumed';
  }

  // Updating unit_cost advances custody_version via trigger, which would
  // invalidate an in-progress or submitted physical count on this lot.
  if (
    countRows.some(
      row =>
        row.lineStatus !== 'approved' &&
        row.lineStatus !== 'cancelled' &&
        row.sessionStatus !== 'approved' &&
        row.sessionStatus !== 'rejected' &&
        row.sessionStatus !== 'cancelled'
    )
  ) {
    return 'active_count';
  }
  if (lot.status !== 'active' || !(lot.onHand > 0)) return 'not_active';
  if (lot.carryingValueCents === null || lot.valuationQuantity === null) {
    return 'legacy_valuation_unadopted';
  }

  const directReceiptRows = db
    .select({ quantity: inventoryMovements.quantity })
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
  const receivedQuantities = [
    ...purchaseLotRows.map(row => row.baseQuantity),
    ...directReceiptRows.map(row => row.quantity),
  ];
  if (receivedQuantities.length > 1) return 'blended_lot';

  const [receivedQuantity] = receivedQuantities;
  if (receivedQuantity !== undefined && receivedQuantity - lot.onHand > QUANTITY_EPSILON) {
    return 'consumed';
  }
  if (
    receivedQuantity === undefined ||
    Math.abs(lot.valuationQuantity - lot.onHand) > QUANTITY_EPSILON ||
    lot.onHand - receivedQuantity > QUANTITY_EPSILON
  ) {
    return 'origin_not_verifiable';
  }

  const [origin] = purchaseLotRows;
  if (!origin) return null;
  if (origin.totalCostCents === null) return 'legacy_valuation_unadopted';
  return findLinkedPayableInvoiceId(db, tenantId, origin.purchaseId) ? 'payable_linked' : null;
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

/** The entered basis is authoritative; like a receipt, a total keeps its cents and only the unit cost rounds. */
function resolveCorrectedCost(
  lot: typeof inventoryLots.$inferSelect,
  input: AdjustUntouchedUnitCostInput
): { unitCost: number; valueCents: number } {
  const value =
    input.newTotalValue === undefined ? null : tryRoundMoneyToSafeCents(input.newTotalValue);
  const unitCost = tryRoundMoneyToSafeCents(
    value === null ? (input.newUnitCost ?? Number.NaN) : value / lot.onHand
  );
  if (unitCost === null) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'LOT_COST_INVALID',
      message: 'Lot cost must fit the exact supported cent range',
      details: { lotId: lot.id },
    });
  }
  return inventoryValueGuard(
    () => ({
      unitCost,
      valueCents: toInventoryCents(value ?? legacyInventoryValue(lot.onHand, unitCost)),
    }),
    'LOT_COST_INVALID'
  );
}

export function adjustUntouchedLotUnitCost(
  ctx: AdjustUntouchedLotUnitCostContext,
  input: AdjustUntouchedUnitCostInput
): AdjustUntouchedLotUnitCostResult {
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

      const blockedReason = getUntouchedLotBlockedReason(tx, ctx.tenantId, lot);
      if (blockedReason) throwBlockedAdjustment(lot.id, blockedReason);

      const oldValueCents = lot.carryingValueCents!;
      const { unitCost: newUnitCost, valueCents: newValueCents } = resolveCorrectedCost(lot, input);
      // A receipt keeps its exact total, so re-entering the rounded cost would shift the value.
      const isUnchanged =
        input.newTotalValue === undefined
          ? newUnitCost === roundMoney(lot.unitCost)
          : newValueCents === oldValueCents;
      if (isUnchanged) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'LOT_UNIT_COST_UNCHANGED',
          message: 'The correction matches the current lot cost',
          details: { lotId: lot.id, unitCost: lot.unitCost, carryingValueCents: oldValueCents },
        });
      }

      const deltaCents = newValueCents - oldValueCents;

      const { changes } = tx
        .update(inventoryLots)
        .set({
          unitCost: newUnitCost,
          carryingValueCents: newValueCents,
          valuationQuantity: lot.onHand,
          syncStatus: 'pending',
          syncVersion: (lot.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(
          and(
            eq(inventoryLots.id, lot.id),
            eq(inventoryLots.tenantId, ctx.tenantId),
            eq(inventoryLots.valuationVersion, input.expectedVersion)
          )
        )
        .run();
      assertVersionedWriteApplied('inventory_lot', changes, input.expectedVersion);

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
          reference: `${LOT_COST_ADJUSTMENT_REFERENCE_PREFIX}${lot.id}`,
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
          unitCost: newUnitCost,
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
          unitCost: newUnitCost,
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
        unitCost: newUnitCost,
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
