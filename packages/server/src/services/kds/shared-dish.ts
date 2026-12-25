/**
 * Dishes several checks pay for together. The kitchen keeps one line, held by one
 * share, so discarding that check voids the line while the others still wait for it.
 *
 * @module services/kds/shared-dish
 */
import { and, eq, inArray, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { auditLogs, saleItems, sales } from '../../db/schema.js';
import type { SplitFragment } from '../../application/restaurant/split-equal.js';

/** Which of these sale items were split into a share that an open or paid check still has. */
export function itemsWithLiveShare(
  db: DatabaseInstance,
  tenantId: string,
  saleItemIds: readonly string[]
): Set<string> {
  // A share can be split again, so follow the links down from each original item.
  const originOf = new Map(saleItemIds.map(id => [id, id]));
  let pending = [...saleItemIds];
  while (pending.length > 0) {
    const splits = db
      .select({ metadata: auditLogs.metadata })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          inArray(auditLogs.action, [
            'restaurant_check.split_equal',
            'restaurant_check.split_shared_line',
          ]),
          sql`EXISTS (SELECT 1 FROM json_each(${auditLogs.metadata}, '$.fragments') AS fragment WHERE ${inArray(sql`json_extract(fragment.value, '$.sourceSaleItemId')`, pending)})`
        )
      )
      .all();
    pending = [];
    for (const { metadata } of splits) {
      for (const { saleItemId, sourceSaleItemId } of metadata!.fragments as SplitFragment[]) {
        const origin = originOf.get(sourceSaleItemId);
        if (origin === undefined || originOf.has(saleItemId)) continue;
        originOf.set(saleItemId, origin);
        pending.push(saleItemId);
      }
    }
  }
  const shareIds = [...originOf.keys()].filter(id => originOf.get(id) !== id);
  if (shareIds.length === 0) return new Set();
  return new Set(
    db
      .select({ id: saleItems.id })
      .from(saleItems)
      .innerJoin(sales, and(eq(sales.id, saleItems.saleId), eq(sales.tenantId, tenantId)))
      .where(and(inArray(saleItems.id, shareIds), inArray(sales.status, ['draft', 'completed'])))
      .all()
      .map(share => originOf.get(share.id)!)
  );
}
