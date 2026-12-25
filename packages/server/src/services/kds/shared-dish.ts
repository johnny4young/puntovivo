/**
 * Dishes several checks pay for together. The kitchen keeps one line, held by one
 * share, so discarding that check voids the line while the others still wait for it.
 *
 * @module services/kds/shared-dish
 */
import { and, asc, eq, inArray, or, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  kdsLineDispatches,
  kdsOrderLines,
  kdsOrders,
  saleItems,
  sales,
} from '../../db/schema.js';
import type { SplitFragment } from '../../application/restaurant/split-equal.js';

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
          sql`EXISTS (SELECT 1 FROM json_each(${auditLogs.metadata}, '$.fragments') AS fragment WHERE ${inArray(sql`json_extract(fragment.value, ${`$.${from}`})`, pending)})`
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

/** Which of these items an open or paid check still has. */
function liveItems(
  db: DatabaseInstance,
  tenantId: string,
  saleItemIds: readonly string[]
): Set<string> {
  if (saleItemIds.length === 0) return new Set();
  return new Set(
    db
      .select({ id: saleItems.id })
      .from(saleItems)
      .innerJoin(sales, and(eq(sales.id, saleItems.saleId), eq(sales.tenantId, tenantId)))
      .where(
        and(inArray(saleItems.id, [...saleItemIds]), inArray(sales.status, ['draft', 'completed']))
      )
      .all()
      .map(item => item.id)
  );
}

type KitchenLine = Pick<
  typeof kdsOrderLines.$inferSelect,
  'id' | 'status' | 'sourceSaleItemId' | 'productId'
>;

/**
 * Shares are fenced from the kitchen with an `exclude` dispatch. Splits made before
 * links were recorded leave only that, so any later one of the same dish may be a share.
 */
function mayHaveUnlinkedShare(db: DatabaseInstance, tenantId: string, line: KitchenLine): boolean {
  const candidates = db
    .select({ id: saleItems.id })
    .from(kdsLineDispatches)
    .innerJoin(
      saleItems,
      and(
        eq(saleItems.id, kdsLineDispatches.sourceSaleItemId),
        eq(saleItems.productId, line.productId)
      )
    )
    .where(
      and(
        // The plus keeps SQLite on the short rowid range instead of the whole tenant.
        sql`+${kdsLineDispatches.tenantId} = ${tenantId}`,
        eq(kdsLineDispatches.route, 'exclude'),
        sql`${kdsLineDispatches}.rowid > (SELECT own.rowid FROM ${kdsLineDispatches} AS own WHERE own.tenant_id = ${tenantId} AND own.source_sale_item_id = ${line.sourceSaleItemId})`,
        sql`${saleItems.id} NOT IN (SELECT json_extract(fragment.value, '$.saleItemId') FROM ${auditLogs}, json_each(${auditLogs.metadata}, '$.fragments') AS fragment WHERE ${splitAudits(tenantId)})`
      )
    )
    .all()
    .map(item => item.id);
  const shares = followSplits(db, tenantId, candidates, 'shares');
  return liveItems(db, tenantId, [...shares.keys()]).size > 0;
}

/**
 * `wanted`: some open or paid check still has the dish. `dropped`: none does.
 * `unknown`: its line is voided and it may have shares that cannot be traced.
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
  return new Map(
    lines.map(line => {
      if (line.status !== 'voided' || shared.has(line.sourceSaleItemId)) return [line.id, 'wanted'];
      return [line.id, mayHaveUnlinkedShare(db, tenantId, line) ? 'unknown' : 'dropped'];
    })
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
          inArray(kdsOrderLines.id, [...args.voidedLineIds]),
          inArray(kdsOrderLines.sourceSaleItemId, originIds)
        )
      )
    )
    .orderBy(asc(sql`${kdsOrderLines}.rowid`))
    .all();
}
