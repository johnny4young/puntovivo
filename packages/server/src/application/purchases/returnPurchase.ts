import {
  planReceiptReversal,
  readProductValuation,
  type InventoryValueDelta,
  syncCatalogCostFromPools,
} from '../../services/product-valuation.js';
import { freezePurchaseValue } from './values.js';
/**
 * Return (partially or fully) a completed purchase, reversing stock.
 *
 * extracted from the former monolithic `trpc/routers/purchases.ts`
 * during the megafile decomposition. The status guards + the return
 * transaction (per-item stock reversal + balance delta + movement, return
 * record + lines, status transition) relocate verbatim; the tRPC procedure
 * adapts its context and calls this use-case.
 *
 * @module application/purchases/returnPurchase
 */
import { TRPCError } from '@trpc/server';
import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, inArray, isNull } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import {
  inventoryMovements,
  products,
  purchaseReturnItems,
  purchaseReturns,
  purchases,
  units,
} from '../../db/schema.js';
import { getDefaultFiscalWorker } from '../../services/fiscal/fiscal-worker.js';
import { loadPurchaseFiscalPreconditions } from '../../services/fiscal/orchestrator.js';
import { handlePurchaseDseOnReturnOrVoidInTx } from './supportDocument.js';
import { QUANTITY_EPSILON, settleDebitedBalance } from '../../lib/quantity.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import {
  applyInventoryBalanceDelta,
  getProductStockTotals,
} from '../../services/inventory-balances.js';
import { returnPurchasedProductSerials } from '../../services/product-serials.js';
import { enqueueInventoryLotSnapshotsInTransaction } from '../../services/inventory-lots/index.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import type { ReturnPurchaseInput } from '../../trpc/schemas/purchases.js';
import { buildReturnedPurchaseNotes, getInventoryBalanceStateForSite } from './helpers.js';
import { getPurchaseRecord } from './purchase-read.js';
import { resolvePurchaseReturnItems } from './resolveItems.js';
import type { CriticalPurchaseContext } from './types.js';
import { returnPurchaseItemLots } from './lots.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';

export async function returnPurchase(ctx: CriticalPurchaseContext, input: ReturnPurchaseInput) {
  const existing = await ctx.db
    .select()
    .from(purchases)
    .where(and(eq(purchases.id, input.id), eq(purchases.tenantId, ctx.tenantId)))
    .get();

  if (!existing) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
  }

  if (existing.status === 'voided') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Voided purchases cannot be returned',
    });
  }

  if (existing.status === 'returned') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Purchase has already been fully returned',
    });
  }

  if (existing.status !== 'completed' && existing.status !== 'partial_returned') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Only completed purchases can be returned',
    });
  }

  const clock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const now = clock.nowIso;
  const purchaseReturnId = nanoid();
  const fiscalPreconditions = await loadPurchaseFiscalPreconditions(ctx.db, ctx.tenantId);
  let wakeFiscalWorker = false;
  const result = ctx.db.transaction(
    tx => {
      assertTenantBusinessClockCurrent(tx, ctx.tenantId, clock);
      // Re-read every mutable input while holding the SQLite writer
      // reservation. Two callers must not both observe the same remaining
      // return quantity or the same site balance.
      const current = tx
        .select()
        .from(purchases)
        .where(and(eq(purchases.id, input.id), eq(purchases.tenantId, ctx.tenantId)))
        .get();
      if (!current) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
      }
      if (current.status === 'voided') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Voided purchases cannot be returned',
        });
      }
      if (current.status === 'returned') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Purchase has already been fully returned',
        });
      }
      if (current.status !== 'completed' && current.status !== 'partial_returned') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Only completed purchases can be returned',
        });
      }

      const resolvedReturn = resolvePurchaseReturnItems(tx, ctx.tenantId, input.id, input.items);
      const productIds = [...new Set(resolvedReturn.rows.map(item => item.productId))];
      const currentProducts = tx
        .select({ id: products.id, name: products.name, sku: products.sku })
        .from(products)
        .where(and(eq(products.tenantId, ctx.tenantId), inArray(products.id, productIds)))
        .all();
      const productById = new Map(currentProducts.map(product => [product.id, product]));
      const unitIds = [...new Set(resolvedReturn.rows.map(item => item.unitId))];
      const currentUnits = unitIds.length
        ? tx
            .select({ id: units.id, standardCode: units.standardCode })
            .from(units)
            .where(and(eq(units.tenantId, ctx.tenantId), inArray(units.id, unitIds)))
            .all()
        : [];
      const unitById = new Map(currentUnits.map(unit => [unit.id, unit]));
      // Read stock after acquiring the writer reservation. The mutable maps
      // keep repeated products coherent within this return.
      const tenantStockState = getProductStockTotals(tx, ctx.tenantId, productIds);
      const siteBalanceState = getInventoryBalanceStateForSite(
        tx,
        ctx.tenantId,
        current.siteId,
        productIds
      );
      const nextSyncVersion = (current.syncVersion ?? 0) + 1;
      const nextStatus =
        resolvedReturn.totalFullyReturnedItems === resolvedReturn.totalItemCount
          ? 'returned'
          : 'partial_returned';

      tx.insert(purchaseReturns)
        .values({
          id: purchaseReturnId,
          tenantId: ctx.tenantId,
          purchaseId: input.id,
          returnAmount: resolvedReturn.returnAmount,
          reason: input.reason,
          createdBy: ctx.user!.id,
          syncStatus: 'pending',
          syncVersion: 1,
          createdAt: now,
          updatedAt: now,
        })
        .run();

      const mutatedLotIds: string[] = [];
      const returnedValues = new Map<string, ReturnType<typeof freezePurchaseValue>>();
      for (const item of resolvedReturn.rows) {
        let valueDelta: InventoryValueDelta | null = null;
        const product = productById.get(item.productId);

        if (!product) {
          throw new TRPCError({
            code: 'NOT_FOUND',
            message: `Product ${item.productId} was not found while returning the purchase`,
          });
        }

        const previousStock = tenantStockState.get(item.productId) ?? 0;
        const currentSiteBalance = siteBalanceState.get(item.productId) ?? 0;

        // The purchase site's balance is the authoritative constraint (you can
        // only reverse stock that is physically at that site). Check it first;
        // the tenant-wide total is Σ(all sites) ≥ this site, so it can only fail
        // when the site already has — it stays as a defensive secondary guard.
        if (currentSiteBalance + QUANTITY_EPSILON < item.normalizedQuantity) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: `Cannot return purchase items because the purchase site only has ${currentSiteBalance} units available`,
          });
        }

        if (previousStock + QUANTITY_EPSILON < item.normalizedQuantity) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: `Cannot return purchase items because product "${product.name}" only has ${previousStock} units in stock`,
          });
        }

        const newStock = roundQuantity(previousStock - item.normalizedQuantity, 12);
        const newSiteBalance = roundQuantity(
          settleDebitedBalance(currentSiteBalance, item.normalizedQuantity),
          12
        );
        tenantStockState.set(item.productId, newStock);
        siteBalanceState.set(item.productId, newSiteBalance);

        tx.insert(purchaseReturnItems)
          .values({
            id: item.id,
            purchaseReturnId,
            purchaseItemId: item.purchaseItemId,
            productId: item.productId,
            quantity: item.quantity,
            unitId: item.unitId,
            unitEquivalence: item.unitEquivalence,
            costPerUnit: item.costPerUnit,
            baseUnitCost: item.baseUnitCost,
            total: item.total,
          })
          .run();

        if (item.tracksSerials) {
          returnPurchasedProductSerials(tx as unknown as typeof ctx.db, {
            tenantId: ctx.tenantId,
            siteId: current.siteId,
            purchaseItemId: item.purchaseItemId,
            productId: item.productId,
            serialIds: item.serialIds,
            onValue: value => {
              valueDelta = { inventoryValue: -value, cogsValue: -value };
            },
            quantity: item.normalizedQuantity,
            now,
            syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
          });
        }
        if (item.tracksLots) {
          mutatedLotIds.push(
            ...returnPurchaseItemLots(tx as unknown as typeof ctx.db, {
              tenantId: ctx.tenantId,
              siteId: current.siteId,
              purchaseReturnItemId: item.id,
              productId: item.productId,
              allocations: item.lotAllocations,
              onValue: value => {
                valueDelta = { inventoryValue: -value, cogsValue: -value };
              },
              now,
              businessDate: clock.businessDate,
              actorId: ctx.user.id,
              syncContext: {
                tenantId: ctx.tenantId,
                envelope: ctx.envelope,
                deviceId: ctx.deviceId,
              },
            })
          );
        }

        const frozen = item.tracksLots || item.tracksSerials ? null : item.frozenValue;
        const valuation = frozen ? readProductValuation(tx, ctx.tenantId, item.productId) : null;
        applyInventoryBalanceDelta(tx, {
          ...(frozen && valuation
            ? {
                valueDelta: planReceiptReversal(
                  valuation,
                  roundQuantity(currentSiteBalance - newSiteBalance, 12),
                  frozen
                ),
              }
            : {}),
          tenantId: ctx.tenantId,
          siteId: current.siteId,
          productId: item.productId,
          // The guard above tolerates a debit overshooting the balance by up to
          // QUANTITY_EPSILON, but applyInventoryBalanceDelta only checks that
          // the delta is finite. Passing the raw quantity therefore persists a
          // small negative site balance that nothing ever clears, and leaves
          // the row disagreeing with newSiteBalance, which is already the
          // settled remainder. Derive the delta from it instead.
          delta: newSiteBalance - currentSiteBalance,
          onValueDelta: value => {
            if (value) valueDelta = value;
          },
          initialOnHandIfMissing: currentSiteBalance,
          serialAware: item.tracksSerials,
          now,
        });
        syncCatalogCostFromPools(tx, ctx.tenantId, item.productId, now);

        const frozenValue = freezePurchaseValue(valueDelta, -1);
        returnedValues.set(item.id, frozenValue);
        tx.update(purchaseReturnItems)
          .set(frozenValue)
          .where(
            and(
              eq(purchaseReturnItems.id, item.id),
              eq(purchaseReturnItems.purchaseReturnId, purchaseReturnId)
            )
          )
          .run();
        tx.insert(inventoryMovements)
          .values({
            id: nanoid(),
            tenantId: ctx.tenantId,
            productId: item.productId,
            siteId: current.siteId,
            type: 'return',
            inventoryValueDeltaCents: -frozenValue.inventoryValueCents,
            cogsValueDeltaCents: -frozenValue.cogsValueCents,
            quantity: -item.normalizedQuantity,
            previousStock,
            newStock,
            reference: purchaseReturnId,
            notes: `Returned purchase ${current.purchaseNumber}`,
            createdBy: ctx.user!.id,
            syncStatus: 'pending',
            syncVersion: 1,
            createdAt: now,
          })
          .run();
      }

      const expectedSyncVersion =
        current.syncVersion === null
          ? isNull(purchases.syncVersion)
          : eq(purchases.syncVersion, current.syncVersion);
      const updated = tx
        .update(purchases)
        .set({
          status: nextStatus,
          notes: buildReturnedPurchaseNotes(current.notes, input.reason),
          updatedAt: now,
          syncStatus: 'pending',
          syncVersion: nextSyncVersion,
        })
        .where(
          and(
            eq(purchases.id, input.id),
            eq(purchases.tenantId, ctx.tenantId),
            eq(purchases.status, current.status),
            expectedSyncVersion,
            eq(purchases.updatedAt, current.updatedAt)
          )
        )
        .run();
      if (updated.changes !== 1) {
        throw new TRPCError({
          code: 'CONFLICT',
          message: 'The purchase changed while its return was being recorded',
        });
      }

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'purchase.return',
        resourceType: 'purchase',
        resourceId: input.id,
        before: {
          status: current.status,
          purchaseNumber: current.purchaseNumber,
          total: current.total,
        },
        after: {
          status: nextStatus,
          returnId: purchaseReturnId,
          returnAmount: resolvedReturn.returnAmount,
        },
        metadata: {
          siteId: current.siteId,
          lineCount: resolvedReturn.rows.length,
          ...(input.reason ? { reason: input.reason } : {}),
        },
        operationId: ctx.envelope.operationId,
      });

      const syncContext = { ...ctx, db: tx as unknown as typeof ctx.db };
      for (const item of resolvedReturn.rows) {
        enqueueSyncInTransaction(syncContext, {
          entityType: 'purchase_return_items',
          entityId: item.id,
          operation: 'create',
          data: {
            id: item.id,
            purchaseReturnId,
            purchaseItemId: item.purchaseItemId,
            productId: item.productId,
            quantity: item.quantity,
            unitId: item.unitId,
            total: item.total,
            lots: item.lotAllocations,
            ...returnedValues.get(item.id),
          },
        });
      }
      enqueueSyncInTransaction(syncContext, {
        entityType: 'purchase_returns',
        entityId: purchaseReturnId,
        operation: 'create',
        data: {
          id: purchaseReturnId,
          purchaseId: input.id,
          returnAmount: resolvedReturn.returnAmount,
          reason: input.reason ?? null,
        },
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'purchases',
        entityId: input.id,
        operation: 'update',
        data: {
          id: input.id,
          status: nextStatus,
          reason: input.reason ?? null,
          returnId: purchaseReturnId,
        },
      });
      enqueueInventoryLotSnapshotsInTransaction(syncContext, mutatedLotIds, {
        purchaseId: input.id,
        purchaseReturnId,
        source: 'supplier_return',
      });

      const dseOutcome = handlePurchaseDseOnReturnOrVoidInTx(tx, {
        preconditions: fiscalPreconditions,
        tenantId: ctx.tenantId,
        userId: ctx.user.id,
        purchaseId: input.id,
        siteId: current.siteId,
        providerId: current.providerId,
        mode:
          current.status === 'completed' && nextStatus === 'returned'
            ? 'full_return'
            : 'partial_return',
        sourceId: purchaseReturnId,
        reason: input.reason,
        requestedAt: now,
        items: resolvedReturn.rows.map(item => ({
          productId: item.productId,
          productName: productById.get(item.productId)?.name ?? item.productId,
          productSku: productById.get(item.productId)?.sku ?? null,
          unitStandardCode: unitById.get(item.unitId)?.standardCode ?? null,
          quantity: item.quantity,
          costPerUnit: item.costPerUnit,
          total: item.total,
        })),
      });
      wakeFiscalWorker = dseOutcome.wakeWorker;

      const result = getPurchaseRecord(tx as unknown as typeof ctx.db, ctx.tenantId, input.id);
      ctx.completeInTransaction(tx as unknown as typeof ctx.db, result);
      return result;
    },
    { behavior: 'immediate' }
  );

  if (wakeFiscalWorker) {
    getDefaultFiscalWorker()
      ?.tickOnce(ctx.tenantId)
      .catch(() => {
        /* swallow */
      });
  }
  return result;
}
