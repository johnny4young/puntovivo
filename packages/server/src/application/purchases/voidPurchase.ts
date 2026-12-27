import {
  planReceiptReversal,
  readProductValuation,
  type InventoryValueDelta,
  syncCatalogCostFromPools,
} from '../../services/product-valuation.js';
import { freezePurchaseValue, frozenReceiptSlice } from './values.js';
/**
 * Void a completed purchase, reversing destination-site stock.
 *
 * extracted from the former monolithic `trpc/routers/purchases.ts`
 * during the megafile decomposition. The status guards + the void
 * transaction (per-item stock reversal + the in-transaction `writeAuditLog`,
 * ) relocate verbatim; the tRPC procedure adapts its context and
 * calls this use-case.
 *
 * @module application/purchases/voidPurchase
 */
import { TRPCError } from '@trpc/server';
import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, inArray, isNull, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import {
  inventoryMovements,
  orderItems,
  orders,
  products,
  purchaseItemLots,
  purchaseItems,
  purchases,
  units,
} from '../../db/schema.js';
import { getDefaultFiscalWorker } from '../../services/fiscal/fiscal-worker.js';
import { loadPurchaseFiscalPreconditions } from '../../services/fiscal/orchestrator.js';
import { handlePurchaseDseOnReturnOrVoidInTx } from './supportDocument.js';
import { findLinkedPayableInvoiceId } from '../provider-payables/findLinkedPayableInvoiceId.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { QUANTITY_EPSILON, settleDebitedBalance } from '../../lib/quantity.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import {
  applyInventoryBalanceDelta,
  getProductStockTotals,
} from '../../services/inventory-balances.js';
import { assertAggregateStockMutationAllowed } from '../../services/products/lot-tracking.js';
import { returnPurchasedProductSerials } from '../../services/product-serials.js';
import {
  assertLotTrackingMatchesProvenance,
  enqueueInventoryLotSnapshotsInTransaction,
} from '../../services/inventory-lots/index.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import type { VoidPurchaseInput } from '../../trpc/schemas/purchases.js';
import {
  buildVoidedPurchaseNotes,
  getInventoryBalanceStateForSite,
  getNormalizedPurchaseQuantity,
} from './helpers.js';
import { getPurchaseRecord } from './purchase-read.js';
import type { CriticalPurchaseContext } from './types.js';
import { voidPurchaseItemLots } from './lots.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';

export async function voidPurchase(ctx: CriticalPurchaseContext, input: VoidPurchaseInput) {
  const existing = await ctx.db
    .select()
    .from(purchases)
    .where(and(eq(purchases.id, input.id), eq(purchases.tenantId, ctx.tenantId)))
    .get();

  if (!existing) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
  }

  if (existing.status === 'voided') {
    throw new TRPCError({ code: 'BAD_REQUEST', message: 'Purchase is already voided' });
  }

  if (existing.status !== 'completed') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Only completed purchases can be voided',
    });
  }

  const clock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const now = clock.nowIso;
  const fiscalPreconditions = await loadPurchaseFiscalPreconditions(ctx.db, ctx.tenantId);
  let wakeFiscalWorker = false;

  const result = ctx.db.transaction(
    tx => {
      assertTenantBusinessClockCurrent(tx, ctx.tenantId, clock);
      // Serialize the status and stock snapshot with every competing return,
      // sale or second void. Preflight above remains useful for fast errors;
      // this transaction-local read is authoritative.
      const current = tx
        .select()
        .from(purchases)
        .where(and(eq(purchases.id, input.id), eq(purchases.tenantId, ctx.tenantId)))
        .get();
      if (!current) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
      }
      if (current.status === 'voided') {
        throw new TRPCError({ code: 'BAD_REQUEST', message: 'Purchase is already voided' });
      }
      if (current.status !== 'completed') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Only completed purchases can be voided',
        });
      }

      const linkedInvoiceId = findLinkedPayableInvoiceId(tx, ctx.tenantId, input.id);
      if (linkedInvoiceId) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PURCHASE_VOID_PAYABLE_LINKED',
          message: 'Cannot void a purchase linked to a supplier payable invoice',
          details: { purchaseId: input.id, invoiceId: linkedInvoiceId },
        });
      }

      const purchaseLineItems = tx
        .select({
          id: purchaseItems.id,
          productId: purchaseItems.productId,
          unitId: purchaseItems.unitId,
          quantity: purchaseItems.quantity,
          unitEquivalence: purchaseItems.unitEquivalence,
          costPerUnit: purchaseItems.costPerUnit,
          total: purchaseItems.total,
          inventoryValueCents: purchaseItems.inventoryValueCents,
          cogsValueCents: purchaseItems.cogsValueCents,
        })
        .from(purchaseItems)
        .where(eq(purchaseItems.purchaseId, input.id))
        .all();
      if (purchaseLineItems.length === 0) {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Cannot void a purchase without line items',
        });
      }

      const productIds = [...new Set(purchaseLineItems.map(item => item.productId))];
      const currentProducts = tx
        .select({
          id: products.id,
          name: products.name,
          sku: products.sku,
          tracksLots: products.tracksLots,
          tracksSerials: products.tracksSerials,
          catalogType: products.catalogType,
        })
        .from(products)
        .where(and(eq(products.tenantId, ctx.tenantId), inArray(products.id, productIds)))
        .all();
      const productById = new Map(currentProducts.map(product => [product.id, product]));
      const unitIds = [...new Set(purchaseLineItems.map(item => item.unitId))];
      const currentUnits = unitIds.length
        ? tx
            .select({ id: units.id, standardCode: units.standardCode })
            .from(units)
            .where(and(eq(units.tenantId, ctx.tenantId), inArray(units.id, unitIds)))
            .all()
        : [];
      const unitById = new Map(currentUnits.map(unit => [unit.id, unit]));
      const purchaseItemIds = purchaseLineItems.map(item => item.id);
      const lotProvenanceItemIds = new Set(
        tx
          .select({ purchaseItemId: purchaseItemLots.purchaseItemId })
          .from(purchaseItemLots)
          .where(
            and(
              eq(purchaseItemLots.tenantId, ctx.tenantId),
              inArray(purchaseItemLots.purchaseItemId, purchaseItemIds)
            )
          )
          .all()
          .map(row => row.purchaseItemId)
      );
      const tenantStockState = getProductStockTotals(tx, ctx.tenantId, productIds);
      const siteBalanceState = getInventoryBalanceStateForSite(
        tx,
        ctx.tenantId,
        current.siteId,
        productIds
      );
      const mutatedLotIds: string[] = [];

      for (const item of purchaseLineItems) {
        let valueDelta: InventoryValueDelta | null = null;
        const normalizedQuantity = getNormalizedPurchaseQuantity(
          item.quantity,
          item.unitEquivalence
        );
        const product = productById.get(item.productId);

        if (!product) {
          throw new TRPCError({
            code: 'NOT_FOUND',
            message: `Product ${item.productId} was not found while voiding the purchase`,
          });
        }

        assertLotTrackingMatchesProvenance({
          tracksLots: product.tracksLots,
          hasLotProvenance: lotProvenanceItemIds.has(item.id),
          referenceId: item.id,
        });

        if (!product.tracksSerials && !product.tracksLots) {
          assertAggregateStockMutationAllowed({
            tracksLots: product.tracksLots,
            tracksSerials: false,
            catalogType: product.catalogType,
            delta: -normalizedQuantity,
          });
        }

        const previousStock = tenantStockState.get(item.productId) ?? 0;
        const currentSiteBalance = siteBalanceState.get(item.productId) ?? 0;

        // The purchase site's balance is the authoritative constraint (you can
        // only reverse stock that is physically at that site). Check it first;
        // the tenant-wide total is Σ(all sites) ≥ this site, so the tenant guard
        // below stays only as a defensive secondary check.
        if (currentSiteBalance + QUANTITY_EPSILON < normalizedQuantity) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: `Cannot void purchase because the purchase site only has ${currentSiteBalance} units in stock`,
          });
        }

        if (previousStock + QUANTITY_EPSILON < normalizedQuantity) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: `Cannot void purchase because product "${product.name}" only has ${previousStock} units in stock`,
          });
        }

        const newStock = roundQuantity(previousStock - normalizedQuantity, 12);
        const newSiteBalance = roundQuantity(
          settleDebitedBalance(currentSiteBalance, normalizedQuantity),
          12
        );
        tenantStockState.set(item.productId, newStock);
        siteBalanceState.set(item.productId, newSiteBalance);

        if (product.tracksSerials) {
          returnPurchasedProductSerials(tx as unknown as typeof ctx.db, {
            tenantId: ctx.tenantId,
            siteId: current.siteId,
            purchaseItemId: item.id,
            productId: item.productId,
            quantity: normalizedQuantity,
            onValue: value => {
              valueDelta = { inventoryValue: -value, cogsValue: -value };
            },
            now,
            syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
          });
        }
        if (product.tracksLots) {
          mutatedLotIds.push(
            ...voidPurchaseItemLots(tx as unknown as typeof ctx.db, {
              tenantId: ctx.tenantId,
              siteId: current.siteId,
              purchaseItemId: item.id,
              productId: item.productId,
              expectedBaseQuantity: normalizedQuantity,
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

        const debit = roundQuantity(currentSiteBalance - newSiteBalance, 12);
        const frozen =
          product.tracksLots || product.tracksSerials
            ? null
            : frozenReceiptSlice({ ...item, quantity: normalizedQuantity }, 0, normalizedQuantity);
        const valuation = frozen ? readProductValuation(tx, ctx.tenantId, item.productId) : null;
        applyInventoryBalanceDelta(tx, {
          ...(frozen && valuation
            ? { valueDelta: planReceiptReversal(valuation, debit, frozen) }
            : {}),
          onValueDelta: value => {
            if (value) valueDelta = value;
          },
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
          initialOnHandIfMissing: currentSiteBalance,
          serialAware: product.tracksSerials,
          now,
        });
        syncCatalogCostFromPools(tx, ctx.tenantId, item.productId, now);

        const frozenValue = freezePurchaseValue(valueDelta, -1);
        tx.insert(inventoryMovements)
          .values({
            id: nanoid(),
            tenantId: ctx.tenantId,
            productId: item.productId,
            siteId: current.siteId,
            type: 'return',
            inventoryValueDeltaCents: -frozenValue.inventoryValueCents,
            cogsValueDeltaCents: -frozenValue.cogsValueCents,
            quantity: -normalizedQuantity,
            previousStock,
            newStock,
            reference: input.id,
            notes: `Voided purchase ${current.purchaseNumber}`,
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
          status: 'voided',
          notes: buildVoidedPurchaseNotes(current.notes, input.reason),
          updatedAt: now,
          syncStatus: 'pending',
          syncVersion: (current.syncVersion ?? 0) + 1,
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
          message: 'The purchase changed while it was being voided',
        });
      }

      // Recompute linked purchase-order receipt status so voided receipts can be re-received.
      let revertedOrderStatus: 'submitted' | 'partial_received' | 'received' | null = null;
      if (current.orderId) {
        const linkedOrder = tx
          .select({
            id: orders.id,
            status: orders.status,
            syncVersion: orders.syncVersion,
          })
          .from(orders)
          .where(and(eq(orders.id, current.orderId), eq(orders.tenantId, ctx.tenantId)))
          .get();
        if (
          linkedOrder &&
          (linkedOrder.status === 'received' || linkedOrder.status === 'partial_received')
        ) {
          const orderLines = tx
            .select({ id: orderItems.id, quantity: orderItems.quantity })
            .from(orderItems)
            .where(eq(orderItems.orderId, linkedOrder.id))
            .all();
          const remainingReceipts = tx
            .select({
              sourceOrderItemId: purchaseItems.sourceOrderItemId,
              receivedQuantity: sql<number>`coalesce(sum(${purchaseItems.quantity}), 0)`,
            })
            .from(purchaseItems)
            .innerJoin(purchases, eq(purchaseItems.purchaseId, purchases.id))
            .where(
              and(
                eq(purchases.tenantId, ctx.tenantId),
                eq(purchases.orderId, linkedOrder.id),
                inArray(purchases.status, ['completed', 'partial_returned', 'returned'])
              )
            )
            .groupBy(purchaseItems.sourceOrderItemId)
            .all();
          const receivedByLine = new Map(
            remainingReceipts
              .filter(row => row.sourceOrderItemId)
              .map(row => [
                row.sourceOrderItemId as string,
                roundQuantity(row.receivedQuantity ?? 0, 12),
              ])
          );
          let hasAnyReceived = false;
          let fullyReceivedCount = 0;
          for (const line of orderLines) {
            const receivedQty = receivedByLine.get(line.id) ?? 0;
            if (receivedQty > QUANTITY_EPSILON) hasAnyReceived = true;
            if (receivedQty + QUANTITY_EPSILON >= line.quantity) fullyReceivedCount += 1;
          }
          const nextOrderStatus = !hasAnyReceived
            ? 'submitted'
            : orderLines.length > 0 && fullyReceivedCount === orderLines.length
              ? 'received'
              : 'partial_received';
          if (nextOrderStatus !== linkedOrder.status) {
            tx.update(orders)
              .set({
                status: nextOrderStatus,
                updatedAt: now,
                syncStatus: 'pending',
                syncVersion: (linkedOrder.syncVersion ?? 0) + 1,
              })
              .where(and(eq(orders.id, linkedOrder.id), eq(orders.tenantId, ctx.tenantId)))
              .run();
            revertedOrderStatus = nextOrderStatus;
          }
        }
      }

      // voiding a purchase reverses destination stock at the
      // receiving site and pushes the purchase row into `voided`. Audit row
      // is written inside the same transaction as the reversal so either
      // both land or neither does.
      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user!.id,
        action: 'purchase.void',
        resourceType: 'purchase',
        resourceId: input.id,
        before: {
          status: current.status,
          total: current.total,
          purchaseNumber: current.purchaseNumber,
        },
        after: { status: 'voided' },
        metadata: {
          ...(input.reason ? { reason: input.reason } : {}),
          siteId: current.siteId,
        },
        operationId: ctx.envelope.operationId,
      });

      enqueueSyncInTransaction(
        { ...ctx, db: tx as unknown as typeof ctx.db },
        {
          entityType: 'purchases',
          entityId: input.id,
          operation: 'update',
          data: { id: input.id, status: 'voided', reason: input.reason },
        }
      );
      if (current.orderId && revertedOrderStatus) {
        enqueueSyncInTransaction(
          { ...ctx, db: tx as unknown as typeof ctx.db },
          {
            entityType: 'orders',
            entityId: current.orderId,
            operation: 'update',
            data: {
              id: current.orderId,
              status: revertedOrderStatus,
              voidedPurchaseId: input.id,
            },
          }
        );
      }
      enqueueInventoryLotSnapshotsInTransaction(
        { ...ctx, db: tx as unknown as typeof ctx.db },
        mutatedLotIds,
        { purchaseId: input.id, source: 'purchase_void' }
      );

      const dseOutcome = handlePurchaseDseOnReturnOrVoidInTx(tx, {
        preconditions: fiscalPreconditions,
        tenantId: ctx.tenantId,
        userId: ctx.user.id,
        purchaseId: input.id,
        siteId: current.siteId,
        providerId: current.providerId,
        mode: 'void',
        sourceId: input.id,
        reason: input.reason,
        requestedAt: now,
        items: purchaseLineItems.map(item => ({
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
