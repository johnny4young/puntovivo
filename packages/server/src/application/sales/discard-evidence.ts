/**
 * Durable proof that a draft was already cooked or billed on paper.
 *
 * Reads history as well as current state: a recall, a voided line or a split
 * must not erase what the kitchen did. Never gated on the KDS module, because
 * evidence written before it was switched off still counts.
 *
 * @module application/sales/discard-evidence
 */
import { and, eq, gte, inArray, or, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  hardwareOutbox,
  kdsLineDispatches,
  kdsOrderEvents,
  kdsOrderLines,
  kdsOrders,
  products,
  restaurantChecks,
  restaurantServices,
  sales,
} from '../../db/schema.js';
import { comandaMayHavePrinted } from '../../services/kds/comanda-paper.js';
import { stationComandaKeys } from '../../services/kds/comanda-printer.js';
import { parseLegacyKitchenItems } from '../kds/legacy.js';
import type { SplitFragment } from '../restaurant/split-equal.js';

export interface DiscardEvidence {
  preparedSaleItemIds: Set<string>;
  precheckPrinted: boolean;
}

/** Order of an audit row by insertion: the till clock can be corrected mid-visit. */
const auditPosition = sql<number>`rowid`;

interface SplitLink {
  sourceSaleItemId: string;
  position: number;
}

/** One dish the kitchen received; `lineId` is null on a ticket not adopted yet. */
interface KitchenDish {
  orderId: string;
  lineId: string | null;
  sourceSaleItemId: string;
  productId: string;
  cooked: boolean;
}

function readService(db: DatabaseInstance, tenantId: string, saleId: string) {
  const service = db
    .select({
      id: restaurantServices.id,
      tableId: restaurantServices.tableId,
      openedAt: restaurantServices.openedAt,
    })
    .from(restaurantChecks)
    .innerJoin(
      restaurantServices,
      and(
        eq(restaurantServices.id, restaurantChecks.serviceId),
        eq(restaurantServices.tenantId, tenantId)
      )
    )
    .where(and(eq(restaurantChecks.tenantId, tenantId), eq(restaurantChecks.saleId, saleId)))
    .get();
  if (!service) return null;
  const checks = db
    .select({ saleId: sales.id, saleNumber: sales.saleNumber })
    .from(restaurantChecks)
    .innerJoin(sales, and(eq(sales.id, restaurantChecks.saleId), eq(sales.tenantId, tenantId)))
    .where(and(eq(restaurantChecks.tenantId, tenantId), eq(restaurantChecks.serviceId, service.id)))
    .all();
  return { ...service, checks };
}

/** Followed by item id with no time window: the till clock can move back during the visit. */
function readSplitLinks(
  db: DatabaseInstance,
  tenantId: string,
  saleItemIds: readonly string[]
): Map<string, SplitLink> {
  const links = new Map<string, SplitLink>();
  let pending = [...saleItemIds];
  while (pending.length > 0) {
    const found = db
      .select({ metadata: auditLogs.metadata, position: auditPosition })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          inArray(auditLogs.action, [
            'restaurant_check.split_equal',
            'restaurant_check.split_shared_line',
          ]),
          sql`EXISTS (SELECT 1 FROM json_each(${auditLogs.metadata}, '$.fragments') AS fragment WHERE ${inArray(sql`json_extract(fragment.value, '$.saleItemId')`, pending)})`
        )
      )
      .all();
    const sources = new Set<string>();
    for (const { metadata, position } of found) {
      for (const { saleItemId, sourceSaleItemId } of metadata!.fragments as SplitFragment[]) {
        if (links.has(saleItemId)) continue;
        links.set(saleItemId, { sourceSaleItemId, position });
        sources.add(sourceSaleItemId);
      }
    }
    pending = [...sources].filter(id => !links.has(id));
  }
  return links;
}

/** The item followed by every source it was split from; `since` ignores older splits. */
function lineageOf(
  saleItemId: string,
  links: ReadonlyMap<string, SplitLink>,
  since?: number
): string[] {
  const lineage = [saleItemId];
  let link = links.get(saleItemId);
  while (
    link &&
    (since === undefined || link.position > since) &&
    !lineage.includes(link.sourceSaleItemId)
  ) {
    lineage.push(link.sourceSaleItemId);
    link = links.get(link.sourceSaleItemId);
  }
  return lineage;
}

function readAdoptedDishes(
  db: DatabaseInstance,
  tenantId: string,
  match: ReturnType<typeof or>
): KitchenDish[] {
  return db
    .select({
      orderId: kdsOrderLines.orderId,
      lineId: kdsOrderLines.id,
      sourceSaleItemId: kdsOrderLines.sourceSaleItemId,
      productId: kdsOrderLines.productId,
      status: kdsOrderLines.status,
      readyAt: kdsOrderLines.readyAt,
    })
    .from(kdsOrderLines)
    .innerJoin(
      kdsOrders,
      and(eq(kdsOrders.id, kdsOrderLines.orderId), eq(kdsOrders.tenantId, tenantId))
    )
    .where(and(eq(kdsOrderLines.tenantId, tenantId), match))
    .all()
    .map(({ status, readyAt, ...line }) => ({
      ...line,
      // Voiding a line keeps readyAt; only a recall clears it.
      cooked: status === 'preparing' || status === 'ready' || readyAt !== null,
    }));
}

/** Tickets written before kitchen lines existed and not adopted yet. */
function readLegacyDishes(
  db: DatabaseInstance,
  tenantId: string,
  saleIds: readonly string[]
): KitchenDish[] {
  return db
    .select({ id: kdsOrders.id, status: kdsOrders.status, itemsJson: kdsOrders.itemsJson })
    .from(kdsOrders)
    .where(
      and(
        eq(kdsOrders.tenantId, tenantId),
        inArray(kdsOrders.saleId, [...saleIds]),
        eq(kdsOrders.snapshotVersion, 1)
      )
    )
    .all()
    .flatMap(order =>
      parseLegacyKitchenItems(order.itemsJson).map(item => ({
        orderId: order.id,
        lineId: null,
        sourceSaleItemId: item.saleItemId,
        productId: item.productId,
        cooked: order.status === 'ready',
      }))
    );
}

/** Add what the ticket history proves: past transitions and paper that reached the kitchen. */
function keepPrepared(
  db: DatabaseInstance,
  tenantId: string,
  dishes: readonly KitchenDish[]
): KitchenDish[] {
  const orderIds = [...new Set(dishes.filter(dish => !dish.cooked).map(dish => dish.orderId))];
  if (orderIds.length === 0) return [...dishes];

  const workedLineIds = new Set<unknown>(
    db
      .select({ facts: kdsOrderEvents.facts })
      .from(kdsOrderEvents)
      .where(
        and(
          eq(kdsOrderEvents.tenantId, tenantId),
          inArray(kdsOrderEvents.orderId, orderIds),
          inArray(kdsOrderEvents.kind, ['preparing', 'ready', 'recalled'])
        )
      )
      .all()
      .flatMap(event => (Array.isArray(event.facts.lineIds) ? event.facts.lineIds : []))
  );
  const orderByComandaKey = new Map(
    orderIds.flatMap(orderId => stationComandaKeys(orderId).map(key => [key, orderId] as const))
  );
  const printedOrderIds = new Set(
    db
      .select({
        key: hardwareOutbox.idempotencyKey,
        status: hardwareOutbox.status,
        payload: hardwareOutbox.payload,
        lastError: hardwareOutbox.lastError,
      })
      .from(hardwareOutbox)
      .where(
        and(
          eq(hardwareOutbox.tenantId, tenantId),
          eq(hardwareOutbox.kind, 'print-kitchen-ticket'),
          inArray(hardwareOutbox.idempotencyKey, [...orderByComandaKey.keys()])
        )
      )
      .all()
      .filter(comandaMayHavePrinted)
      .map(job => orderByComandaKey.get(job.key!))
  );
  return dishes.filter(
    dish =>
      dish.cooked ||
      (dish.lineId !== null && workedLineIds.has(dish.lineId)) ||
      printedOrderIds.has(dish.orderId)
  );
}

function readPreparedItems(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    saleId: string;
    serviceSaleIds: readonly string[];
    links: ReadonlyMap<string, SplitLink>;
    items: ReadonlyArray<{ id: string; productId: string }>;
  }
): Set<string> {
  const { tenantId, items, links } = args;
  const serialProductIds = new Set(
    db
      .select({ id: products.id })
      .from(products)
      .where(
        and(
          eq(products.tenantId, tenantId),
          eq(products.tracksSerials, true),
          inArray(products.id, [...new Set(items.map(item => item.productId))])
        )
      )
      .all()
      .map(product => product.id)
  );
  // A serialized unit is a physical article that goes back on the shelf.
  const lineages = items
    .filter(item => !serialProductIds.has(item.productId))
    .map(item => ({ ...item, ids: lineageOf(item.id, links) }));
  if (lineages.length === 0) return new Set();

  const allIds = new Set(lineages.flatMap(entry => entry.ids));
  const ownDishes = [
    ...readAdoptedDishes(db, tenantId, inArray(kdsOrderLines.sourceSaleItemId, [...allIds])),
    ...readLegacyDishes(db, tenantId, [args.saleId]).filter(dish =>
      allIds.has(dish.sourceSaleItemId)
    ),
  ];
  const sentIds = new Set(ownDishes.map(dish => dish.sourceSaleItemId));
  const preparedIds = new Set(
    keepPrepared(db, tenantId, ownDishes).map(dish => dish.sourceSaleItemId)
  );
  const prepared = new Set(
    lineages.filter(entry => entry.ids.some(id => preparedIds.has(id))).map(entry => entry.id)
  );

  // A fragment split before links were recorded has an excluded dispatch and no
  // kitchen line, so its origin can only be matched by product within the visit.
  const roots = lineages
    .filter(entry => !prepared.has(entry.id))
    .map(entry => ({ ...entry, rootId: entry.ids[entry.ids.length - 1]! }))
    .filter(entry => !sentIds.has(entry.rootId));
  if (roots.length === 0) return prepared;
  const excludedIds = new Set(
    db
      .select({ id: kdsLineDispatches.sourceSaleItemId })
      .from(kdsLineDispatches)
      .where(
        and(
          eq(kdsLineDispatches.tenantId, tenantId),
          eq(kdsLineDispatches.route, 'exclude'),
          inArray(
            kdsLineDispatches.sourceSaleItemId,
            roots.map(entry => entry.rootId)
          )
        )
      )
      .all()
      .map(row => row.id)
  );
  const unlinked = roots.filter(entry => excludedIds.has(entry.rootId));
  if (unlinked.length === 0) return prepared;
  const productIds = new Set(unlinked.map(entry => entry.productId));
  const serviceDishes = [
    ...readAdoptedDishes(
      db,
      tenantId,
      and(
        inArray(kdsOrderLines.productId, [...productIds]),
        or(
          inArray(kdsOrderLines.currentSaleId, [...args.serviceSaleIds]),
          inArray(kdsOrders.saleId, [...args.serviceSaleIds])
        )
      )
    ),
    ...readLegacyDishes(db, tenantId, args.serviceSaleIds).filter(dish =>
      productIds.has(dish.productId)
    ),
  ];
  const preparedProductIds = new Set(
    keepPrepared(db, tenantId, serviceDishes).map(dish => dish.productId)
  );
  for (const entry of unlinked) {
    if (preparedProductIds.has(entry.productId)) prepared.add(entry.id);
  }
  return prepared;
}

function readPrecheckPrinted(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    service: NonNullable<ReturnType<typeof readService>>;
    links: ReadonlyMap<string, SplitLink>;
    items: ReadonlyArray<{ id: string }>;
  }
): boolean {
  const saleNumbers = new Set<unknown>(args.service.checks.map(check => check.saleNumber));
  const knownIds = [...new Set(args.items.flatMap(item => lineageOf(item.id, args.links)))];
  return db
    .select({
      resourceId: auditLogs.resourceId,
      after: auditLogs.after,
      createdAt: auditLogs.createdAt,
      position: auditPosition,
    })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, args.tenantId),
        eq(auditLogs.action, 'restaurant_check.precheck_printed'),
        or(
          gte(auditLogs.createdAt, args.service.openedAt),
          sql`EXISTS (SELECT 1 FROM json_each(${auditLogs.after}, '$.saleItemIds') AS printed WHERE ${inArray(sql`printed.value`, knownIds)})`
        )
      )
    )
    .all()
    .some(row => {
      const printedIds = row.after?.saleItemIds;
      if (!Array.isArray(printedIds)) {
        const printedNumbers = row.after?.saleNumbers;
        return (
          row.resourceId === args.service.tableId ||
          (Array.isArray(printedNumbers) && printedNumbers.some(value => saleNumbers.has(value)))
        );
      }
      const printed = new Set<unknown>(printedIds);
      // Only splits made after printing separate a fragment from the printed item.
      return args.items.some(item =>
        lineageOf(item.id, args.links, row.position).some(id => printed.has(id))
      );
    });
}

export function readDiscardEvidence(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    saleId: string;
    items: ReadonlyArray<{ id: string; productId: string }>;
  }
): DiscardEvidence {
  if (args.items.length === 0) {
    return { preparedSaleItemIds: new Set(), precheckPrinted: false };
  }
  const service = readService(db, args.tenantId, args.saleId);
  const links = service
    ? readSplitLinks(
        db,
        args.tenantId,
        args.items.map(item => item.id)
      )
    : new Map<string, SplitLink>();
  return {
    preparedSaleItemIds: readPreparedItems(db, {
      ...args,
      links,
      serviceSaleIds: service?.checks.map(check => check.saleId) ?? [args.saleId],
    }),
    precheckPrinted: service !== null && readPrecheckPrinted(db, { ...args, service, links }),
  };
}
