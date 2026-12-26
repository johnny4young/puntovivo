/**
 * Profit / margin report query.
 *
 * Surfaces realized gross and net margin by sourcing COGS from the per-lot
 * ledger (`sale_item_lots`) with fallback to `sale_items.cost_at_sale`, and
 * frozen processing commissions (`sale_payments.fee_amount`) plus configured
 * transfer destinations (`sale_payments.transfer_destination_label`).
 *
 * Correctness invariants:
 * - Sales belong to their checkout date; returns belong to their own date.
 * - Opening/closing positions use only frozen evidence at each boundary, so a
 *   later refund never restates a closed period and Period(A)+Period(B)=Period(A∪B).
 * - Channel allocation is the single source of truth; `byPaymentMethod` rolls up
 *   channels so channel, method, and summary totals conserve every cent.
 * - When `paymentMethod` filters the view, `summary` and `products` reflect that
 *   method's exact prorated share while `byPaymentMethod` / `byPaymentChannel`
 *   still describe the full date/site slice for seamless cross-filtering.
 *
 * @module services/reports/profit-margin
 */

import { normalizedQuantity, roundQuantity } from '@puntovivo/shared/unit-math';
import { and, asc, eq, gte, inArray, lt, lte, or, sql } from 'drizzle-orm';
import type { SQLiteColumn } from 'drizzle-orm/sqlite-core';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  cashSessions,
  paymentMethodEnum,
  products,
  saleItemBundleComponents,
  saleItemLots,
  saleItems,
  salePayments,
  saleReturnItems,
  saleReturnPaymentAllocations,
  saleReturns,
  sales,
} from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';
import {
  computeProfitInventoryShrinkage,
  type InventoryShrinkageProductRow,
  type InventoryShrinkageReason,
  type InventoryShrinkageReasonRow,
  type ProfitMarginInventoryShrinkage,
} from './profit-shrinkage.js';

export type {
  InventoryShrinkageProductRow,
  InventoryShrinkageReason,
  InventoryShrinkageReasonRow,
  ProfitMarginInventoryShrinkage,
};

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
  /** Optional site filter via the sale's cash session. */
  siteId?: string;
  /** Optional payment-method cross-filter applied to `summary` and `products`. */
  paymentMethod?: PaymentMethod;
  /** Max rows in `products` (gross profit descending) and in `losingProducts` (worst first). */
  limit: number;
  /**
   * Report sales as they stood at this instant: a sale voided later still
   * counts. Without it, only sales completed when each batch is read count.
   */
  asOf?: string;
}

/** One product's aggregated performance over the range. */
export interface ProfitMarginProductRow {
  productId: string;
  name: string;
  sku: string;
  quantity: number;
  revenue: number;
  costedRevenue: number;
  uncostedRevenue: number;
  uncostedLineCount: number;
  cogs: number;
  grossProfit: number;
  grossMarginPct: number | null;
}

/** Realized gross & net margin attributed to one payment method over the range. */
export interface ProfitMarginPaymentMethodRow {
  method: PaymentMethod;
  salesCount: number;
  revenue: number;
  costedRevenue: number;
  uncostedRevenue: number;
  uncostedLineCount: number;
  cogs: number;
  grossProfit: number;
  grossMarginPct: number;
  fees: number;
  costedFees: number;
  netProfit: number;
  netMarginPct: number;
}

/** Realized margin for one payment channel (e.g. a configured transfer destination like Nequi). */
export interface ProfitMarginPaymentChannelRow extends ProfitMarginPaymentMethodRow {
  channelKey: string;
  channelLabel: string | null;
  transferDestinationId: string | null;
}

/** Range-wide totals (`netProfit = grossProfit - costedFees`). */
export interface ProfitMarginReportSummary {
  revenue: number;
  costedRevenue: number;
  uncostedRevenue: number;
  uncostedLineCount: number;
  uncostedProductCount: number;
  cogs: number;
  cogsFromLots: number;
  cogsFromSnapshot: number;
  grossProfit: number;
  grossMarginPct: number;
  fees: number;
  costedFees: number;
  netProfit: number;
  netMarginPct: number;
  salesCount: number;
  lineCount: number;
}

/** Full report payload: summary + product, payment-method, channel, and shrinkage breakdowns. */
export interface ProfitMarginReport {
  summary: ProfitMarginReportSummary;
  products: ProfitMarginProductRow[];
  /** Every product in the range, before `limit`. */
  productCount: number;
  /** Products below cost, worst first; `limit` cuts them from `products` before any other. */
  losingProducts: ProfitMarginProductRow[];
  losingProductCount: number;
  /** Products with uncosted sales or returns in the range, largest impact first. */
  uncostedProducts: ProfitMarginProductRow[];
  uncostedProductCount: number;
  byPaymentMethod: ProfitMarginPaymentMethodRow[];
  byPaymentChannel: ProfitMarginPaymentChannelRow[];
  inventoryShrinkage: ProfitMarginInventoryShrinkage;
}

/** True when a row/summary has only uncosted sales or returns and no costed activity. */
export function isPurelyUncostedRow(row: {
  costedRevenue: number;
  cogs: number;
  uncostedRevenue: number;
  uncostedLineCount?: number;
}): boolean {
  return (
    row.costedRevenue === 0 &&
    row.cogs === 0 &&
    (row.uncostedRevenue !== 0 || (row.uncostedLineCount ?? 0) > 0)
  );
}

function marginPct(profit: number, revenue: number): number {
  if (revenue <= 0) return 0;
  return roundMoney((profit / revenue) * 100);
}

interface ChannelMeta {
  channelKey: string;
  method: PaymentMethod;
  channelLabel: string | null;
  transferDestinationId: string | null;
}

interface ChannelWeight extends ChannelMeta {
  weight: number;
}

interface SaleChannelBase extends ChannelMeta {
  amount: number;
  feeAmount: number;
}

const METHOD_ORDER = new Map<PaymentMethod, number>(
  paymentMethodEnum.map((method, index) => [method, index])
);

function compareChannels(a: ChannelMeta, b: ChannelMeta): number {
  const mDiff = (METHOD_ORDER.get(a.method) ?? 99) - (METHOD_ORDER.get(b.method) ?? 99);
  if (mDiff !== 0) return mDiff;
  return a.channelKey.localeCompare(b.channelKey);
}

function resolveChannelMeta(row: {
  method: PaymentMethod;
  transferDestinationId: string | null;
  transferDestinationLabel: string | null;
}): ChannelMeta {
  const trimmedLabel = row.transferDestinationLabel?.trim() || null;
  if (row.method === 'transfer' && (row.transferDestinationId || trimmedLabel)) {
    const channelKey = row.transferDestinationId
      ? `transfer:dest:${row.transferDestinationId}`
      : `transfer:label:${trimmedLabel}`;
    return {
      channelKey,
      method: 'transfer',
      channelLabel: trimmedLabel,
      transferDestinationId: row.transferDestinationId,
    };
  }
  return {
    channelKey: row.method,
    method: row.method,
    channelLabel: null,
    transferDestinationId: null,
  };
}

/** Allocate a money total across weighted keys using cumulative rounded cents so totals conserve exactly. */
function allocateAmount<K extends string>(
  totalAmount: number,
  entries: ReadonlyArray<{ key: K; weight: number }>
): Map<K, number> {
  const result = new Map<K, number>();
  if (entries.length === 0 || totalAmount === 0) return result;
  const totalWeight = entries.reduce((sum, entry) => roundMoney(sum + entry.weight), 0);
  if (totalWeight <= 0) return result;
  let cumulativeWeight = 0;
  let allocated = 0;
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i]!;
    cumulativeWeight = roundMoney(cumulativeWeight + entry.weight);
    const target =
      i === entries.length - 1
        ? totalAmount
        : roundMoney((totalAmount * cumulativeWeight) / totalWeight);
    const share = roundMoney(target - allocated);
    if (share !== 0) {
      result.set(entry.key, roundMoney((result.get(entry.key) ?? 0) + share));
    }
    allocated = target;
  }
  return result;
}

/** Value-weighted line split; equal weights only when every line is zero. */
function lineSplitWeights(
  lines: ReadonlyArray<{ saleItemId: string }>,
  valueOf: (line: { saleItemId: string }) => number | undefined
): Array<{ key: string; weight: number }> {
  const weighted = lines.map(line => ({
    key: line.saleItemId,
    weight: Math.abs(valueOf(line) ?? 0),
  }));
  return weighted.some(entry => entry.weight > 0)
    ? weighted
    : weighted.map(entry => ({ ...entry, weight: 1 }));
}

function allocateQuantity<K extends string>(
  totalQty: number,
  entries: ReadonlyArray<{ key: K; weight: number }>
): Map<K, number> {
  const result = new Map<K, number>();
  if (entries.length === 0 || totalQty === 0) return result;
  const totalWeight = entries.reduce((sum, entry) => roundMoney(sum + entry.weight), 0);
  if (totalWeight <= 0) return result;
  let cumulativeWeight = 0;
  let allocated = 0;
  for (let i = 0; i < entries.length; i += 1) {
    const entry = entries[i]!;
    cumulativeWeight = roundMoney(cumulativeWeight + entry.weight);
    const target =
      i === entries.length - 1
        ? totalQty
        : roundQuantity((totalQty * cumulativeWeight) / totalWeight);
    const share = roundQuantity(target - allocated);
    if (share !== 0) {
      result.set(entry.key, roundQuantity((result.get(entry.key) ?? 0) + share));
    }
    allocated = target;
  }
  return result;
}

interface ReturnAllocBucket {
  byChannel: Map<string, number>;
  byMethodFallback: Map<PaymentMethod, number>;
}

function computeRemainingChannels(
  baseChannels: readonly SaleChannelBase[],
  allocations: ReturnAllocBucket | undefined
): { weights: ChannelWeight[]; feesByChannel: Map<string, number> } {
  const remainingByKey = new Map<string, number>();
  for (const ch of baseChannels) {
    remainingByKey.set(ch.channelKey, ch.amount);
  }

  if (allocations) {
    for (const [channelKey, refunded] of allocations.byChannel) {
      const current = remainingByKey.get(channelKey) ?? 0;
      const next = roundMoney(current - refunded);
      remainingByKey.set(channelKey, next > 0 ? next : 0);
    }
    // Legacy allocations without salePaymentId reduce remaining tenders of that method proportionally.
    for (const [method, refunded] of allocations.byMethodFallback) {
      if (refunded <= 0) continue;
      const methodChannels = baseChannels
        .filter(ch => ch.method === method)
        .map(ch => ({ key: ch.channelKey, weight: remainingByKey.get(ch.channelKey) ?? 0 }))
        .filter(item => item.weight > 0);
      const splits = allocateAmount(refunded, methodChannels);
      for (const [channelKey, share] of splits) {
        const current = remainingByKey.get(channelKey) ?? 0;
        const next = roundMoney(current - share);
        remainingByKey.set(channelKey, next > 0 ? next : 0);
      }
    }
  }

  const weights: ChannelWeight[] = [];
  const feesByChannel = new Map<string, number>();
  for (const ch of baseChannels) {
    const remaining = roundMoney(remainingByKey.get(ch.channelKey) ?? 0);
    if (remaining > 0) {
      weights.push({
        channelKey: ch.channelKey,
        method: ch.method,
        channelLabel: ch.channelLabel,
        transferDestinationId: ch.transferDestinationId,
        weight: remaining,
      });
    }
    if (ch.feeAmount > 0 && ch.amount > 0 && remaining > 0) {
      const scaledFee =
        remaining >= ch.amount ? ch.feeAmount : roundMoney((ch.feeAmount * remaining) / ch.amount);
      if (scaledFee > 0) feesByChannel.set(ch.channelKey, scaledFee);
    }
  }

  if (weights.length === 0) {
    return {
      weights: baseChannels.map(ch => ({
        channelKey: ch.channelKey,
        method: ch.method,
        channelLabel: ch.channelLabel,
        transferDestinationId: ch.transferDestinationId,
        weight: ch.amount,
      })),
      feesByChannel,
    };
  }
  return { weights, feesByChannel };
}

const SALE_BATCH_SIZE = 500;

interface EventWindow {
  from: string;
  to: string;
  exclusive: boolean;
}

/**
 * Partition `[fromIso, toIso]` into contiguous UTC calendar-month slices.
 * Intermediate slices are half-open so a boundary timestamp belongs to exactly
 * one; the final slice keeps the caller's inclusivity. Slices only decide when
 * a sale is read: its positions always cover the whole report range.
 */
export function splitIntoMonthlySlices(
  fromIso: string,
  toIso: string,
  toDateExclusive = false
): EventWindow[] {
  const slices: EventWindow[] = [];
  const toMs = Date.parse(toIso);
  let from = fromIso;
  for (;;) {
    const start = new Date(from);
    const nextMonthMs = Date.UTC(start.getUTCFullYear(), start.getUTCMonth() + 1, 1);
    // Compared as instants: ISO text stops sorting by date after year 9999.
    if (!(nextMonthMs < toMs)) {
      slices.push({ from, to: toIso, exclusive: toDateExclusive });
      return slices;
    }
    const nextMonth = new Date(nextMonthMs).toISOString();
    slices.push({ from, to: nextMonth, exclusive: true });
    from = nextMonth;
  }
}

interface ProfitMarginAccumulator {
  perChannel: Map<
    string,
    ChannelMeta & {
      salesIds: Set<string>;
      uncostedLineIds: Set<string>;
      revenue: number;
      costedRevenue: number;
      uncostedRevenue: number;
      cogs: number;
      fees: number;
      costedFees: number;
    }
  >;
  perProduct: Map<string, ProfitMarginProductRow>;
  summarySaleIds: Set<string>;
  totalRevenue: number;
  totalCostedRevenue: number;
  totalUncostedRevenue: number;
  uncostedLineCount: number;
  totalCogsFromLots: number;
  totalCogsFromSnapshot: number;
  totalFees: number;
  totalCostedFees: number;
  remainingLineCount: number;
}

function createProfitMarginAccumulator(): ProfitMarginAccumulator {
  return {
    perChannel: new Map(),
    perProduct: new Map(),
    summarySaleIds: new Set(),
    totalRevenue: 0,
    totalCostedRevenue: 0,
    totalUncostedRevenue: 0,
    uncostedLineCount: 0,
    totalCogsFromLots: 0,
    totalCogsFromSnapshot: 0,
    totalFees: 0,
    totalCostedFees: 0,
    remainingLineCount: 0,
  };
}

function yieldToEventLoop(): Promise<void> {
  return new Promise(resolve => setImmediate(resolve));
}

/**
 * Completed sales, or voided ones whose void is logged after `asOf`. A void
 * keeps lines, payments and lot provenance, so such a sale reads as it stood.
 */
function saleInForce(asOf: string | undefined) {
  if (!asOf) return eq(sales.status, 'completed');
  return and(
    inArray(sales.status, ['completed', 'voided']),
    or(
      eq(sales.status, 'completed'),
      sql`exists (
        select 1 from ${auditLogs} void_log
        where void_log.tenant_id = ${sales.tenantId}
          and void_log.action = 'sale.void'
          and void_log.resource_type = 'sale'
          and void_log.resource_id = ${sales.id}
          and void_log.created_at > ${asOf}
      )`
    )
  );
}

/** Sales completed in the window, plus older ones with a return dated in it. */
function findEligibleSaleIds(
  db: Pick<DatabaseInstance, 'select'>,
  { tenantId, siteId, asOf }: Pick<ProfitMarginReportInput, 'tenantId' | 'siteId' | 'asOf'>,
  window: EventWindow
): string[] {
  const before = window.exclusive ? lt : lte;
  const completedAt = sql<string>`coalesce(${sales.checkoutCompletedAt}, ${sales.createdAt})`;
  const eligibleSale = and(
    eq(sales.tenantId, tenantId),
    saleInForce(asOf),
    before(completedAt, window.to),
    siteId
      ? sql`exists (
          select 1 from ${cashSessions} cs
          where cs.id = ${sales.cashSessionId}
            and cs.tenant_id = ${tenantId}
            and cs.site_id = ${siteId}
        )`
      : undefined
  );

  // Two range scans instead of one OR, so each can use its date index.
  const completed = db
    .select({ id: sales.id })
    .from(sales)
    .where(and(eligibleSale, gte(completedAt, window.from)))
    .all();
  // A return in this period may refer to a ticket completed years earlier.
  // Its sale remains eligible even after becoming fully refunded.
  const returned = db
    .select({ id: sales.id })
    .from(saleReturns)
    .innerJoin(sales, eq(saleReturns.saleId, sales.id))
    .where(
      and(
        eligibleSale,
        eq(saleReturns.tenantId, tenantId),
        gte(saleReturns.createdAt, window.from),
        before(saleReturns.createdAt, window.to)
      )
    )
    .all();

  return [...new Set([...completed, ...returned].map(row => row.id))].sort();
}

function* saleBatches(saleIds: readonly string[]): Generator<string[]> {
  for (let offset = 0; offset < saleIds.length; offset += SALE_BATCH_SIZE) {
    yield saleIds.slice(offset, offset + SALE_BATCH_SIZE);
  }
}

/**
 * Read-only profit/margin report for a tenant over a date range. Runs inside a
 * deferred WAL transaction; closing minus opening positions keeps each ticket's
 * discount cents and books refunds on their own dates.
 */
export function computeProfitMarginReport(
  db: DatabaseInstance,
  input: ProfitMarginReportInput
): ProfitMarginReport {
  return db.transaction(
    tx => {
      const acc = createProfitMarginAccumulator();
      const window = {
        from: input.fromDate,
        to: input.toDate,
        exclusive: input.toDateExclusive ?? false,
      };
      for (const batch of saleBatches(findEligibleSaleIds(tx, input, window))) {
        accumulateSales(tx, input, batch, acc);
      }
      const commercial = finalizeCommercialProfitMarginReport(acc, input.limit);
      const { commercialRevenue, commercialGrossProfit } = resolveFullCommercialTotals(
        commercial,
        Boolean(input.paymentMethod)
      );
      const inventoryShrinkage = computeProfitInventoryShrinkage(tx, {
        tenantId: input.tenantId,
        fromDate: input.fromDate,
        toDate: input.toDate,
        toDateExclusive: input.toDateExclusive,
        siteId: input.siteId,
        commercialRevenue,
        commercialGrossProfit,
      });
      return { ...commercial, inventoryShrinkage };
    },
    { behavior: 'deferred' }
  );
}

/**
 * Same report for long ranges: yields the event loop between bounded read
 * transactions so registers keep selling while it runs. Each sale is read once,
 * in a single transaction; callers cap `toDate` and set `asOf` at the present
 * so the report reflects one instant.
 */
export async function computeProfitMarginReportChunked(
  db: DatabaseInstance,
  input: ProfitMarginReportInput
): Promise<ProfitMarginReport> {
  const acc = createProfitMarginAccumulator();
  const seenSaleIds = new Set<string>();

  for (const slice of splitIntoMonthlySlices(input.fromDate, input.toDate, input.toDateExclusive)) {
    const saleIds = db
      .transaction(tx => findEligibleSaleIds(tx, input, slice), { behavior: 'deferred' })
      .filter(id => !seenSaleIds.has(id));
    await yieldToEventLoop();
    for (const batch of saleBatches(saleIds)) {
      for (const id of batch) seenSaleIds.add(id);
      db.transaction(tx => accumulateSales(tx, input, batch, acc), { behavior: 'deferred' });
      await yieldToEventLoop();
    }
  }

  const commercial = finalizeCommercialProfitMarginReport(acc, input.limit);
  const { commercialRevenue, commercialGrossProfit } = resolveFullCommercialTotals(
    commercial,
    Boolean(input.paymentMethod)
  );
  const inventoryShrinkage = db.transaction(
    tx =>
      computeProfitInventoryShrinkage(tx, {
        tenantId: input.tenantId,
        fromDate: input.fromDate,
        toDate: input.toDate,
        toDateExclusive: input.toDateExclusive,
        siteId: input.siteId,
        commercialRevenue,
        commercialGrossProfit,
      }),
    { behavior: 'deferred' }
  );
  return { ...commercial, inventoryShrinkage };
}

function resolveFullCommercialTotals(
  commercial: Omit<ProfitMarginReport, 'inventoryShrinkage'>,
  filteredByPaymentMethod: boolean
): { commercialRevenue: number; commercialGrossProfit: number } {
  if (!filteredByPaymentMethod) {
    return {
      commercialRevenue: commercial.summary.costedRevenue,
      commercialGrossProfit: commercial.summary.grossProfit,
    };
  }
  const commercialRevenue = commercial.byPaymentMethod.reduce(
    (sum, row) => roundMoney(sum + row.costedRevenue),
    0
  );
  const commercialGrossProfit = commercial.byPaymentMethod.reduce(
    (sum, row) => roundMoney(sum + row.grossProfit),
    0
  );
  return { commercialRevenue, commercialGrossProfit };
}

function accumulateSales(
  db: Pick<DatabaseInstance, 'select'>,
  input: ProfitMarginReportInput,
  saleIds: string[],
  acc: ProfitMarginAccumulator
): void {
  const { tenantId, fromDate, toDate, toDateExclusive = false, paymentMethod } = input;
  const completedAt = sql<string>`coalesce(${sales.checkoutCompletedAt}, ${sales.createdAt})`;
  const upperReturnCondition = toDateExclusive
    ? lt(saleReturns.createdAt, toDate)
    : lte(saleReturns.createdAt, toDate);
  // CROSS JOIN fixes the join order so every read starts from the batch ids, and
  // the unary plus keeps the tenant-wide indexes out of it. SQLite would
  // otherwise walk the tenant's whole history once per batch.
  const batch = sql`(select value as id from json_each(${JSON.stringify(saleIds)})) as batch_sale`;
  const batchSale = and(
    sql`${sales.id} = batch_sale.id`,
    eq(sales.tenantId, tenantId),
    saleInForce(input.asOf)
  );
  const inTenant = (column: SQLiteColumn) => sql`+${column} = ${tenantId}`;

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
      zeroCostConfirmed: saleItems.zeroCostConfirmed,
      cogsCostCents: saleItems.cogsCostCents,
      tracksSerials: products.tracksSerials,
      isBundle: sql<number>`exists (
        select 1 from ${saleItemBundleComponents}
        where ${saleItemBundleComponents.tenantId} = ${tenantId}
          and ${saleItemBundleComponents.saleItemId} = ${saleItems.id}
      )`,
      hasUncostedBundleComponent: sql<number>`exists (
        select 1 from ${saleItemBundleComponents}
        where ${saleItemBundleComponents.tenantId} = ${tenantId}
          and ${saleItemBundleComponents.saleItemId} = ${saleItems.id}
          and round(${saleItemBundleComponents.unitCostAtSale}, 2) = 0
          and coalesce(${saleItemBundleComponents.cogsCostCents}, 0) = 0
      )`,
    })
    .from(batch)
    .crossJoin(sales)
    .crossJoin(saleItems)
    .innerJoin(products, and(eq(saleItems.productId, products.id), eq(products.tenantId, tenantId)))
    .where(and(batchSale, eq(saleItems.saleId, sales.id)))
    .orderBy(asc(sales.id), asc(saleItems.id))
    .all();

  const lotRows = db
    .select({
      saleItemId: saleItemLots.saleItemId,
      lotCost: sql<number>`coalesce(sum(coalesce(sale_item_lots.total_cost_cents / 100.0, sale_item_lots.quantity * sale_item_lots.unit_cost)), 0)`,
    })
    .from(batch)
    .crossJoin(sales)
    .crossJoin(saleItems)
    .crossJoin(saleItemLots)
    .where(
      and(
        batchSale,
        eq(saleItems.saleId, sales.id),
        eq(saleItemLots.saleItemId, saleItems.id),
        inTenant(saleItemLots.tenantId)
      )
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
    .from(batch)
    .crossJoin(sales)
    .crossJoin(saleReturns)
    .crossJoin(saleReturnItems)
    .innerJoin(
      saleItems,
      and(
        eq(saleReturnItems.saleItemId, saleItems.id),
        eq(saleItems.saleId, saleReturns.saleId),
        eq(saleItems.productId, saleReturnItems.productId)
      )
    )
    .where(
      and(
        batchSale,
        eq(saleReturns.saleId, sales.id),
        inTenant(saleReturns.tenantId),
        upperReturnCondition,
        eq(saleReturnItems.saleReturnId, saleReturns.id),
        eq(saleReturnItems.tenantId, tenantId)
      )
    )
    .all();

  const paymentRows = db
    .select({
      id: salePayments.id,
      saleId: salePayments.saleId,
      method: salePayments.method,
      amount: salePayments.amount,
      transferDestinationId: salePayments.transferDestinationId,
      transferDestinationLabel: salePayments.transferDestinationLabel,
      destinationSnapshot: salePayments.destinationSnapshot,
      feeAmount: salePayments.feeAmount,
    })
    .from(batch)
    .crossJoin(sales)
    .crossJoin(salePayments)
    .where(and(batchSale, eq(salePayments.saleId, sales.id), inTenant(salePayments.tenantId)))
    .all();

  const returnAllocations = db
    .select({
      saleId: saleReturns.saleId,
      salePaymentId: saleReturnPaymentAllocations.salePaymentId,
      createdAt: saleReturns.createdAt,
      originalMethod: saleReturnPaymentAllocations.originalMethod,
      amount: saleReturnPaymentAllocations.amount,
    })
    .from(batch)
    .crossJoin(sales)
    .crossJoin(saleReturns)
    .crossJoin(saleReturnPaymentAllocations)
    .where(
      and(
        batchSale,
        eq(saleReturns.saleId, sales.id),
        inTenant(saleReturns.tenantId),
        upperReturnCondition,
        eq(saleReturnPaymentAllocations.saleReturnId, saleReturns.id),
        eq(saleReturnPaymentAllocations.tenantId, tenantId)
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

  const isUncostedByItem = new Map<string, boolean>();
  for (const line of lines) {
    const quantity = roundQuantity(normalizedQuantity(line.originalQuantity, line.unitEquivalence));
    const originalGrossRevenue = roundMoney(line.total - line.taxAmount);
    const originalCogs =
      line.cogsCostCents !== null
        ? line.cogsCostCents / 100
        : lotCostByItem.has(line.saleItemId)
          ? roundMoney(lotCostByItem.get(line.saleItemId) ?? 0)
          : roundMoney(line.costAtSale * quantity);
    const isUncosted =
      !line.zeroCostConfirmed &&
      originalGrossRevenue > 0 &&
      (Boolean(line.hasUncostedBundleComponent) ||
        (originalCogs === 0 &&
          (lotCostByItem.has(line.saleItemId) ||
            Boolean(line.tracksSerials) ||
            Boolean(line.isBundle) ||
            roundMoney(line.costAtSale) === 0)));
    isUncostedByItem.set(line.saleItemId, isUncosted);
    const closing = {
      quantity,
      gross: line.total,
      revenue: originalGrossRevenue,
      cogs: isUncosted ? 0 : originalCogs,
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
    const lineUncosted = isUncostedByItem.get(returned.saleItemId) ?? false;
    const subtract = (value: Position) => {
      value.quantity = roundQuantity(value.quantity - returned.baseQuantity);
      value.gross = roundMoney(value.gross - returned.total);
      value.revenue = roundMoney(value.revenue - roundMoney(returned.total - returned.taxAmount));
      if (!lineUncosted) {
        value.cogs = roundMoney(value.cogs - returned.costAmount);
      }
    };
    subtract(position.closing);
    if (returned.createdAt < fromDate) subtract(position.opening);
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

  // Group sale_payments by saleId and channelKey, also mapping salePaymentId -> channelKey for returns.
  const paymentChannelByPaymentId = new Map<string, string>();
  const channelsBySale = new Map<string, Map<string, SaleChannelBase>>();
  for (const row of paymentRows) {
    const meta = resolveChannelMeta({
      method: row.method,
      transferDestinationId: row.transferDestinationId,
      transferDestinationLabel:
        row.transferDestinationLabel ?? row.destinationSnapshot?.label ?? null,
    });
    paymentChannelByPaymentId.set(row.id, meta.channelKey);
    let saleMap = channelsBySale.get(row.saleId);
    if (!saleMap) {
      saleMap = new Map<string, SaleChannelBase>();
      channelsBySale.set(row.saleId, saleMap);
    }
    const existing = saleMap.get(meta.channelKey);
    if (existing) {
      existing.amount = roundMoney(existing.amount + row.amount);
      existing.feeAmount = roundMoney(existing.feeAmount + (row.feeAmount ?? 0));
    } else {
      saleMap.set(meta.channelKey, {
        ...meta,
        amount: roundMoney(row.amount),
        feeAmount: roundMoney(row.feeAmount ?? 0),
      });
    }
  }

  const openingAllocBySale = new Map<string, ReturnAllocBucket>();
  const closingAllocBySale = new Map<string, ReturnAllocBucket>();
  for (const row of returnAllocations) {
    const addAlloc = (target: Map<string, ReturnAllocBucket>) => {
      let bucket = target.get(row.saleId);
      if (!bucket) {
        bucket = { byChannel: new Map(), byMethodFallback: new Map() };
        target.set(row.saleId, bucket);
      }
      const mappedChannel = row.salePaymentId
        ? paymentChannelByPaymentId.get(row.salePaymentId)
        : undefined;
      if (mappedChannel) {
        bucket.byChannel.set(
          mappedChannel,
          roundMoney((bucket.byChannel.get(mappedChannel) ?? 0) + row.amount)
        );
      } else {
        bucket.byMethodFallback.set(
          row.originalMethod,
          roundMoney((bucket.byMethodFallback.get(row.originalMethod) ?? 0) + row.amount)
        );
      }
    };
    addAlloc(closingAllocBySale);
    if (row.createdAt < fromDate) addAlloc(openingAllocBySale);
  }

  const { perChannel, perProduct, summarySaleIds } = acc;
  const getChannelBucket = (meta: ChannelMeta) => {
    let bucket = perChannel.get(meta.channelKey);
    if (!bucket) {
      bucket = {
        ...meta,
        salesIds: new Set<string>(),
        uncostedLineIds: new Set<string>(),
        revenue: 0,
        costedRevenue: 0,
        uncostedRevenue: 0,
        cogs: 0,
        fees: 0,
        costedFees: 0,
      };
      perChannel.set(meta.channelKey, bucket);
    }
    return bucket;
  };

  for (const ticket of tickets.values()) {
    const saleChannelMap = new Map<string, SaleChannelBase>(
      [...(channelsBySale.get(ticket.saleId)?.entries() ?? [])].map(([k, v]) => [k, { ...v }])
    );
    // Any persisted tender row, even a zero one, means the untendered rest is
    // credit, matching the return planner.
    if (saleChannelMap.size > 0) {
      const positiveInitial = [...saleChannelMap.values()].filter(ch => ch.amount > 0);
      const paidTotal = positiveInitial.reduce((sum, ch) => roundMoney(sum + ch.amount), 0);
      const unpaidCredit = roundMoney(ticket.saleTotal - paidTotal);
      if (
        (ticket.salePaymentStatus === 'partial' || ticket.salePaymentStatus === 'pending') &&
        unpaidCredit > 0.009
      ) {
        const creditChannel = saleChannelMap.get('credit');
        if (creditChannel) {
          creditChannel.amount = roundMoney(creditChannel.amount + unpaidCredit);
        } else {
          saleChannelMap.set('credit', {
            channelKey: 'credit',
            method: 'credit',
            channelLabel: null,
            transferDestinationId: null,
            amount: unpaidCredit,
            feeAmount: 0,
          });
        }
      }
    }

    let baseChannels = [...saleChannelMap.values()]
      .filter(ch => ch.amount > 0)
      .sort(compareChannels);
    if (baseChannels.length === 0) {
      baseChannels = [
        {
          channelKey: ticket.salePaymentMethod,
          method: ticket.salePaymentMethod,
          channelLabel: null,
          transferDestinationId: null,
          amount: ticket.saleTotal > 0 ? ticket.saleTotal : 1,
          feeAmount: 0,
        },
      ];
    }

    const openingState =
      ticket.completedAt < fromDate
        ? computeRemainingChannels(baseChannels, openingAllocBySale.get(ticket.saleId))
        : { weights: [] as ChannelWeight[], feesByChannel: new Map<string, number>() };
    const closingState = computeRemainingChannels(
      baseChannels,
      closingAllocBySale.get(ticket.saleId)
    );

    let openingRevenue = 0;
    let openingCostedRevenue = 0;
    let openingUncostedRevenue = 0;
    let openingCogs = 0;
    let closingRevenue = 0;
    let closingCostedRevenue = 0;
    let closingUncostedRevenue = 0;
    let closingCogs = 0;
    let hasOpeningQty = false;
    let hasRemainingQty = false;
    const ticketAllLinesUncosted =
      ticket.lines.length > 0 && ticket.lines.every(l => isUncostedByItem.get(l.saleItemId));
    for (const line of ticket.lines) {
      const position = positions.get(line.saleItemId);
      if (!position) continue;
      const lineUncosted = isUncostedByItem.get(line.saleItemId) ?? false;
      if (position.opening.quantity > 0) hasOpeningQty = true;
      openingRevenue = roundMoney(openingRevenue + position.opening.revenue);
      if (lineUncosted) {
        openingUncostedRevenue = roundMoney(openingUncostedRevenue + position.opening.revenue);
      } else {
        openingCostedRevenue = roundMoney(openingCostedRevenue + position.opening.revenue);
      }
      openingCogs = roundMoney(openingCogs + position.opening.cogs);
      closingRevenue = roundMoney(closingRevenue + position.closing.revenue);
      if (lineUncosted) {
        closingUncostedRevenue = roundMoney(closingUncostedRevenue + position.closing.revenue);
      } else {
        closingCostedRevenue = roundMoney(closingCostedRevenue + position.closing.revenue);
      }
      closingCogs = roundMoney(closingCogs + position.closing.cogs);
      if (position.closing.quantity > 0) hasRemainingQty = true;
    }

    const openingWeights = openingState.weights.map(w => ({ key: w.channelKey, weight: w.weight }));
    const closingWeights = closingState.weights.map(w => ({ key: w.channelKey, weight: w.weight }));
    const openingCostedRevMap = allocateAmount(openingCostedRevenue, openingWeights);
    const openingUncostedRevMap = allocateAmount(openingUncostedRevenue, openingWeights);
    const openingCogsMap = allocateAmount(openingCogs, openingWeights);
    const closingCostedRevMap = allocateAmount(closingCostedRevenue, closingWeights);
    const closingUncostedRevMap = allocateAmount(closingUncostedRevenue, closingWeights);
    const closingCogsMap = allocateAmount(closingCogs, closingWeights);

    const metaByKey = new Map<string, ChannelMeta>();
    for (const ch of baseChannels) metaByKey.set(ch.channelKey, ch);

    const touchedKeys = new Set<string>([
      ...openingCostedRevMap.keys(),
      ...openingUncostedRevMap.keys(),
      ...openingCogsMap.keys(),
      ...closingCostedRevMap.keys(),
      ...closingUncostedRevMap.keys(),
      ...closingCogsMap.keys(),
      ...openingState.feesByChannel.keys(),
      ...closingState.feesByChannel.keys(),
    ]);

    const splitChannelFee = (fee: number, costedRev: number, uncostedRev: number): number => {
      if (fee === 0) return 0;
      const alloc = allocateAmount(fee, [
        { key: 'costed', weight: Math.abs(costedRev) },
        { key: 'uncosted', weight: Math.abs(uncostedRev) },
      ]);
      if (alloc.size === 0) {
        return ticketAllLinesUncosted ? 0 : fee;
      }
      return alloc.get('costed') ?? 0;
    };

    let ticketMethodOpeningCostedRev = 0;
    let ticketMethodClosingCostedRev = 0;
    let ticketMethodOpeningUncostedRev = 0;
    let ticketMethodClosingUncostedRev = 0;
    let ticketMethodOpeningCogs = 0;
    let ticketMethodClosingCogs = 0;
    let ticketMethodFeesDelta = 0;
    let ticketMethodCostedFeesDelta = 0;
    let ticketAllFeesDelta = 0;
    let ticketAllCostedFeesDelta = 0;
    const uncostedLines = ticket.lines.filter(line => isUncostedByItem.get(line.saleItemId));

    for (const channelKey of touchedKeys) {
      const meta = metaByKey.get(channelKey);
      if (!meta) continue;
      const oCostedRev = openingCostedRevMap.get(channelKey) ?? 0;
      const oUncostedRev = openingUncostedRevMap.get(channelKey) ?? 0;
      const cCostedRev = closingCostedRevMap.get(channelKey) ?? 0;
      const cUncostedRev = closingUncostedRevMap.get(channelKey) ?? 0;
      const oCogs = openingCogsMap.get(channelKey) ?? 0;
      const cCogs = closingCogsMap.get(channelKey) ?? 0;
      const oFee =
        !hasOpeningQty && openingRevenue === 0 && openingCogs === 0
          ? 0
          : (openingState.feesByChannel.get(channelKey) ?? 0);
      const cFee =
        !hasRemainingQty && closingRevenue === 0 && closingCogs === 0
          ? 0
          : (closingState.feesByChannel.get(channelKey) ?? 0);
      const oCostedFee = splitChannelFee(oFee, oCostedRev, oUncostedRev);
      const cCostedFee = splitChannelFee(cFee, cCostedRev, cUncostedRev);

      const costedRevDelta = roundMoney(cCostedRev - oCostedRev);
      const uncostedRevDelta = roundMoney(cUncostedRev - oUncostedRev);
      const revDelta = roundMoney(costedRevDelta + uncostedRevDelta);
      const cogsDelta = roundMoney(cCogs - oCogs);
      const feeDelta = roundMoney(cFee - oFee);
      const costedFeeDelta = roundMoney(cCostedFee - oCostedFee);
      ticketAllFeesDelta = roundMoney(ticketAllFeesDelta + feeDelta);
      ticketAllCostedFeesDelta = roundMoney(ticketAllCostedFeesDelta + costedFeeDelta);

      if (
        revDelta !== 0 ||
        costedRevDelta !== 0 ||
        uncostedRevDelta !== 0 ||
        cogsDelta !== 0 ||
        feeDelta !== 0 ||
        costedFeeDelta !== 0
      ) {
        const bucket = getChannelBucket(meta);
        bucket.revenue = roundMoney(bucket.revenue + revDelta);
        bucket.costedRevenue = roundMoney(bucket.costedRevenue + costedRevDelta);
        bucket.uncostedRevenue = roundMoney(bucket.uncostedRevenue + uncostedRevDelta);
        bucket.cogs = roundMoney(bucket.cogs + cogsDelta);
        bucket.fees = roundMoney(bucket.fees + feeDelta);
        bucket.costedFees = roundMoney(bucket.costedFees + costedFeeDelta);
        if (uncostedRevDelta !== 0 && uncostedLines.length > 0) {
          const chOpeningLineUncosted = allocateAmount(
            oUncostedRev,
            lineSplitWeights(uncostedLines, line => positions.get(line.saleItemId)?.opening.revenue)
          );
          const chClosingLineUncosted = allocateAmount(
            cUncostedRev,
            lineSplitWeights(uncostedLines, line => positions.get(line.saleItemId)?.closing.revenue)
          );
          for (const line of uncostedLines) {
            const chLineDelta = roundMoney(
              (chClosingLineUncosted.get(line.saleItemId) ?? 0) -
                (chOpeningLineUncosted.get(line.saleItemId) ?? 0)
            );
            if (chLineDelta !== 0) {
              bucket.uncostedLineIds.add(line.saleItemId);
            }
          }
        }
      }

      if (paymentMethod && meta.method === paymentMethod) {
        ticketMethodOpeningCostedRev = roundMoney(ticketMethodOpeningCostedRev + oCostedRev);
        ticketMethodClosingCostedRev = roundMoney(ticketMethodClosingCostedRev + cCostedRev);
        ticketMethodOpeningUncostedRev = roundMoney(ticketMethodOpeningUncostedRev + oUncostedRev);
        ticketMethodClosingUncostedRev = roundMoney(ticketMethodClosingUncostedRev + cUncostedRev);
        ticketMethodOpeningCogs = roundMoney(ticketMethodOpeningCogs + oCogs);
        ticketMethodClosingCogs = roundMoney(ticketMethodClosingCogs + cCogs);
        ticketMethodFeesDelta = roundMoney(ticketMethodFeesDelta + feeDelta);
        ticketMethodCostedFeesDelta = roundMoney(ticketMethodCostedFeesDelta + costedFeeDelta);
      }
    }

    const closingHasFilteredMethod =
      !paymentMethod || closingState.weights.some(w => w.method === paymentMethod);

    if (ticket.completedAt >= fromDate && hasRemainingQty) {
      for (const entry of closingState.weights) {
        getChannelBucket(entry).salesIds.add(ticket.saleId);
      }
    }

    if (!paymentMethod) {
      acc.totalFees = roundMoney(acc.totalFees + ticketAllFeesDelta);
      acc.totalCostedFees = roundMoney(acc.totalCostedFees + ticketAllCostedFeesDelta);
      for (const line of ticket.lines) {
        const position = positions.get(line.saleItemId);
        if (!position) continue;
        const isUncosted = isUncostedByItem.get(line.saleItemId) ?? false;
        const lineRevenue = roundMoney(position.closing.revenue - position.opening.revenue);
        const lineCostedRevenue = isUncosted ? 0 : lineRevenue;
        const lineUncostedRevenue = isUncosted ? lineRevenue : 0;
        const baseQuantity = roundQuantity(position.closing.quantity - position.opening.quantity);
        if (line.completedAt >= fromDate && position.closing.quantity > 0) {
          summarySaleIds.add(line.saleId);
          acc.remainingLineCount += 1;
        }
        const lineUncostedCount =
          isUncosted &&
          line.completedAt >= fromDate &&
          position.closing.quantity > 0 &&
          position.closing.revenue > 0
            ? 1
            : 0;
        const hasLots = lotCostByItem.has(line.saleItemId);
        const lineCogs = roundMoney(position.closing.cogs - position.opening.cogs);

        acc.totalRevenue = roundMoney(acc.totalRevenue + lineRevenue);
        acc.totalCostedRevenue = roundMoney(acc.totalCostedRevenue + lineCostedRevenue);
        acc.totalUncostedRevenue = roundMoney(acc.totalUncostedRevenue + lineUncostedRevenue);
        acc.uncostedLineCount += lineUncostedCount;
        if (hasLots) acc.totalCogsFromLots = roundMoney(acc.totalCogsFromLots + lineCogs);
        else acc.totalCogsFromSnapshot = roundMoney(acc.totalCogsFromSnapshot + lineCogs);

        const existing = perProduct.get(line.productId);
        if (existing) {
          existing.quantity = roundQuantity(existing.quantity + baseQuantity);
          existing.revenue = roundMoney(existing.revenue + lineRevenue);
          existing.costedRevenue = roundMoney(existing.costedRevenue + lineCostedRevenue);
          existing.uncostedRevenue = roundMoney(existing.uncostedRevenue + lineUncostedRevenue);
          existing.uncostedLineCount += lineUncostedCount;
          existing.cogs = roundMoney(existing.cogs + lineCogs);
        } else {
          perProduct.set(line.productId, {
            productId: line.productId,
            name: line.name,
            sku: line.sku,
            quantity: baseQuantity,
            revenue: lineRevenue,
            costedRevenue: lineCostedRevenue,
            uncostedRevenue: lineUncostedRevenue,
            uncostedLineCount: lineUncostedCount,
            cogs: lineCogs,
            grossProfit: 0,
            grossMarginPct: 0,
          });
        }
      }
    } else {
      // Filtered view: allocate this method's exact opening & closing ticket share across lines.
      acc.totalFees = roundMoney(acc.totalFees + ticketMethodFeesDelta);
      acc.totalCostedFees = roundMoney(acc.totalCostedFees + ticketMethodCostedFeesDelta);
      const costedLines = ticket.lines.filter(line => !isUncostedByItem.get(line.saleItemId));
      const openingLineCostedRev = allocateAmount(
        ticketMethodOpeningCostedRev,
        lineSplitWeights(costedLines, line => positions.get(line.saleItemId)?.opening.revenue)
      );
      const closingLineCostedRev = allocateAmount(
        ticketMethodClosingCostedRev,
        lineSplitWeights(costedLines, line => positions.get(line.saleItemId)?.closing.revenue)
      );
      const openingLineUncostedRev = allocateAmount(
        ticketMethodOpeningUncostedRev,
        lineSplitWeights(uncostedLines, line => positions.get(line.saleItemId)?.opening.revenue)
      );
      const closingLineUncostedRev = allocateAmount(
        ticketMethodClosingUncostedRev,
        lineSplitWeights(uncostedLines, line => positions.get(line.saleItemId)?.closing.revenue)
      );
      const openingLineCogs = allocateAmount(
        ticketMethodOpeningCogs,
        lineSplitWeights(ticket.lines, line => positions.get(line.saleItemId)?.opening.cogs)
      );
      const closingLineCogs = allocateAmount(
        ticketMethodClosingCogs,
        lineSplitWeights(ticket.lines, line => positions.get(line.saleItemId)?.closing.cogs)
      );

      const openingTotalW = openingState.weights.reduce((s, w) => roundMoney(s + w.weight), 0);
      const openingMethodW = openingState.weights
        .filter(w => w.method === paymentMethod)
        .reduce((s, w) => roundMoney(s + w.weight), 0);
      const closingTotalW = closingState.weights.reduce((s, w) => roundMoney(s + w.weight), 0);
      const closingMethodW = closingState.weights
        .filter(w => w.method === paymentMethod)
        .reduce((s, w) => roundMoney(s + w.weight), 0);

      const openingQtyTotal =
        openingTotalW > 0
          ? roundQuantity(
              (ticket.lines.reduce(
                (s, l) => roundQuantity(s + (positions.get(l.saleItemId)?.opening.quantity ?? 0)),
                0
              ) *
                openingMethodW) /
                openingTotalW
            )
          : 0;
      const closingQtyTotal =
        closingTotalW > 0
          ? roundQuantity(
              (ticket.lines.reduce(
                (s, l) => roundQuantity(s + (positions.get(l.saleItemId)?.closing.quantity ?? 0)),
                0
              ) *
                closingMethodW) /
                closingTotalW
            )
          : 0;
      const openingLineQty = allocateQuantity(
        openingQtyTotal,
        ticket.lines.map(l => ({
          key: l.saleItemId,
          weight: positions.get(l.saleItemId)?.opening.quantity ?? 0,
        }))
      );
      const closingLineQty = allocateQuantity(
        closingQtyTotal,
        ticket.lines.map(l => ({
          key: l.saleItemId,
          weight: positions.get(l.saleItemId)?.closing.quantity ?? 0,
        }))
      );

      for (const line of ticket.lines) {
        const position = positions.get(line.saleItemId);
        if (!position) continue;
        const isUncosted = isUncostedByItem.get(line.saleItemId) ?? false;
        const lineCostedRevenue = roundMoney(
          (closingLineCostedRev.get(line.saleItemId) ?? 0) -
            (openingLineCostedRev.get(line.saleItemId) ?? 0)
        );
        const lineUncostedRevenue = roundMoney(
          (closingLineUncostedRev.get(line.saleItemId) ?? 0) -
            (openingLineUncostedRev.get(line.saleItemId) ?? 0)
        );
        const lineRevenue = roundMoney(lineCostedRevenue + lineUncostedRevenue);
        const lineCogs = roundMoney(
          (closingLineCogs.get(line.saleItemId) ?? 0) - (openingLineCogs.get(line.saleItemId) ?? 0)
        );
        const baseQuantity = roundQuantity(
          (closingLineQty.get(line.saleItemId) ?? 0) - (openingLineQty.get(line.saleItemId) ?? 0)
        );
        if (
          closingHasFilteredMethod &&
          line.completedAt >= fromDate &&
          position.closing.quantity > 0
        ) {
          summarySaleIds.add(line.saleId);
          acc.remainingLineCount += 1;
        }
        const closingAllocatedUncostedRev = closingLineUncostedRev.get(line.saleItemId) ?? 0;
        const lineUncostedCount =
          isUncosted &&
          closingHasFilteredMethod &&
          line.completedAt >= fromDate &&
          position.closing.quantity > 0 &&
          closingAllocatedUncostedRev > 0
            ? 1
            : 0;
        if (lineRevenue === 0 && lineCogs === 0 && baseQuantity === 0 && lineUncostedCount === 0) {
          continue;
        }

        acc.totalRevenue = roundMoney(acc.totalRevenue + lineRevenue);
        acc.totalCostedRevenue = roundMoney(acc.totalCostedRevenue + lineCostedRevenue);
        acc.totalUncostedRevenue = roundMoney(acc.totalUncostedRevenue + lineUncostedRevenue);
        acc.uncostedLineCount += lineUncostedCount;
        if (lotCostByItem.has(line.saleItemId)) {
          acc.totalCogsFromLots = roundMoney(acc.totalCogsFromLots + lineCogs);
        } else {
          acc.totalCogsFromSnapshot = roundMoney(acc.totalCogsFromSnapshot + lineCogs);
        }

        const existing = perProduct.get(line.productId);
        if (existing) {
          existing.quantity = roundQuantity(existing.quantity + baseQuantity);
          existing.revenue = roundMoney(existing.revenue + lineRevenue);
          existing.costedRevenue = roundMoney(existing.costedRevenue + lineCostedRevenue);
          existing.uncostedRevenue = roundMoney(existing.uncostedRevenue + lineUncostedRevenue);
          existing.uncostedLineCount += lineUncostedCount;
          existing.cogs = roundMoney(existing.cogs + lineCogs);
        } else {
          perProduct.set(line.productId, {
            productId: line.productId,
            name: line.name,
            sku: line.sku,
            quantity: baseQuantity,
            revenue: lineRevenue,
            costedRevenue: lineCostedRevenue,
            uncostedRevenue: lineUncostedRevenue,
            uncostedLineCount: lineUncostedCount,
            cogs: lineCogs,
            grossProfit: 0,
            grossMarginPct: 0,
          });
        }
      }
    }
  }
}

function finalizeCommercialProfitMarginReport(
  acc: ProfitMarginAccumulator,
  limit: number
): Omit<ProfitMarginReport, 'inventoryShrinkage'> {
  const {
    perChannel,
    perProduct,
    summarySaleIds,
    totalRevenue,
    totalCostedRevenue,
    totalUncostedRevenue,
    uncostedLineCount,
    totalCogsFromLots,
    totalCogsFromSnapshot,
    totalFees,
    totalCostedFees,
    remainingLineCount,
  } = acc;

  const productRows = [...perProduct.values()]
    .filter(
      row =>
        row.quantity !== 0 ||
        row.revenue !== 0 ||
        row.cogs !== 0 ||
        row.uncostedRevenue !== 0 ||
        row.uncostedLineCount > 0
    )
    .map(row => {
      const grossProfit = roundMoney(row.costedRevenue - row.cogs);
      return {
        ...row,
        grossProfit,
        grossMarginPct: isPurelyUncostedRow(row) ? null : marginPct(grossProfit, row.costedRevenue),
      };
    });
  productRows.sort(
    (a, b) =>
      b.grossProfit - a.grossProfit ||
      Number(isPurelyUncostedRow(a)) - Number(isPurelyUncostedRow(b)) ||
      Math.abs(b.uncostedRevenue) - Math.abs(a.uncostedRevenue) ||
      a.name.localeCompare(b.name)
  );
  const losingRows = productRows
    .filter(row => row.grossProfit < 0)
    .sort((a, b) => a.grossProfit - b.grossProfit || a.name.localeCompare(b.name));
  const uncostedRows = productRows
    .filter(row => row.uncostedRevenue !== 0 || row.uncostedLineCount > 0)
    .sort(
      (a, b) =>
        Math.abs(b.uncostedRevenue) - Math.abs(a.uncostedRevenue) || a.name.localeCompare(b.name)
    );

  // Build channel rows and roll them up into `byPaymentMethod` so both views conserve every cent.
  const byPaymentChannel: ProfitMarginPaymentChannelRow[] = [];
  const methodRollup = new Map<
    PaymentMethod,
    {
      salesIds: Set<string>;
      uncostedLineIds: Set<string>;
      revenue: number;
      costedRevenue: number;
      uncostedRevenue: number;
      cogs: number;
      fees: number;
      costedFees: number;
    }
  >();

  for (const bucket of perChannel.values()) {
    if (
      bucket.salesIds.size === 0 &&
      bucket.uncostedLineIds.size === 0 &&
      bucket.revenue === 0 &&
      bucket.costedRevenue === 0 &&
      bucket.uncostedRevenue === 0 &&
      bucket.cogs === 0 &&
      bucket.fees === 0 &&
      bucket.costedFees === 0
    ) {
      continue;
    }
    const grossProfit = roundMoney(bucket.costedRevenue - bucket.cogs);
    const netProfit = roundMoney(grossProfit - bucket.costedFees);
    byPaymentChannel.push({
      channelKey: bucket.channelKey,
      method: bucket.method,
      channelLabel: bucket.channelLabel,
      transferDestinationId: bucket.transferDestinationId,
      salesCount: bucket.salesIds.size,
      revenue: bucket.revenue,
      costedRevenue: bucket.costedRevenue,
      uncostedRevenue: bucket.uncostedRevenue,
      uncostedLineCount: bucket.uncostedLineIds.size,
      cogs: bucket.cogs,
      grossProfit,
      grossMarginPct: marginPct(grossProfit, bucket.costedRevenue),
      fees: bucket.fees,
      costedFees: bucket.costedFees,
      netProfit,
      netMarginPct: marginPct(netProfit, bucket.costedRevenue),
    });

    let rollup = methodRollup.get(bucket.method);
    if (!rollup) {
      rollup = {
        salesIds: new Set<string>(),
        uncostedLineIds: new Set<string>(),
        revenue: 0,
        costedRevenue: 0,
        uncostedRevenue: 0,
        cogs: 0,
        fees: 0,
        costedFees: 0,
      };
      methodRollup.set(bucket.method, rollup);
    }
    for (const id of bucket.salesIds) rollup.salesIds.add(id);
    for (const id of bucket.uncostedLineIds) rollup.uncostedLineIds.add(id);
    rollup.revenue = roundMoney(rollup.revenue + bucket.revenue);
    rollup.costedRevenue = roundMoney(rollup.costedRevenue + bucket.costedRevenue);
    rollup.uncostedRevenue = roundMoney(rollup.uncostedRevenue + bucket.uncostedRevenue);
    rollup.cogs = roundMoney(rollup.cogs + bucket.cogs);
    rollup.fees = roundMoney(rollup.fees + bucket.fees);
    rollup.costedFees = roundMoney(rollup.costedFees + bucket.costedFees);
  }

  byPaymentChannel.sort(
    (a, b) =>
      b.netProfit - a.netProfit ||
      b.grossProfit - a.grossProfit ||
      b.revenue - a.revenue ||
      a.channelKey.localeCompare(b.channelKey)
  );

  const byPaymentMethod: ProfitMarginPaymentMethodRow[] = [];
  for (const [method, rollup] of methodRollup) {
    if (
      rollup.salesIds.size === 0 &&
      rollup.uncostedLineIds.size === 0 &&
      rollup.revenue === 0 &&
      rollup.costedRevenue === 0 &&
      rollup.uncostedRevenue === 0 &&
      rollup.cogs === 0 &&
      rollup.fees === 0 &&
      rollup.costedFees === 0
    ) {
      continue;
    }
    const grossProfit = roundMoney(rollup.costedRevenue - rollup.cogs);
    const netProfit = roundMoney(grossProfit - rollup.costedFees);
    byPaymentMethod.push({
      method,
      salesCount: rollup.salesIds.size,
      revenue: rollup.revenue,
      costedRevenue: rollup.costedRevenue,
      uncostedRevenue: rollup.uncostedRevenue,
      uncostedLineCount: rollup.uncostedLineIds.size,
      cogs: rollup.cogs,
      grossProfit,
      grossMarginPct: marginPct(grossProfit, rollup.costedRevenue),
      fees: rollup.fees,
      costedFees: rollup.costedFees,
      netProfit,
      netMarginPct: marginPct(netProfit, rollup.costedRevenue),
    });
  }
  byPaymentMethod.sort(
    (a, b) =>
      b.netProfit - a.netProfit ||
      b.grossProfit - a.grossProfit ||
      b.revenue - a.revenue ||
      a.method.localeCompare(b.method)
  );

  const totalCogs = roundMoney(totalCogsFromLots + totalCogsFromSnapshot);
  const grossProfit = roundMoney(totalCostedRevenue - totalCogs);
  const netProfit = roundMoney(grossProfit - totalCostedFees);

  return {
    summary: {
      revenue: totalRevenue,
      costedRevenue: totalCostedRevenue,
      uncostedRevenue: totalUncostedRevenue,
      uncostedLineCount,
      uncostedProductCount: uncostedRows.length,
      cogs: totalCogs,
      cogsFromLots: totalCogsFromLots,
      cogsFromSnapshot: totalCogsFromSnapshot,
      grossProfit,
      grossMarginPct: marginPct(grossProfit, totalCostedRevenue),
      fees: totalFees,
      costedFees: totalCostedFees,
      netProfit,
      netMarginPct: marginPct(netProfit, totalCostedRevenue),
      salesCount: summarySaleIds.size,
      lineCount: remainingLineCount,
    },
    products: productRows.slice(0, limit),
    productCount: productRows.length,
    losingProducts: losingRows.slice(0, limit),
    losingProductCount: losingRows.length,
    uncostedProducts: uncostedRows.slice(0, limit),
    uncostedProductCount: uncostedRows.length,
    byPaymentMethod,
    byPaymentChannel,
  };
}
