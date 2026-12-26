/** serialized inventory receipt, availability and warranty lookup. */
import { addInventoryValues, toInventoryCents } from '../../services/inventory-valuation.js';
import { inventoryValueGuard } from '../../services/inventory-value-errors.js';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { inventoryMovements, products } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import {
  applyInventoryBalanceDelta,
  getProductStockTotal,
} from '../../services/inventory-balances.js';
import {
  listProductSerialUnits,
  lookupProductSerialWarranty,
  markProductSerialDefective,
  receiveProductSerialUnits,
} from '../../services/product-serials.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { assertCatalogStockMutationAllowed } from '../../services/products/lot-tracking.js';
import { canViewProductCost } from '../../services/products/product-read.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import { assertTenantSite } from '../../services/devices/authority/helpers.js';
import { router } from '../init.js';
import { asCriticalCommandContext } from '../middleware/commandEnvelope.js';
import { criticalCommandManagerOrAdminProcedure } from '../middleware/criticalCommand.js';
import { tenantProcedure } from '../middleware/tenant.js';
import { managerOrAdminProcedure } from '../middleware/roles.js';
import {
  listProductSerialsInput,
  lookupProductSerialInput,
  markProductSerialDefectiveInput,
  receiveProductSerialsInput,
} from '../schemas/productSerials.js';

export const productSerialsRouter = router({
  receive: managerOrAdminProcedure
    .input(receiveProductSerialsInput)
    .mutation(async ({ ctx, input }) => {
      await assertTenantSite(ctx.db, ctx.tenantId, input.siteId);
      const product = await ctx.db
        .select({
          id: products.id,
          tracksLots: products.tracksLots,
          tracksSerials: products.tracksSerials,
          catalogType: products.catalogType,
        })
        .from(products)
        .where(and(eq(products.id, input.productId), eq(products.tenantId, ctx.tenantId)))
        .get();
      if (!product) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'PRODUCT_SERIAL_PRODUCT_NOT_FOUND',
          message: 'Product not found for this tenant',
        });
      }
      assertCatalogStockMutationAllowed({
        catalogType: product.catalogType,
        delta: input.serialNumbers.length,
      });
      if (!product.tracksSerials) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PRODUCT_SERIAL_TRACKING_REQUIRED',
          message: 'Serial tracking must be enabled before receiving serial units',
        });
      }
      if (product.tracksLots) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PRODUCT_SERIAL_TRACKING_CONFLICT',
          message: 'Lot tracking and serial tracking cannot be enabled together',
        });
      }

      const now = new Date().toISOString();
      const movementId = nanoid();
      const result = ctx.db.transaction(
        tx => {
          const syncContext = { ...ctx, db: tx as unknown as typeof ctx.db };
          const previousStock = getProductStockTotal(tx, ctx.tenantId, input.productId);
          const rows = receiveProductSerialUnits(tx as unknown as typeof ctx.db, {
            tenantId: ctx.tenantId,
            siteId: input.siteId,
            productId: input.productId,
            serialNumbers: input.serialNumbers,
            unitCost: input.unitCost,
            warrantyExpiresAt: input.warrantyExpiresAt ?? null,
            notes: input.notes ?? null,
            actorId: ctx.user!.id,
            now,
            syncContext,
          });
          applyInventoryBalanceDelta(tx, {
            tenantId: ctx.tenantId,
            siteId: input.siteId,
            productId: input.productId,
            delta: rows.length,
            initialOnHandIfMissing: 0,
            serialAware: true,
            now,
          });
          const receivedCents = inventoryValueGuard(() =>
            toInventoryCents(
              rows.reduce((total, row) => addInventoryValues(total, row.unitCost), 0)
            )
          );
          const movementValue = {
            inventoryValueDeltaCents: receivedCents,
            cogsValueDeltaCents: receivedCents,
          };
          tx.insert(inventoryMovements)
            .values({
              id: movementId,
              tenantId: ctx.tenantId,
              productId: input.productId,
              siteId: input.siteId,
              type: 'purchase',
              ...movementValue,
              quantity: rows.length,
              previousStock,
              newStock: previousStock + rows.length,
              reference: rows[0]!.id,
              notes: input.notes ?? `Serial receipt · ${rows.length} units`,
              createdBy: ctx.user!.id,
              syncStatus: 'pending',
              syncVersion: 1,
              createdAt: now,
            })
            .run();
          enqueueSyncInTransaction(syncContext, {
            entityType: 'inventory_movements',
            entityId: movementId,
            operation: 'create',
            data: {
              ...movementValue,
              id: movementId,
              productId: input.productId,
              quantity: rows.length,
            },
          });
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            action: 'inventory.serial.receive',
            resourceType: 'product',
            resourceId: input.productId,
            after: { siteId: input.siteId, count: rows.length, unitCost: input.unitCost },
            metadata: { movementId },
          });
          return { items: rows };
        },
        { behavior: 'immediate' }
      );
      return { ...result, count: result.items.length };
    }),

  markDefective: criticalCommandManagerOrAdminProcedure
    .input(markProductSerialDefectiveInput)
    .mutation(({ ctx, input }) => {
      const criticalCtx = asCriticalCommandContext(ctx);
      const now = new Date().toISOString();
      return criticalCtx.db.transaction(
        tx => {
          const syncContext = {
            db: tx as unknown as typeof criticalCtx.db,
            tenantId: criticalCtx.tenantId,
            envelope: criticalCtx.envelope,
            deviceId: criticalCtx.deviceId,
          };
          const updated = markProductSerialDefective(tx as unknown as typeof criticalCtx.db, {
            tenantId: criticalCtx.tenantId,
            serialId: input.serialId,
            reason: input.reason,
            actorId: criticalCtx.user.id,
            operationId: criticalCtx.envelope.operationId,
            now,
            syncContext,
          });
          criticalCtx.completeInTransaction(tx as unknown as typeof criticalCtx.db, updated);
          return updated;
        },
        { behavior: 'immediate' }
      );
    }),

  list: tenantProcedure.input(listProductSerialsInput).query(async ({ ctx, input }) => {
    await assertTenantSite(ctx.db, ctx.tenantId, input.siteId);
    const items = listProductSerialUnits(ctx.db, {
      tenantId: ctx.tenantId,
      siteId: input.siteId,
      productId: input.productId,
      sellableOnly: input.sellableOnly,
    });
    if (canViewProductCost(ctx.user?.role)) return { items };
    return { items: items.map(item => ({ ...item, unitCost: null as number | null })) };
  }),

  hasTrackedProducts: tenantProcedure.query(({ ctx }) => ({
    hasTrackedProducts:
      ctx.db
        .select({ id: products.id })
        .from(products)
        .where(and(eq(products.tenantId, ctx.tenantId), eq(products.tracksSerials, true)))
        .limit(1)
        .get() !== undefined,
  })),

  lookup: tenantProcedure.input(lookupProductSerialInput).query(({ ctx, input }) => {
    const canManageSerials = canViewProductCost(ctx.user?.role);
    const items = lookupProductSerialWarranty(ctx.db, {
      tenantId: ctx.tenantId,
      serialNumber: input.serialNumber,
    }).map(item => ({
      ...item,
      events: !canManageSerials
        ? []
        : item.events.map(event =>
            ctx.pairedSiteId && event.siteId !== ctx.pairedSiteId
              ? {
                  ...event,
                  unitCost: null as number | null,
                  purchaseId: null,
                  purchaseNumber: null,
                  reason: null,
                  actorId: null,
                  actorName: null,
                }
              : { ...event, unitCost: event.unitCost as number | null }
          ),
      canMarkDefective:
        canManageSerials &&
        (item.status === 'in_stock' || item.status === 'returned') &&
        (!ctx.pairedSiteId || ctx.pairedSiteId === item.currentSiteId),
    }));
    return { items };
  }),
});
