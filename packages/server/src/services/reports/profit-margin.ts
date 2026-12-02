/**
 * Profit / margin report query.
 *
 * Surfaces realized gross margin by sourcing COGS from the per-lot ledger
 * (`sale_item_lots`) that Phase C.2 populates, falling back to the
 * `sale_items.cost_at_sale` snapshot for non-lot lines. It is the read side of
 * the "point margin/COGS reports at sale_item_lots" refinement in
 * `docs/INVENTORY-MODEL.md` §Phase C.
 *
 * Correctness notes baked into the query:
 * - Sales belong to their checkout date; returns belong to their own date.
 * Opening/closing positions use only the frozen evidence available at each
 * boundary, so a later refund cannot restate a closed period. Return-only
 * periods can have negative revenue, quantity and COGS.
 * - Product revenue excludes frozen taxes and the unreturned ticket discount
 * (allocated in cumulative rounded cents). Tips/service charges remain outside
 * product margin; cash/ticket totals deliberately retain collected amounts.
 * - Adopted lines use frozen cogs_cost_cents, including known zero. For
 * legacy lines, COGS comes from the lot ledger when the line has ≥1 lot row
 * (the auditable per-lot cost), otherwise from
 * `cost_at_sale × normalized quantity`. `cost_at_sale` is the product's
 * base-unit cost snapshot, so packaging / case sales must include the
 * line's `unit_equivalence`.
 * Presence of lot rows is the history-faithful signal — a line sold
 * before `tracks_lots` was enabled has none.
 * - Every monetary intermediate + accumulation passes through `roundMoney`
 * (: uniform 2-decimal, half-away-from-zero).
 *
 * @module services/reports/profit-margin
 */

import { normalizedQuantity, roundQuantity } from '@puntovivo/shared/unit-math';
import { and, asc, eq, lt, lte, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  paymentMethodEnum,
  products,
  saleItemLots,
  saleItems,
  salePayments,
  saleReturnItems,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
} from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';

type PaymentMethod = (typeof paymentMethodEnum)[number];

/** Query parameters for {@link computeProfitMarginReport}. */
export interface ProfitMarginReportInput {
  /** Tenant scope — every row is filtered by this. */
  tenantId: string;
  /** Inclusive lower bound on checkout/return event time (ISO 8601). */
  fromDate: string;
  /** Upper bound on checkout/return event time (ISO 8601); inclusive unless `toDateExclusive` is true. */
  toDate: string;
  /** When true, treat `toDate` as a half-open exclusive upper bound `[fromDate, toDate)`. */
  toDateExclusive?: boolean;
  /** Max product rows returned, ordered by gross profit descending. */
  limit: number;
}

/**
 * One product's aggregated performance over the range. `revenue`, `cogs`, and
 * `grossProfit` are 2-decimal money; `quantity` is base units sold (3-decimal);
 * `grossMarginPct` is `grossProfit / revenue × 100` (0 when revenue ≤ 0).
 */
export interface ProfitMarginProductRow {
  productId: string;
  name: string;
  sku: string;
  quantity: number;
  revenue: number;
  cogs: number;
  grossProfit: number;
  grossMarginPct: number;
}

/**
 * Realized gross margin attributed to one payment method over the range.
 * Split-tender tickets prorate net product revenue and COGS proportionally to
 * each method's remaining tender share; the sum across methods equals `summary`.
 */
export interface ProfitMarginPaymentMethodRow {
  method: PaymentMethod;
  salesCount: number;
  revenue: number;
  cogs: number;
  grossProfit: number;
  grossMarginPct: number;
}

/**
 * Range-wide totals. `cogsFromLots` + `cogsFromSnapshot` = `cogs`; the split
 * makes the per-lot ledger's contribution visible against the legacy snapshot
 * cost. Counts retain the net-throughput meaning: sales completed inside the
 * window with remaining quantity at its end, and their remaining lines.
 * Returns of older sales affect money/quantity, but do not create new sales.
 */
export interface ProfitMarginReportSummary {
  revenue: number;
  cogs: number;
  cogsFromLots: number;
  cogsFromSnapshot: number;
  grossProfit: number;
  grossMarginPct: number;
  salesCount: number;
  lineCount: number;
}

/** Full report payload: range-wide summary + per-product and per-payment-method breakdowns. */
export interface ProfitMarginReport {
  summary: ProfitMarginReportSummary;
  products: ProfitMarginProductRow[];
  byPaymentMethod: ProfitMarginPaymentMethodRow[];
}

/** Gross margin percentage, guarding the revenue ≤ 0 (incl. divide-by-zero) case. */
function marginPct(grossProfit: number, revenue: number): number {
  if (revenue <= 0) return 0;
  return roundMoney((grossProfit / revenue) * 100);
}

interface MethodWeight {
  method: PaymentMethod;
  weight: number;
}

/** Allocate a money total across weighted methods using cumulative rounded cents so totals conserve exactly. */
function allocateByWeights(
  totalAmount: number,
  weights: readonly MethodWeight[]
): Map<PaymentMethod, number> {
  const result = new Map<PaymentMethod, number>();
  if (weights.length === 0 || totalAmount === 0) return result;
  const totalWeight = weights.reduce((sum, entry) => roundMoney(sum + entry.weight), 0);
  if (totalWeight <= 0) return result;
  let cumulativeWeight = 0;
  let allocated = 0;
  for (let i = 0; i < weights.length; i += 1) {
    const entry = weights[i]!;
    cumulativeWeight = roundMoney(cumulativeWeight + entry.weight);
    const target =
      i === weights.length - 1
        ? totalAmount
        : roundMoney((totalAmount * cumulativeWeight) / totalWeight);
    const share = roundMoney(target - allocated);
    if (share !== 0) {
      result.set(entry.method, roundMoney((result.get(entry.method) ?? 0) + share));
    }
    allocated = target;
  }
  return result;
}

function buildPositiveWeights(amountsByMethod: ReadonlyMap<PaymentMethod, number>): MethodWeight[] {
  const weights: MethodWeight[] = [];
  for (const method of paymentMethodEnum) {
    const amount = roundMoney(amountsByMethod.get(method) ?? 0);
    if (amount > 0) weights.push({ method, weight: amount });
  }
  return weights;
}

function subtractReturnAllocations(
  baseTenders: ReadonlyMap<PaymentMethod, number>,
  allocations: ReadonlyMap<PaymentMethod, number>,
  fallbackWeights: readonly MethodWeight[]
): MethodWeight[] {
  if (allocations.size === 0) return [...fallbackWeights];
  const remaining = new Map<PaymentMethod, number>(baseTenders);
  for (const [method, refunded] of allocations) {
    const current = remaining.get(method) ?? 0;
    const next = roundMoney(current - refunded);
    remaining.set(method, next > 0 ? next : 0);
  }
  const weights = buildPositiveWeights(remaining);
  return weights.length > 0 ? weights : [...fallbackWeights];
}

/**
 * Compute the profit/margin report for a tenant over a date range. Pure read —
 * no writes, no side effects. Set-based queries load affected sale lines,
 * their lot costs, dated frozen returns, tenders and return payment
 * allocations. Subtracting opening from
 * closing positions preserves the existing per-ticket discount allocation,
 * including its final cent, without moving refunds back to the sale date.
 */
export function computeProfitMarginReport(
  db: DatabaseInstance,
  input: ProfitMarginReportInput
): ProfitMarginReport {
  // A peer connection can commit a void/return between these SELECTs. Pin a
  // WAL read snapshot without reserving the writer, so line eligibility,
  // frozen costs and returns can never describe different committed states.
  return db.transaction(tx => readProfitMarginSnapshot(tx, input), { behavior: 'deferred' });
}

function readProfitMarginSnapshot(
  db: Pick<DatabaseInstance, 'select'>,
  input: ProfitMarginReportInput
): ProfitMarginReport {
  const { tenantId, fromDate, toDate, toDateExclusive = false, limit } = input;
  const completedAt = sql<string>`coalesce(${sales.checkoutCompletedAt}, ${sales.createdAt})`;
  const upperCompletedCondition = toDateExclusive
    ? lt(completedAt, toDate)
    : lte(completedAt, toDate);
  const upperReturnCondition = toDateExclusive
    ? lt(saleReturns.createdAt, toDate)
    : lte(saleReturns.createdAt, toDate);
  const datedReturnUpperSql = toDateExclusive
    ? sql`dated_return.created_at < ${toDate}`
    : sql`dated_return.created_at <= ${toDate}`;

  const eligibleSaleConditions = and(
    eq(sales.tenantId, tenantId),
    eq(sales.status, 'completed'),
    upperCompletedCondition,
    // A return in this period may refer to a ticket completed years earlier.
    // Its sale remains eligible even after becoming fully refunded.
    sql`(${completedAt} >= ${fromDate} or exists (
      select 1 from sale_returns dated_return
      where dated_return.tenant_id = ${tenantId}
        and dated_return.sale_id = ${sales.id}
        and dated_return.created_at >= ${fromDate}
        and ${datedReturnUpperSql}
    ))`
  );

  const lines = db
    .select({
      saleItemId: saleItems.id,
      saleId: saleItems.saleId,
      productId: saleItems.productId,
      name: products.name,
      sku: products.sku,
      originalQuantity: saleItems.quantity,
      unitEquivalence: saleItems.unitEquivalence,
      total: saleItems.total,
      taxAmount: saleItems.taxAmount,
      discountAmount: sales.discountAmount,
      saleTotal: sales.total,
      salePaymentMethod: sales.paymentMethod,
      salePaymentStatus: sales.paymentStatus,
      completedAt,
      costAtSale: saleItems.costAtSale,
      cogsCostCents: saleItems.cogsCostCents,
    })
    .from(saleItems)
    .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .innerJoin(products, and(eq(saleItems.productId, products.id), eq(products.tenantId, tenantId)))
    .where(eligibleSaleConditions)
    .orderBy(asc(sales.id), asc(saleItems.id))
    .all();

  // Per-line lot COGS from the ledger, restricted to the same eligible sales.
  // Fully-qualified column names: `sale_item_lots` AND `sale_items` both have a
  // `quantity` column, so an unqualified `quantity` here would bind ambiguously
  // (handoff gotcha #1 — see services/inventory-balances/derive.ts).
  const lotRows = db
    .select({
      saleItemId: saleItemLots.saleItemId,
      lotCost: sql<number>`coalesce(sum(coalesce(sale_item_lots.total_cost_cents / 100.0, sale_item_lots.quantity * sale_item_lots.unit_cost)), 0)`,
    })
    .from(saleItemLots)
    .innerJoin(saleItems, eq(saleItemLots.saleItemId, saleItems.id))
    .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(
      and(eq(saleItemLots.tenantId, tenantId), eq(sales.tenantId, tenantId), eligibleSaleConditions)
    )
    .groupBy(saleItemLots.saleItemId)
    .all();

  const lotCostByItem = new Map<string, number>();
  for (const row of lotRows) lotCostByItem.set(row.saleItemId, row.lotCost);

  const returns = db
    .select({
      id: saleReturns.id,
      saleId: saleReturns.saleId,
      saleItemId: saleReturnItems.saleItemId,
      createdAt: saleReturns.createdAt,
      discountAmount: saleReturns.discountAmount,
      baseQuantity: saleReturnItems.baseQuantity,
      total: saleReturnItems.total,
      taxAmount: saleReturnItems.taxAmount,
      costAmount: saleReturnItems.costAmount,
    })
    .from(saleReturnItems)
    .innerJoin(
      saleReturns,
      and(eq(saleReturnItems.saleReturnId, saleReturns.id), eq(saleReturns.tenantId, tenantId))
    )
    .innerJoin(
      saleItems,
      and(
        eq(saleReturnItems.saleItemId, saleItems.id),
        eq(saleItems.saleId, saleReturns.saleId),
        eq(saleItems.productId, saleReturnItems.productId)
      )
    )
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(
      and(eq(saleReturnItems.tenantId, tenantId), upperReturnCondition, eligibleSaleConditions)
    )
    .all();

  const paymentRows = db
    .select({
      saleId: salePayments.saleId,
      method: salePayments.method,
      amount: salePayments.amount,
    })
    .from(salePayments)
    .innerJoin(sales, and(eq(salePayments.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(and(eq(salePayments.tenantId, tenantId), eligibleSaleConditions))
    .all();

  const returnAllocations = db
    .select({
      saleId: saleReturns.saleId,
      createdAt: saleReturns.createdAt,
      originalMethod: saleReturnPaymentAllocations.originalMethod,
      amount: saleReturnPaymentAllocations.amount,
    })
    .from(saleReturnPaymentAllocations)
    .innerJoin(
      saleReturns,
      and(
        eq(saleReturnPaymentAllocations.saleReturnId, saleReturns.id),
        eq(saleReturns.tenantId, tenantId)
      )
    )
    .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, tenantId)))
    .where(
      and(
        eq(saleReturnPaymentAllocations.tenantId, tenantId),
        upperReturnCondition,
        eligibleSaleConditions
      )
    )
    .all();

  type Position = { quantity: number; gross: number; revenue: number; cogs: number };
  const positions = new Map<string, { opening: Position; closing: Position }>();
  const tickets = new Map<
    string,
    {
      saleId: string;
      completedAt: string;
      saleTotal: number;
      salePaymentMethod: PaymentMethod;
      salePaymentStatus: string;
      lines: typeof lines;
      openingDiscount: number;
      closingDiscount: number;
    }
  >();
  for (const line of lines) {
    const quantity = roundQuantity(normalizedQuantity(line.originalQuantity, line.unitEquivalence));
    const closing = {
      quantity,
      gross: line.total,
      revenue: roundMoney(line.total - line.taxAmount),
      cogs:
        line.cogsCostCents !== null
          ? line.cogsCostCents / 100
          : lotCostByItem.has(line.saleItemId)
            ? roundMoney(lotCostByItem.get(line.saleItemId) ?? 0)
            : roundMoney(line.costAtSale * quantity),
    };
    const existedAtOpening = line.completedAt < fromDate;
    positions.set(line.saleItemId, {
      opening: existedAtOpening ? { ...closing } : { quantity: 0, gross: 0, revenue: 0, cogs: 0 },
      closing,
    });
    const ticket = tickets.get(line.saleId);
    if (ticket) ticket.lines.push(line);
    else
      tickets.set(line.saleId, {
        saleId: line.saleId,
        completedAt: line.completedAt,
        saleTotal: line.saleTotal,
        salePaymentMethod: line.salePaymentMethod,
        salePaymentStatus: line.salePaymentStatus,
        lines: [line],
        openingDiscount: existedAtOpening ? (line.discountAmount ?? 0) : 0,
        closingDiscount: line.discountAmount ?? 0,
      });
  }

  const seenReturns = new Set<string>();
  for (const returned of returns) {
    const position = positions.get(returned.saleItemId);
    const ticket = tickets.get(returned.saleId);
    if (!position || !ticket) continue;
    const subtract = (value: Position) => {
      value.quantity = roundQuantity(value.quantity - returned.baseQuantity);
      value.gross = roundMoney(value.gross - returned.total);
      value.revenue = roundMoney(value.revenue - roundMoney(returned.total - returned.taxAmount));
      value.cogs = roundMoney(value.cogs - returned.costAmount);
    };
    subtract(position.closing);
    if (returned.createdAt < fromDate) subtract(position.opening);
    // The header is repeated in the joined rows; allocate its discount once,
    // not once per returned product.
    if (!seenReturns.has(returned.id)) {
      seenReturns.add(returned.id);
      ticket.closingDiscount = roundMoney(ticket.closingDiscount - returned.discountAmount);
      if (returned.createdAt < fromDate)
        ticket.openingDiscount = roundMoney(ticket.openingDiscount - returned.discountAmount);
    }
  }

  for (const ticket of tickets.values()) {
    for (const boundary of ['opening', 'closing'] as const) {
      const discount = boundary === 'opening' ? ticket.openingDiscount : ticket.closingDiscount;
      const gross = ticket.lines.reduce(
        (sum, line) => roundMoney(sum + (positions.get(line.saleItemId)?.[boundary].gross ?? 0)),
        0
      );
      let cumulativeGross = 0;
      let allocatedDiscount = 0;
      // Stable sale-line order and cumulative rounded boundaries conserve
      // every header-discount cent, including across separate return periods.
      for (const line of ticket.lines) {
        const position = positions.get(line.saleItemId)?.[boundary];
        if (!position) continue;
        cumulativeGross = roundMoney(cumulativeGross + position.gross);
        const targetDiscount = gross > 0 ? roundMoney((discount * cumulativeGross) / gross) : 0;
        position.revenue = roundMoney(
          position.revenue - roundMoney(targetDiscount - allocatedDiscount)
        );
        allocatedDiscount = targetDiscount;
      }
    }
  }

  const tendersBySale = new Map<string, Map<PaymentMethod, number>>();
  for (const row of paymentRows) {
    let byMethod = tendersBySale.get(row.saleId);
    if (!byMethod) {
      byMethod = new Map<PaymentMethod, number>();
      tendersBySale.set(row.saleId, byMethod);
    }
    byMethod.set(row.method, roundMoney((byMethod.get(row.method) ?? 0) + row.amount));
  }

  const openingAllocBySale = new Map<string, Map<PaymentMethod, number>>();
  const closingAllocBySale = new Map<string, Map<PaymentMethod, number>>();
  for (const row of returnAllocations) {
    const addTo = (target: Map<string, Map<PaymentMethod, number>>) => {
      let byMethod = target.get(row.saleId);
      if (!byMethod) {
        byMethod = new Map<PaymentMethod, number>();
        target.set(row.saleId, byMethod);
      }
      byMethod.set(
        row.originalMethod,
        roundMoney((byMethod.get(row.originalMethod) ?? 0) + row.amount)
      );
    };
    addTo(closingAllocBySale);
    if (row.createdAt < fromDate) addTo(openingAllocBySale);
  }

  const perProduct = new Map<string, ProfitMarginProductRow>();
  const saleIds = new Set<string>();
  let totalRevenue = 0;
  let totalCogsFromLots = 0;
  let totalCogsFromSnapshot = 0;
  let remainingLineCount = 0;

  for (const line of lines) {
    const position = positions.get(line.saleItemId);
    if (!position) continue;
    const lineRevenue = roundMoney(position.closing.revenue - position.opening.revenue);
    const baseQuantity = roundQuantity(position.closing.quantity - position.opening.quantity);
    if (line.completedAt >= fromDate && position.closing.quantity > 0) {
      saleIds.add(line.saleId);
      remainingLineCount += 1;
    }
    const hasLots = lotCostByItem.has(line.saleItemId);
    const lineCogs = roundMoney(position.closing.cogs - position.opening.cogs);

    totalRevenue = roundMoney(totalRevenue + lineRevenue);
    if (hasLots) {
      totalCogsFromLots = roundMoney(totalCogsFromLots + lineCogs);
    } else {
      totalCogsFromSnapshot = roundMoney(totalCogsFromSnapshot + lineCogs);
    }

    const existing = perProduct.get(line.productId);
    if (existing) {
      existing.quantity = roundQuantity(existing.quantity + baseQuantity);
      existing.revenue = roundMoney(existing.revenue + lineRevenue);
      existing.cogs = roundMoney(existing.cogs + lineCogs);
    } else {
      perProduct.set(line.productId, {
        productId: line.productId,
        name: line.name,
        sku: line.sku,
        quantity: baseQuantity,
        revenue: lineRevenue,
        cogs: lineCogs,
        grossProfit: 0,
        grossMarginPct: 0,
      });
    }
  }

  const perMethod = new Map<
    PaymentMethod,
    { salesIds: Set<string>; revenue: number; cogs: number }
  >();
  const getMethodBucket = (method: PaymentMethod) => {
    let bucket = perMethod.get(method);
    if (!bucket) {
      bucket = { salesIds: new Set<string>(), revenue: 0, cogs: 0 };
      perMethod.set(method, bucket);
    }
    return bucket;
  };

  for (const ticket of tickets.values()) {
    const baseTenders = new Map<PaymentMethod, number>(tendersBySale.get(ticket.saleId) ?? []);
    // Any persisted tender row, even a zero one, means the untendered rest is
    // credit, matching the return planner.
    if (baseTenders.size > 0) {
      const positiveBase = buildPositiveWeights(baseTenders);
      const paidTotal = positiveBase.reduce((sum, entry) => roundMoney(sum + entry.weight), 0);
      const unpaidCredit = roundMoney(ticket.saleTotal - paidTotal);
      if (
        (ticket.salePaymentStatus === 'partial' || ticket.salePaymentStatus === 'pending') &&
        unpaidCredit > 0.009
      ) {
        baseTenders.set('credit', roundMoney((baseTenders.get('credit') ?? 0) + unpaidCredit));
      }
    }

    let initialWeights = buildPositiveWeights(baseTenders);
    if (initialWeights.length === 0) {
      const fallbackWeight = ticket.saleTotal > 0 ? ticket.saleTotal : 1;
      baseTenders.set(ticket.salePaymentMethod, fallbackWeight);
      initialWeights = [{ method: ticket.salePaymentMethod, weight: fallbackWeight }];
    }

    const openingWeights =
      ticket.completedAt < fromDate
        ? subtractReturnAllocations(
            baseTenders,
            openingAllocBySale.get(ticket.saleId) ?? new Map<PaymentMethod, number>(),
            initialWeights
          )
        : [];
    const closingWeights = subtractReturnAllocations(
      baseTenders,
      closingAllocBySale.get(ticket.saleId) ?? new Map<PaymentMethod, number>(),
      initialWeights
    );

    let openingRevenue = 0;
    let openingCogs = 0;
    let closingRevenue = 0;
    let closingCogs = 0;
    let hasRemainingQty = false;
    for (const line of ticket.lines) {
      const position = positions.get(line.saleItemId);
      if (!position) continue;
      openingRevenue = roundMoney(openingRevenue + position.opening.revenue);
      openingCogs = roundMoney(openingCogs + position.opening.cogs);
      closingRevenue = roundMoney(closingRevenue + position.closing.revenue);
      closingCogs = roundMoney(closingCogs + position.closing.cogs);
      if (position.closing.quantity > 0) hasRemainingQty = true;
    }

    const openingRevMap = allocateByWeights(openingRevenue, openingWeights);
    const openingCogsMap = allocateByWeights(openingCogs, openingWeights);
    const closingRevMap = allocateByWeights(closingRevenue, closingWeights);
    const closingCogsMap = allocateByWeights(closingCogs, closingWeights);

    const touchedMethods = new Set<PaymentMethod>([
      ...openingRevMap.keys(),
      ...openingCogsMap.keys(),
      ...closingRevMap.keys(),
      ...closingCogsMap.keys(),
    ]);
    for (const method of touchedMethods) {
      const revDelta = roundMoney(
        (closingRevMap.get(method) ?? 0) - (openingRevMap.get(method) ?? 0)
      );
      const cogsDelta = roundMoney(
        (closingCogsMap.get(method) ?? 0) - (openingCogsMap.get(method) ?? 0)
      );
      if (revDelta !== 0 || cogsDelta !== 0) {
        const bucket = getMethodBucket(method);
        bucket.revenue = roundMoney(bucket.revenue + revDelta);
        bucket.cogs = roundMoney(bucket.cogs + cogsDelta);
      }
    }

    if (ticket.completedAt >= fromDate && hasRemainingQty) {
      for (const entry of closingWeights) {
        getMethodBucket(entry.method).salesIds.add(ticket.saleId);
      }
    }
  }

  const productRows = [...perProduct.values()]
    .filter(row => row.quantity !== 0 || row.revenue !== 0 || row.cogs !== 0)
    .map(row => {
      const grossProfit = roundMoney(row.revenue - row.cogs);
      return { ...row, grossProfit, grossMarginPct: marginPct(grossProfit, row.revenue) };
    });
  productRows.sort((a, b) => b.grossProfit - a.grossProfit || a.name.localeCompare(b.name));

  const byPaymentMethod: ProfitMarginPaymentMethodRow[] = [];
  for (const [method, bucket] of perMethod) {
    if (bucket.salesIds.size === 0 && bucket.revenue === 0 && bucket.cogs === 0) continue;
    const grossProfit = roundMoney(bucket.revenue - bucket.cogs);
    byPaymentMethod.push({
      method,
      salesCount: bucket.salesIds.size,
      revenue: bucket.revenue,
      cogs: bucket.cogs,
      grossProfit,
      grossMarginPct: marginPct(grossProfit, bucket.revenue),
    });
  }
  byPaymentMethod.sort(
    (a, b) =>
      b.grossProfit - a.grossProfit || b.revenue - a.revenue || a.method.localeCompare(b.method)
  );

  const totalCogs = roundMoney(totalCogsFromLots + totalCogsFromSnapshot);
  const grossProfit = roundMoney(totalRevenue - totalCogs);

  return {
    summary: {
      revenue: totalRevenue,
      cogs: totalCogs,
      cogsFromLots: totalCogsFromLots,
      cogsFromSnapshot: totalCogsFromSnapshot,
      grossProfit,
      grossMarginPct: marginPct(grossProfit, totalRevenue),
      salesCount: saleIds.size,
      lineCount: remainingLineCount,
    },
    products: productRows.slice(0, limit),
    byPaymentMethod,
  };
}
