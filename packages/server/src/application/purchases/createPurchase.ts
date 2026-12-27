import { inventoryValueGuard } from '../../services/inventory-value-errors.js';
import { toInventoryCents } from '../../services/inventory-valuation.js';
import {
  readProductValuation,
  syncCatalogCostFromPools,
} from '../../services/product-valuation.js';
import { prepareProductReceipt } from '../../services/rebase-product-valuation.js';
/**
 * Create a completed purchase (immediate stock-in).
 *
 * extracted from the former monolithic `trpc/routers/purchases.ts`
 * during the megafile decomposition. The transaction body (sequential
 * advance, purchase + line inserts, per-item stock / balance / movement
 * writes) is relocated verbatim; the tRPC procedure now adapts its context
 * and calls this use-case.
 *
 * @module application/purchases/createPurchase
 */
import { createHash } from 'node:crypto';
import { and, eq, ne, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { roundQuantity } from '@puntovivo/shared/unit-math';

import {
  inventoryMovements,
  products,
  purchaseItems,
  purchases,
  purchaseSupplierXmls,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { parseColombiaSupplierXml } from '../../services/fiscal/packs/co/supplier-xml-parser.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import {
  applyInventoryBalanceDelta,
  ensurePrimaryInventoryBalanceSnapshot,
} from '../../services/inventory-balances.js';
import { receiveProductSerialUnits } from '../../services/product-serials.js';
import { enqueueInventoryLotSnapshotsInTransaction } from '../../services/inventory-lots/index.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { allocateNextSequential } from '../../services/sequential-allocation.js';
import type { CreatePurchaseInput } from '../../trpc/schemas/purchases.js';
import {
  getInventoryBalanceStateForSite,
  getPurchaseSequentialContext,
  getPurchaseSiteContext,
  validateProvider,
} from './helpers.js';
import { getPurchaseRecord } from './purchase-read.js';
import { resolvePurchaseItems } from './resolveItems.js';
import type { CriticalPurchaseContext } from './types.js';
import { receivePurchaseItemLots } from './lots.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';

export async function createPurchase(ctx: CriticalPurchaseContext, input: CreatePurchaseInput) {
  await validateProvider(ctx.db, ctx.tenantId, input.providerId);

  const parsedSupplierXml = input.supplierXml ? parseColombiaSupplierXml(input.supplierXml) : null;
  const supplierXmlBuffer = input.supplierXml ? Buffer.from(input.supplierXml, 'utf8') : null;
  const supplierXmlHash = supplierXmlBuffer
    ? createHash('sha256').update(supplierXmlBuffer).digest('hex')
    : null;

  const clock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const now = clock.nowIso;
  const purchaseId = nanoid();
  const sequentialContext = await getPurchaseSequentialContext(ctx.db, ctx.tenantId, ctx.siteId);
  const purchaseSite = await getPurchaseSiteContext(
    ctx.db,
    ctx.tenantId,
    ctx.siteId,
    sequentialContext.siteId
  );
  return ctx.db.transaction(
    tx => {
      assertTenantBusinessClockCurrent(tx, ctx.tenantId, clock);
      // Product tracking, unit equivalence, lot requirements and stock snapshots
      // belong to the same writer reservation as the receipt. Resolving any of
      // them before BEGIN IMMEDIATE would let a concurrent catalog or stock
      // mutation invalidate the evidence written below.
      const resolvedItems = resolvePurchaseItems(
        tx as unknown as typeof ctx.db,
        ctx.tenantId,
        input.items
      );
      const subtotal = resolvedItems.subtotal;
      const total = subtotal;
      const baseUnitsReceived = resolvedItems.rows.reduce(
        (sum, row) => roundQuantity(sum + row.normalizedQuantity, 12),
        0
      );
      const productIds = [...new Set(resolvedItems.rows.map(row => row.productId))];
      const productStockState = resolvedItems.productStocks;
      const siteBalanceState = getInventoryBalanceStateForSite(
        tx as unknown as typeof ctx.db,
        ctx.tenantId,
        purchaseSite.id,
        productIds
      );

      if (parsedSupplierXml) {
        const duplicate = tx
          .select({ id: purchases.id, purchaseNumber: purchases.purchaseNumber })
          .from(purchases)
          .where(
            and(
              eq(purchases.tenantId, ctx.tenantId),
              eq(purchases.supplierCufe, parsedSupplierXml.cufe),
              ne(purchases.status, 'voided')
            )
          )
          .get();
        if (duplicate) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'PURCHASE_SUPPLIER_CUFE_DUPLICATE',
            message: 'An active purchase with this supplier CUFE already exists',
            details: {
              cufe: parsedSupplierXml.cufe,
              existingPurchaseId: duplicate.id,
              existingPurchaseNumber: duplicate.purchaseNumber,
            },
          });
        }
      }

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
          providerId: input.providerId,
          orderId: null,
          siteId: purchaseSite.id,
          status: 'completed',
          subtotal,
          total,
          notes: input.notes,
          documentType: input.documentType ?? (parsedSupplierXml ? 'invoice' : null),
          documentNumber: input.documentNumber ?? parsedSupplierXml?.invoiceNumber ?? null,
          supplierCufe: parsedSupplierXml?.cufe ?? null,
          createdBy: ctx.user!.id,
          syncStatus: 'pending',
          syncVersion: 1,
          createdAt: now,
          updatedAt: now,
        })
        .run();

      if (parsedSupplierXml && supplierXmlBuffer && supplierXmlHash) {
        tx.insert(purchaseSupplierXmls)
          .values({
            id: nanoid(),
            tenantId: ctx.tenantId,
            purchaseId,
            cufe: parsedSupplierXml.cufe,
            payload: supplierXmlBuffer,
            payloadHash: supplierXmlHash,
            sizeBytes: supplierXmlBuffer.length,
            uploadedBy: ctx.user.id,
            createdAt: now,
          })
          .run();
      }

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
            siteId: purchaseSite.id,
            productId: row.productId,
            serialNumbers: row.serialNumbers,
            unitCost: row.baseUnitCost,
            totalCost: row.total,
            warrantyExpiresAt: null,
            notes: `Purchase ${purchaseNumber}`,
            sourcePurchaseItemId: row.id,
            now,
            syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
          });
        }
        if (row.tracksLots) {
          mutatedLotIds.push(
            ...receivePurchaseItemLots(tx as unknown as typeof ctx.db, {
              tenantId: ctx.tenantId,
              siteId: purchaseSite.id,
              purchaseItemId: row.id,
              productId: row.productId,
              lotReceipts: row.lotReceipts,
              baseUnitCost: row.baseUnitCost,
              totalCost: row.total,
              purchaseNumber,
              now,
              businessDate: clock.businessDate,
              providerId: input.providerId,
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
          source: 'purchase',
          referenceId: purchaseId,
          operationId: ctx.envelope.operationId,
        });

        applyInventoryBalanceDelta(tx, {
          tenantId: ctx.tenantId,
          siteId: purchaseSite.id,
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
            siteId: purchaseSite.id,
            type: 'purchase',
            inventoryValueDeltaCents: receiptValueCents,
            cogsValueDeltaCents: receiptValueCents,
            quantity: row.normalizedQuantity,
            previousStock,
            newStock,
            reference: purchaseId,
            notes: `Purchase ${purchaseNumber} · ${purchaseSite.name}`,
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
          providerId: input.providerId,
          siteId: purchaseSite.id,
          siteName: purchaseSite.name,
          source: 'direct',
        },
        operationId: ctx.envelope.operationId,
      });

      // The supporting document's identity is receipt evidence: record its
      // initial value in the same transaction so the trail can reconstruct
      // which paper the operator claims backs this receipt.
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

      enqueueSyncInTransaction(
        { ...ctx, db: tx as unknown as typeof ctx.db },
        {
          entityType: 'purchases',
          entityId: purchaseId,
          operation: 'create',
          data: {
            id: purchaseId,
            purchaseNumber,
            providerId: input.providerId,
            total,
            siteId: purchaseSite.id,
            documentType: input.documentType ?? null,
            documentNumber: input.documentNumber ?? null,
          },
        }
      );
      enqueueInventoryLotSnapshotsInTransaction(
        { ...ctx, db: tx as unknown as typeof ctx.db },
        mutatedLotIds,
        { purchaseId, purchaseNumber, source: 'direct' }
      );

      const result = getPurchaseRecord(tx as unknown as typeof ctx.db, ctx.tenantId, purchaseId);
      ctx.completeInTransaction(tx as unknown as typeof ctx.db, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}
