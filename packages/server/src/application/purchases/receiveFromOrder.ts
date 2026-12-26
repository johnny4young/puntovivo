import { inventoryValueGuard } from '../../services/inventory-value-errors.js';
import { toInventoryCents } from '../../services/inventory-valuation.js';
import {
  readProductValuation,
  syncCatalogCostFromPools,
} from '../../services/product-valuation.js';
import { prepareProductReceipt } from '../../services/rebase-product-valuation.js';
/**
 * Receive a purchase against an existing order (full or partial receipt).
 *
 * extracted from the former monolithic `trpc/routers/purchases.ts`
 * during the megafile decomposition. The order lookup + status guards + the
 * receive transaction (stock-in per line + order status transition) relocate
 * verbatim; the tRPC procedure adapts its context and calls this use-case.
 *
 * @module application/purchases/receiveFromOrder
 */
import { TRPCError } from '@trpc/server';
import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, isNull, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import {
  inventoryMovements,
  orders,
  products,
  providers,
  purchaseItems,
  purchases,
  sites,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import {
  applyInventoryBalanceDelta,
  ensurePrimaryInventoryBalanceSnapshot,
} from '../../services/inventory-balances.js';
import { receiveProductSerialUnits } from '../../services/product-serials.js';
import { enqueueInventoryLotSnapshotsInTransaction } from '../../services/inventory-lots/index.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { allocateNextSequential } from '../../services/sequential-allocation.js';
import type { CreatePurchaseFromOrderInput } from '../../trpc/schemas/purchases.js';
import { getInventoryBalanceStateForSite, getPurchaseSequentialContext } from './helpers.js';
import { getPurchaseRecord } from './purchase-read.js';
import { resolveOrderReceiptItems } from './resolveItems.js';
import type { CriticalPurchaseContext } from './types.js';
import { receivePurchaseItemLots } from './lots.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';

export async function createPurchaseFromOrder(
  ctx: CriticalPurchaseContext,
  input: CreatePurchaseFromOrderInput
) {
  const orderRecord = await ctx.db
    .select({
      id: orders.id,
      providerId: orders.providerId,
      providerName: providers.name,
      siteId: orders.siteId,
      siteName: sites.name,
      orderNumber: orders.orderNumber,
      notes: orders.notes,
      status: orders.status,
      syncVersion: orders.syncVersion,
    })
    .from(orders)
    .innerJoin(
      providers,
      and(eq(orders.providerId, providers.id), eq(providers.tenantId, ctx.tenantId))
    )
    .innerJoin(sites, and(eq(orders.siteId, sites.id), eq(sites.tenantId, ctx.tenantId)))
    .where(and(eq(orders.id, input.orderId), eq(orders.tenantId, ctx.tenantId)))
    .get();

  if (!orderRecord) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Order not found' });
  }

  if (orderRecord.status === 'draft') {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'ORDER_DRAFT_INVALID_STATUS',
      message: 'A purchase-order draft must be submitted before stock can be received',
      details: { status: orderRecord.status },
    });
  }

  if (orderRecord.status === 'voided') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Voided orders cannot be received',
    });
  }

  if (orderRecord.status === 'received') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Order has already been fully received',
    });
  }

  const clock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const now = clock.nowIso;
  const purchaseId = nanoid();
  const sequentialContext = await getPurchaseSequentialContext(
    ctx.db,
    ctx.tenantId,
    orderRecord.siteId
  );
  const nextOrderSyncVersion = (orderRecord.syncVersion ?? 0) + 1;

  return ctx.db.transaction(
    tx => {
      assertTenantBusinessClockCurrent(tx, ctx.tenantId, clock);
      const transactionOrder = tx
        .select({ status: orders.status, syncVersion: orders.syncVersion })
        .from(orders)
        .where(and(eq(orders.id, input.orderId), eq(orders.tenantId, ctx.tenantId)))
        .get();
      if (
        !transactionOrder ||
        transactionOrder.status !== orderRecord.status ||
        transactionOrder.syncVersion !== orderRecord.syncVersion
      ) {
        throw new TRPCError({
          code: 'CONFLICT',
          message: 'Order changed while this receipt was waiting for the inventory writer',
        });
      }

      // Remaining quantities, product tracking and lot requirements are read
      // after SQLite reserves the writer. A concurrent receipt or catalog edit
      // can no longer change their meaning between validation and persistence.
      const resolvedItems = resolveOrderReceiptItems(
        tx as unknown as typeof ctx.db,
        ctx.tenantId,
        input.orderId,
        input.items
      );
      const subtotal = resolvedItems.subtotal;
      const total = subtotal;
      const baseUnitsReceived = resolvedItems.rows.reduce(
        (sum, row) => roundQuantity(sum + row.normalizedQuantity, 12),
        0
      );
      const productIds = [...new Set(resolvedItems.rows.map(row => row.productId))];
      const nextOrderStatus =
        resolvedItems.totalFullyReceivedItems === resolvedItems.totalItemCount
          ? 'received'
          : 'partial_received';

      // Claim the exact order snapshot before any inventory or purchase write.
      // The versioned transition is the authoritative header guard so two
      // receivers cannot both credit stock from the same pending quantity.
      const claimedOrder = tx
        .update(orders)
        .set({
          status: nextOrderStatus,
          updatedAt: now,
          syncStatus: 'pending',
          syncVersion: nextOrderSyncVersion,
        })
        .where(
          and(
            eq(orders.id, input.orderId),
            eq(orders.tenantId, ctx.tenantId),
            eq(orders.status, orderRecord.status),
            orderRecord.syncVersion === null
              ? isNull(orders.syncVersion)
              : eq(orders.syncVersion, orderRecord.syncVersion)
          )
        )
        .run();
      if (claimedOrder.changes !== 1) {
        throw new TRPCError({
          code: 'CONFLICT',
          message: 'Order changed while this receipt was being recorded',
        });
      }

      const productStockState = resolvedItems.productStockState;
      const siteBalanceState = getInventoryBalanceStateForSite(
        tx as unknown as typeof ctx.db,
        ctx.tenantId,
        orderRecord.siteId,
        productIds
      );

      const purchaseNumber = allocateNextSequential(tx, {
        tenantId: ctx.tenantId,
        sequentialId: sequentialContext.id,
        updatedAt: now,
      }).number;

      tx.insert(purchases)
        .values({
          id: purchaseId,
          tenantId: ctx.tenantId,
          purchaseNumber,
          providerId: orderRecord.providerId,
          orderId: input.orderId,
          siteId: orderRecord.siteId,
          status: 'completed',
          subtotal,
          total,
          notes: `${orderRecord.notes ? `${orderRecord.notes} | ` : ''}${input.notes ? `${input.notes} | ` : ''}Received from order ${orderRecord.orderNumber}`,
          documentType: input.documentType ?? null,
          documentNumber: input.documentNumber ?? null,
          createdBy: ctx.user!.id,
          syncStatus: 'pending',
          syncVersion: 1,
          createdAt: now,
          updatedAt: now,
        })
        .run();

      const mutatedLotIds: string[] = [];
      for (const row of resolvedItems.rows) {
        const receiptValueCents = inventoryValueGuard(
          () => toInventoryCents(row.total),
          row.tracksLots ? 'LOT_COST_INVALID' : 'INVENTORY_VALUE_INVALID'
        );
        tx.insert(purchaseItems)
          .values({
            id: row.id,
            purchaseId,
            productId: row.productId,
            sourceOrderItemId: row.sourceOrderItemId,
            quantity: row.quantity,
            unitId: row.unitId,
            unitEquivalence: row.unitEquivalence,
            costPerUnit: row.costPerUnit,
            baseUnitCost: row.baseUnitCost,
            total: row.total,
            inventoryValueCents: receiptValueCents,
            cogsValueCents: receiptValueCents,
          })
          .run();

        if (row.tracksSerials) {
          receiveProductSerialUnits(tx as unknown as typeof ctx.db, {
            tenantId: ctx.tenantId,
            siteId: orderRecord.siteId,
            productId: row.productId,
            serialNumbers: row.serialNumbers,
            unitCost: row.baseUnitCost,
            totalCost: row.total,
            warrantyExpiresAt: null,
            notes: `Purchase ${purchaseNumber} · order ${orderRecord.orderNumber}`,
            sourcePurchaseItemId: row.id,
            now,
            syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
          });
        }
        if (row.tracksLots) {
          mutatedLotIds.push(
            ...receivePurchaseItemLots(tx as unknown as typeof ctx.db, {
              tenantId: ctx.tenantId,
              siteId: orderRecord.siteId,
              purchaseItemId: row.id,
              productId: row.productId,
              lotReceipts: row.lotReceipts,
              baseUnitCost: row.baseUnitCost,
              totalCost: row.total,
              purchaseNumber,
              now,
              businessDate: clock.businessDate,
              providerId: orderRecord.providerId,
              actorId: ctx.user.id,
              syncContext: {
                tenantId: ctx.tenantId,
                envelope: ctx.envelope,
                deviceId: ctx.deviceId,
              },
            })
          );
        }

        const previousStock = productStockState.get(row.productId) ?? 0;
        const newStock = roundQuantity(previousStock + row.normalizedQuantity, 12);
        const previousSiteBalance = siteBalanceState.get(row.productId) ?? 0;
        const newSiteBalance = roundQuantity(previousSiteBalance + row.normalizedQuantity, 12);
        productStockState.set(row.productId, newStock);
        siteBalanceState.set(row.productId, newSiteBalance);

        ensurePrimaryInventoryBalanceSnapshot(tx, {
          tenantId: ctx.tenantId,
          productId: row.productId,
          now,
        });

        const valuationBefore = readProductValuation(tx, ctx.tenantId, row.productId);

        // Stock is no longer a product column — it is applied to
        // inventory_balances below. Persist only the cost baseline here.
        tx.update(products)
          .set({
            cost: row.baseUnitCost,
            initialCost: row.baseUnitCost,
            ...(row.baseUnitCost > 0 ? { zeroCostConfirmed: false } : {}),
            // Catalog forms must reject prices read before this receipt changed the basis.
            version: sql`${products.version} + CASE WHEN ${products.cost} IS NOT ${row.baseUnitCost} OR ${products.initialCost} IS NOT ${row.baseUnitCost} THEN 1 ELSE 0 END`,
            syncStatus: 'pending',
            syncVersion: sql`${products.syncVersion} + 1`,
            updatedAt: now,
          })
          .where(and(eq(products.id, row.productId), eq(products.tenantId, ctx.tenantId)))
          .run();

        prepareProductReceipt(tx, {
          before: valuationBefore,
          receipt: {
            quantity: row.normalizedQuantity,
            value: row.total,
            basis: { inventory: row.baseUnitCost, cogs: row.baseUnitCost },
          },
          actorId: ctx.user.id,
          source: 'order_receipt',
          referenceId: purchaseId,
          operationId: ctx.envelope.operationId,
        });

        applyInventoryBalanceDelta(tx, {
          tenantId: ctx.tenantId,
          siteId: orderRecord.siteId,
          productId: row.productId,
          delta: row.normalizedQuantity,
          valueDelta: { inventoryValue: row.total, cogsValue: row.total },
          initialOnHandIfMissing: previousSiteBalance,
          serialAware: row.tracksSerials,
          now,
        });
        syncCatalogCostFromPools(tx, ctx.tenantId, row.productId, now);

        tx.insert(inventoryMovements)
          .values({
            id: nanoid(),
            tenantId: ctx.tenantId,
            productId: row.productId,
            siteId: orderRecord.siteId,
            type: 'purchase',
            inventoryValueDeltaCents: receiptValueCents,
            cogsValueDeltaCents: receiptValueCents,
            quantity: row.normalizedQuantity,
            previousStock,
            newStock,
            reference: purchaseId,
            notes: `Purchase ${purchaseNumber} · received from order ${orderRecord.orderNumber}`,
            createdBy: ctx.user!.id,
            syncStatus: 'pending',
            syncVersion: 1,
            createdAt: now,
          })
          .run();
      }

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'purchase.receive',
        resourceType: 'purchase',
        resourceId: purchaseId,
        before: null,
        after: {
          status: 'completed',
          purchaseNumber,
          total,
          lineCount: resolvedItems.rows.length,
          baseUnitsReceived,
        },
        metadata: {
          providerId: orderRecord.providerId,
          siteId: orderRecord.siteId,
          siteName: orderRecord.siteName,
          source: 'order',
          orderId: input.orderId,
          orderNumber: orderRecord.orderNumber,
        },
        operationId: ctx.envelope.operationId,
      });

      // Same receipt-evidence rule as the direct path: the supporting
      // document's identity is recorded when the operator supplies it.
      if (input.documentType !== undefined || input.documentNumber !== undefined) {
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user.id,
          action: 'purchase.document_updated',
          resourceType: 'purchase',
          resourceId: purchaseId,
          before: null,
          after: {
            documentType: input.documentType ?? null,
            documentNumber: input.documentNumber ?? null,
          },
          operationId: ctx.envelope.operationId,
        });
      }

      const syncContext = { ...ctx, db: tx as unknown as typeof ctx.db };
      enqueueSyncInTransaction(syncContext, {
        entityType: 'purchases',
        entityId: purchaseId,
        operation: 'create',
        data: {
          id: purchaseId,
          purchaseNumber,
          providerId: orderRecord.providerId,
          orderId: input.orderId,
          total,
          siteId: orderRecord.siteId,
          documentType: input.documentType ?? null,
          documentNumber: input.documentNumber ?? null,
        },
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'orders',
        entityId: input.orderId,
        operation: 'update',
        data: {
          id: input.orderId,
          status: nextOrderStatus,
          receivedPurchaseId: purchaseId,
        },
      });
      enqueueInventoryLotSnapshotsInTransaction(syncContext, mutatedLotIds, {
        purchaseId,
        purchaseNumber,
        orderId: input.orderId,
        source: 'order',
      });

      const result = getPurchaseRecord(tx as unknown as typeof ctx.db, ctx.tenantId, purchaseId);
      ctx.completeInTransaction(tx as unknown as typeof ctx.db, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}
