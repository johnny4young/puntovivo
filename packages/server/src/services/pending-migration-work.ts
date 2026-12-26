import { eq, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../db/index.js';
import { nowIso } from '../db/schema/base.js';
import {
  appSettings,
  pendingAuditChainRows,
  pendingProductSync,
  products,
  unitXProduct,
} from '../db/schema.js';
import { createModuleLogger } from '../logging/logger.js';
import {
  chainMigrationAuditRows,
  hasChainedMigrationAuditRows,
  writeAuditLog,
} from './audit-logs.js';
import { enqueueSyncInTransaction } from './sync/enqueue.js';
import { getProductTaxComponents } from './tax-components.js';

const log = createModuleLogger('db');
const MIGRATION = '0125_unique_product_barcodes';
const FINISHED_KEY = `migration:${MIGRATION}:finished_at`;
const FINISH_ID_PREFIX = `${MIGRATION}:finished:`;

/**
 * Finishes what the barcode migration recorded but SQL cannot do: chain its audit
 * rows and queue its products for sync, all or nothing and only once, whoever ran
 * the migration. A failure leaves the work for the next boot instead of stopping
 * this one. Call with the audit anchor configured.
 */
export function finishPendingMigrationWork(db: DatabaseInstance): void {
  try {
    db.transaction(
      tx => {
        const pending =
          tx.select().from(pendingAuditChainRows).limit(1).get() ??
          tx.select().from(pendingProductSync).limit(1).get();
        const finished = tx
          .select()
          .from(appSettings)
          .where(eq(appSettings.key, FINISHED_KEY))
          .get();
        // The migration runs once, so pending work after its finish was not written by it.
        if (finished || hasChainedMigrationAuditRows(tx)) {
          // A chained row without the record means the record was deleted or a row planted.
          if (!finished) {
            log.error('migration finish record is missing');
            tx.insert(appSettings).values({ key: FINISHED_KEY, value: nowIso() }).run();
          }
          writeFinishProofs(tx, { missingOnly: Boolean(finished) });
          if (pending) log.warn('pending migration work after the finish was ignored');
          return;
        }
        tx.insert(appSettings).values({ key: FINISHED_KEY, value: nowIso() }).run();
        // Before the finish no proof can exist yet, so one already there was planted.
        const planted = new Set(
          tx
            .all<{ tenantId: string }>(
              sql`SELECT DISTINCT tenant_id AS tenantId FROM audit_logs
                WHERE substr(id, 1, ${FINISH_ID_PREFIX.length}) = ${FINISH_ID_PREFIX}`
            )
            .map(row => row.tenantId)
        );
        if (pending) {
          chainMigrationAuditRows(tx, planted);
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
        }
        // No proof can exist before the first finish, so one that looks chained is planted.
        writeFinishProofs(tx, { missingOnly: false });
      },
      { behavior: 'immediate' }
    );
  } catch (err) {
    log.error({ err }, 'pending migration work failed; the next boot retries it');
  }
}

/**
 * Writes the chained finish entry for one tenant. A tenant without one would let a
 * deleted settings record reopen the pending work, so setup and every boot call this.
 * A fresh id means a planted row cannot block it; any such row is named in the entry.
 */
export function recordMigrationFinishProof(
  tx: DatabaseInstance,
  tenantId: string,
  actorId: string
): void {
  const tampered = tx
    .all<{ id: string }>(
      sql`SELECT id FROM audit_logs
        WHERE tenant_id = ${tenantId}
          AND substr(id, 1, ${FINISH_ID_PREFIX.length}) = ${FINISH_ID_PREFIX}
        ORDER BY id`
    )
    .map(row => row.id);
  if (tampered.length > 0)
    log.error({ tenantId, tampered }, 'migration finish entry was tampered with');
  writeAuditLog({
    tx,
    id: `${FINISH_ID_PREFIX}${tenantId}:${nanoid()}`,
    tenantId,
    actorId,
    action: 'data_migration.finished',
    resourceType: 'tenant',
    resourceId: tenantId,
    metadata: {
      source: 'migration',
      migration: MIGRATION,
      ...(tampered.length > 0 ? { tamperedIds: tampered } : {}),
    },
  });
}

function writeFinishProofs(tx: DatabaseInstance, { missingOnly }: { missingOnly: boolean }): void {
  const tenants = tx.all<{ tenantId: string; actorId: string }>(sql`
    SELECT tenant.id AS tenantId, (
      SELECT id FROM users WHERE tenant_id = tenant.id
      ORDER BY (role = 'admin') DESC, is_active DESC, created_at ASC, id ASC
      LIMIT 1
    ) AS actorId
    FROM tenants AS tenant
    WHERE actorId IS NOT NULL AND (${missingOnly ? 0 : 1} = 1 OR NOT EXISTS (
      SELECT 1 FROM audit_logs
      WHERE tenant_id = tenant.id AND action = 'data_migration.finished'
        AND chain_hash IS NOT NULL
        AND substr(id, 1, ${FINISH_ID_PREFIX.length}) = ${FINISH_ID_PREFIX}
    ))
    ORDER BY tenant.id
  `);
  for (const { tenantId, actorId } of tenants) recordMigrationFinishProof(tx, tenantId, actorId);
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
        zeroCostConfirmed: product.zeroCostConfirmed,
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
