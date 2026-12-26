/**
 * Dishes several checks pay for together. The kitchen keeps one line, held by one
 * share, so discarding that check voids the line while the others still wait for it.
 *
 * @module services/kds/shared-dish
 */
import { and, asc, eq, inArray, lt, or, sql, type SQL, type SQLWrapper } from 'drizzle-orm';
import { alias } from 'drizzle-orm/sqlite-core';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  kdsLineDispatches,
  kdsOrderLines,
  kdsOrders,
  restaurantCheckLines,
  restaurantChecks,
  saleItems,
  saleReturnItems,
  sales,
} from '../../db/schema.js';
import { EPSILON as RETURN_EPSILON } from '../../application/sales/return-planner.js';
import type { SplitFragment } from '../../application/restaurant/split-equal.js';

/** One bound value whatever the length, so a long list never fails the void that asks. */
const isOneOf = (value: SQLWrapper, ids: Iterable<string>): SQL =>
  sql`${value} IN (SELECT value FROM json_each(${JSON.stringify([...ids])}))`;

const splitAudits = (tenantId: string) =>
  and(
    eq(auditLogs.tenantId, tenantId),
    inArray(auditLogs.action, [
      'restaurant_check.split_equal',
      'restaurant_check.split_shared_line',
    ])
  );

/** Walks the split links from each item; every item reached maps to the one it was reached from. */
function followSplits(
  db: DatabaseInstance,
  tenantId: string,
  saleItemIds: readonly string[],
  towards: 'shares' | 'origins'
): Map<string, string> {
  const [from, to] =
    towards === 'shares'
      ? (['sourceSaleItemId', 'saleItemId'] as const)
      : (['saleItemId', 'sourceSaleItemId'] as const);
  const startOf = new Map(saleItemIds.map(id => [id, id]));
  // A share can be split again.
  let pending = [...saleItemIds];
  while (pending.length > 0) {
    const splits = db
      .select({ metadata: auditLogs.metadata })
      .from(auditLogs)
      .where(
        and(
          splitAudits(tenantId),
          sql`EXISTS (SELECT 1 FROM json_each(${auditLogs.metadata}, '$.fragments') AS fragment WHERE ${isOneOf(sql`json_extract(fragment.value, ${`$.${from}`})`, pending)})`
        )
      )
      .all();
    pending = [];
    for (const { metadata } of splits) {
      for (const fragment of metadata!.fragments as SplitFragment[]) {
        const start = startOf.get(fragment[from]);
        if (start === undefined || startOf.has(fragment[to])) continue;
        startOf.set(fragment[to], start);
        pending.push(fragment[to]);
      }
    }
  }
  return startOf;
}

/** Which of these items an open or paid check still has; one returned in full no longer counts. */
function liveItems(
  db: DatabaseInstance,
  tenantId: string,
  saleItemIds: Iterable<string>
): Set<string> {
  return new Set(
    db
      .select({ id: saleItems.id })
      .from(saleItems)
      // CROSS JOIN starts from the few listed items instead of every sale of the business.
      .crossJoin(sales)
      .where(
        and(
          isOneOf(saleItems.id, saleItemIds),
          eq(sales.id, saleItems.saleId),
          eq(sales.tenantId, tenantId),
          inArray(sales.status, ['draft', 'completed']),
          sql`${saleItems.quantity} - (SELECT COALESCE(SUM(${saleReturnItems.quantity}), 0) FROM ${saleReturnItems} WHERE ${saleReturnItems.saleItemId} = ${saleItems.id} AND ${saleReturnItems.tenantId} = ${tenantId}) > ${RETURN_EPSILON}`
        )
      )
      .all()
      .map(item => item.id)
  );
}

type KitchenLine = Pick<typeof kdsOrderLines.$inferSelect, 'id' | 'status' | 'sourceSaleItemId'>;

/**
 * Which of these lines were split before links were recorded and may have a live share.
 * It needs proof of that split: an audit row without links for the same table service, which
 * its checks never leave, and a source item left with less than the kitchen was asked for.
 */
function linesWithUntracedShare(
  db: DatabaseInstance,
  tenantId: string,
  lineIds: readonly string[]
): Set<string> {
  const ownItem = alias(saleItems, 'own_item');
  const ownCheckLine = alias(restaurantCheckLines, 'own_check_line');
  const ownCheck = alias(restaurantChecks, 'own_check');
  const candidates = db
    .select({ lineId: kdsOrderLines.id, shareId: saleItems.id })
    .from(kdsOrderLines)
    .innerJoin(
      ownItem,
      and(
        eq(ownItem.id, kdsOrderLines.sourceSaleItemId),
        lt(ownItem.quantity, kdsOrderLines.quantity)
      )
    )
    .innerJoin(
      ownCheckLine,
      and(eq(ownCheckLine.tenantId, tenantId), eq(ownCheckLine.saleItemId, ownItem.id))
    )
    .innerJoin(
      ownCheck,
      and(eq(ownCheck.id, ownCheckLine.checkId), eq(ownCheck.tenantId, tenantId))
    )
    .innerJoin(
      restaurantChecks,
      and(
        eq(restaurantChecks.tenantId, tenantId),
        eq(restaurantChecks.serviceId, ownCheck.serviceId)
      )
    )
    .innerJoin(
      restaurantCheckLines,
      and(
        eq(restaurantCheckLines.tenantId, tenantId),
        eq(restaurantCheckLines.checkId, restaurantChecks.id)
      )
    )
    .innerJoin(
      saleItems,
      and(
        eq(saleItems.id, restaurantCheckLines.saleItemId),
        eq(saleItems.productId, kdsOrderLines.productId)
      )
    )
    .innerJoin(
      kdsLineDispatches,
      and(
        eq(kdsLineDispatches.tenantId, tenantId),
        eq(kdsLineDispatches.sourceSaleItemId, saleItems.id),
        eq(kdsLineDispatches.route, 'exclude'),
        // A split stamps both rows alike; a dish excluded by its routing rule does not.
        eq(kdsLineDispatches.createdAt, restaurantCheckLines.createdAt)
      )
    )
    .where(
      and(
        eq(kdsOrderLines.tenantId, tenantId),
        isOneOf(kdsOrderLines.id, lineIds),
        // CROSS JOIN fixes the join order: without fresh statistics SQLite reads every check
        // for each old split instead of looking up the few it lists.
        sql`${ownCheck.serviceId} IN (SELECT listed_check.service_id FROM ${auditLogs} CROSS JOIN json_each(${auditLogs.after}, '$.checks') AS listed CROSS JOIN ${restaurantChecks} AS listed_check ON listed_check.id = json_extract(listed.value, '$.checkId') AND listed_check.tenant_id = ${tenantId} WHERE ${splitAudits(tenantId)} AND json_type(${auditLogs.metadata}, '$.fragments') IS NULL)`,
        sql`${saleItems.id} NOT IN (SELECT json_extract(fragment.value, '$.saleItemId') FROM ${auditLogs}, json_each(${auditLogs.metadata}, '$.fragments') AS fragment WHERE ${splitAudits(tenantId)})`
      )
    )
    .all();
  const originOf = followSplits(
    db,
    tenantId,
    candidates.map(candidate => candidate.shareId),
    'shares'
  );
  const live = new Set([...liveItems(db, tenantId, originOf.keys())].map(id => originOf.get(id)));
  return new Set(candidates.filter(({ shareId }) => live.has(shareId)).map(c => c.lineId));
}

/**
 * `wanted`: some open or paid check still has the dish. `dropped`: none does.
 * `unknown`: its line is voided and it was split without links, so a live share may be its own.
 */
export type DishDemand = 'wanted' | 'dropped' | 'unknown';

/** Demand of each kitchen line, by line id. The only place that decides it for paper. */
export function readDishDemand(
  db: DatabaseInstance,
  tenantId: string,
  lines: readonly KitchenLine[]
): Map<string, DishDemand> {
  const voided = lines.filter(line => line.status === 'voided');
  const originOf = followSplits(
    db,
    tenantId,
    voided.map(line => line.sourceSaleItemId),
    'shares'
  );
  const shareIds = [...originOf.keys()].filter(id => originOf.get(id) !== id);
  const shared = new Set([...liveItems(db, tenantId, shareIds)].map(id => originOf.get(id)));
  const unclaimed = voided.filter(line => !shared.has(line.sourceSaleItemId)).map(line => line.id);
  const untraced = linesWithUntracedShare(db, tenantId, unclaimed);
  const dropped = new Set(unclaimed.filter(id => !untraced.has(id)));
  return new Map(
    lines.map(({ id }) => [
      id,
      dropped.has(id) ? 'dropped' : untraced.has(id) ? 'unknown' : 'wanted',
    ])
  );
}

/**
 * Voided kitchen lines whose demand a void of this sale may have ended: the ones it
 * just voided, and those of the dishes it only had a share of.
 */
export function readLinesReleasedByVoid(
  db: DatabaseInstance,
  args: { tenantId: string; siteId: string; saleId: string; voidedLineIds: readonly string[] }
) {
  const shareIds = db
    .select({ id: saleItems.id })
    .from(saleItems)
    .innerJoin(
      kdsLineDispatches,
      and(
        eq(kdsLineDispatches.tenantId, args.tenantId),
        eq(kdsLineDispatches.sourceSaleItemId, saleItems.id),
        eq(kdsLineDispatches.route, 'exclude')
      )
    )
    .where(eq(saleItems.saleId, args.saleId))
    .all()
    .map(item => item.id);
  const originIds = [...followSplits(db, args.tenantId, shareIds, 'origins').keys()];
  return db
    .select({
      id: kdsOrderLines.id,
      orderId: kdsOrderLines.orderId,
      productName: kdsOrderLines.productName,
      quantity: kdsOrderLines.quantity,
      dinerLabel: kdsOrderLines.dinerLabel,
    })
    .from(kdsOrderLines)
    .innerJoin(
      kdsOrders,
      and(
        eq(kdsOrders.id, kdsOrderLines.orderId),
        eq(kdsOrders.tenantId, args.tenantId),
        eq(kdsOrders.siteId, args.siteId)
      )
    )
    .where(
      and(
        eq(kdsOrderLines.tenantId, args.tenantId),
        eq(kdsOrderLines.status, 'voided'),
        or(
          isOneOf(kdsOrderLines.id, args.voidedLineIds),
          isOneOf(kdsOrderLines.sourceSaleItemId, originIds)
        )
      )
    )
    .orderBy(asc(sql`${kdsOrderLines}.rowid`))
    .all();
}
