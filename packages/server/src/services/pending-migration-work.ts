import { eq, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../db/index.js';
import { pendingAuditChainRows, pendingProductSync, products, unitXProduct } from '../db/schema.js';
import { createModuleLogger } from '../logging/logger.js';
import { chainMigrationAuditRows } from './audit-logs.js';
import { enqueueSyncInTransaction } from './sync/enqueue.js';
import { getProductTaxComponents } from './tax-components.js';

const log = createModuleLogger('db');

/**
 * Finishes what a migration recorded but SQL cannot do: chain its audit rows and
 * queue the products it changed for sync, all or nothing, whoever ran the
 * migration. A failure leaves the work pending for the next boot instead of
 * stopping this one. Call with the audit anchor configured.
 */
export function finishPendingMigrationWork(db: DatabaseInstance): void {
  try {
    db.transaction(
      tx => {
        const audit = tx.select().from(pendingAuditChainRows).limit(1).get();
        const sync = tx.select().from(pendingProductSync).limit(1).get();
        if (!audit && !sync) return;
        chainMigrationAuditRows(tx);
        const changed = tx
          .select()
          .from(products)
          .where(
            sql`(${products.id}, ${products.tenantId}) IN (SELECT product_id, tenant_id FROM pending_product_sync)`
          )
          .all();
        for (const product of changed) enqueueProductUpdate(tx, product);
        tx.delete(pendingAuditChainRows).run();
        tx.delete(pendingProductSync).run();
      },
      { behavior: 'immediate' }
    );
  } catch (err) {
    log.error({ err }, 'pending migration work failed; the next boot retries it');
  }
}

/** Same fields a normal barcode edit sends. */
function enqueueProductUpdate(tx: DatabaseInstance, product: typeof products.$inferSelect): void {
  enqueueSyncInTransaction(
    { db: tx, tenantId: product.tenantId },
    {
      entityType: 'products',
      entityId: product.id,
      operation: 'update',
      data: {
        id: product.id,
        updatedAt: product.updatedAt,
        syncStatus: product.syncStatus,
        syncVersion: product.syncVersion,
        version: product.version,
        price: product.price,
        price2: product.price2,
        price3: product.price3,
        cost: product.cost,
        marginPercent1: product.marginPercent1,
        marginPercent2: product.marginPercent2,
        marginPercent3: product.marginPercent3,
        marginAmount1: product.marginAmount1,
        marginAmount2: product.marginAmount2,
        marginAmount3: product.marginAmount3,
        taxRate: product.taxRate,
        taxKind: product.taxKind,
        vatRateId: product.vatRateId,
        sellByFraction: product.sellByFraction,
        fractionStep: product.fractionStep,
        fractionMinimum: product.fractionMinimum,
        tracksStock: product.tracksStock,
        tracksLots: product.tracksLots,
        tracksSerials: product.tracksSerials,
        barcode: product.barcode,
        unitAssignments: tx
          .select({
            unitId: unitXProduct.unitId,
            equivalence: unitXProduct.equivalence,
            price: unitXProduct.price,
            price2: unitXProduct.price2,
            price3: unitXProduct.price3,
            isBase: unitXProduct.isBase,
            barcode: unitXProduct.barcode,
          })
          .from(unitXProduct)
          .where(eq(unitXProduct.productId, product.id))
          .all(),
        taxComponents:
          getProductTaxComponents(tx, product.tenantId, [product.id]).get(product.id) ?? [],
      },
    }
  );
}
