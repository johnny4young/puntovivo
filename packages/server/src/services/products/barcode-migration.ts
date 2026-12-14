import { eq, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { products, unitXProduct } from '../../db/schema.js';
import { chainMigrationAuditRows } from '../audit-logs.js';
import { enqueueSyncInTransaction } from '../sync/enqueue.js';
import { getProductTaxComponents } from '../tax-components.js';

/**
 * What the unique-barcode migration cannot do in SQL: chain its audit rows and
 * queue every product it changed for sync. Both lists are temp tables on the
 * connection that migrated, so this is a no-op on any other boot.
 */
export function finishBarcodeMigration(db: DatabaseInstance): void {
  db.transaction(
    tx => {
      const migrated = tx.get(
        sql`SELECT 1 FROM sqlite_temp_master WHERE type = 'table' AND name = 'migration_changed_products'`
      );
      if (!migrated) return;
      chainMigrationAuditRows(tx);
      const changed = tx
        .select()
        .from(products)
        .where(sql`${products.id} IN (SELECT id FROM temp.migration_changed_products)`)
        .all();
      for (const product of changed) enqueueProductUpdate(tx, product);
      tx.run(sql`DROP TABLE temp.migration_audit_rows`);
      tx.run(sql`DROP TABLE temp.migration_changed_products`);
    },
    { behavior: 'immediate' }
  );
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
