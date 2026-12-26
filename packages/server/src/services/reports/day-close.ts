/**
 * day-close ritual summary.
 *
 * Computes everything the post-close screen shows for the day a cash session
 * was closed on: the day's realized sales, the session's over/short outcome,
 * the top products, the day's real gross margin (per-lot COGS via the
 * ledger), the tenant's balanced-close streak, and the owner-only
 * pulse comparison against the same weekday one week earlier.
 *
 * Role gating happens HERE, not in the client: the closer is usually a
 * cashier, and margin/profit are owner data (same philosophy as the
 * blind close). With `includeProfit: false` the summary strips `margin` to
 * null and the top products carry revenue only, re-ranked by revenue.
 *
 * Day boundaries are UTC calendar days over `closed_at` / `created_at`.
 * `dashboard.summary` now reports tenant business days on completion time,
 * so the two can attribute a sale near local midnight to different days
 * until day close adopts the tenant calendar as well.
 *
 * @module services/reports/day-close
 */

import { and, asc, desc, eq, gte, isNotNull, lte, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { cashSessions, products, sales } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import { evaluateCashierClosingNoteEligibility } from '../../application/cash-sessions/cashierClosingNoteEligibility.js';
import { DAY_CLOSE_BALANCED_EPSILON } from './day-close-constants.js';
import { computeProfitMarginReport, isPurelyUncostedRow } from './profit-margin.js';
import { windowReturnedAmountSql } from './net-sales.js';
import { buildProductRevenueQuery } from './product-revenue.js';

export { DAY_CLOSE_BALANCED_EPSILON };

/** How far back the streak scan looks. A 90-day cap bounds the query and is
 * far beyond any realistic display need ("90+ días" reads as legendary). */
const STREAK_LOOKBACK_DAYS = 90;
const DAY_CLOSE_TOP_PRODUCT_LIMIT = 3;
const PULSE_COMPARISON_DAYS = 7;
const MILLISECONDS_PER_DAY = 24 * 60 * 60 * 1000;

/** One top product of the day. Profit fields are present only when the
 * caller may see owner data (`includeProfit`); `null` otherwise. */
export interface DayCloseTopProduct {
  productId: string;
  name: string;
  sku: string;
  revenue: number;
  grossProfit: number | null;
  grossMarginPct: number | null;
}

/**
 * The full ritual payload. `margin` is `null` for viewers without profit
 * access (cashiers); `streakDays` counts consecutive calendar days (ending on
 * the session's close day) where EVERY closed session of the tenant was
 * balanced — days without closed sessions are transparent (they neither
 * extend nor break the streak).
 */
export interface DayCloseSummary {
  session: {
    registerName: string;
    closedAt: string;
    actualCount: number | null;
    overShort: number | null;
    balanced: boolean;
    cashierClosingNote: string | null;
    cashierClosingNoteAt: string | null;
    canSubmitCashierClosingNote: boolean;
  };
  day: {
    /** UTC calendar day (YYYY-MM-DD) the summary covers. */
    date: string;
    salesCount: number;
    revenue: number;
  };
  /** aggregate-only business pulse. Kept null for cashiers so the
   * previous-period revenue signal is role-gated alongside owner margin. */
  pulse: {
    averageTicket: number;
    previousWeekRevenue: number;
    /** Percentage delta vs the same weekday one week earlier. Null when the
     * previous period has no positive revenue and no finite baseline exists. */
    revenueChangePct: number | null;
  } | null;
  /**
   * same-weekday-last-week comparison for the shareable pulse.
   * Revenue only (no owner data leaks through it); null when that day had
   * zero eligible sales, so the pulse can say "sin referencia" instead of
   * rendering a division by zero.
   */
  previousWeek: { revenue: number } | null;
  topProducts: DayCloseTopProduct[];
  margin: {
    grossProfit: number | null;
    grossMarginPct: number | null;
    uncostedRevenue: number;
  } | null;
  streakDays: number;
}

interface ComputeDayCloseSummaryInput {
  tenantId: string;
  sessionId: string;
  /** Authenticated caller; owns the session-ownership check below. */
  viewerUserId: string;
  /** True when the viewer may see owner data (margin/COGS). Visibility
   * ONLY — deliberately independent from the access-control flag below so a
   * future revenue-only privileged view cannot accidentally lose access to
   * other cashiers' sessions. */
  includeProfit: boolean;
  /** True when the viewer may summarize sessions closed by OTHER cashiers
   * (manager/admin today). Access control ONLY. */
  canViewAnyCashierSession: boolean;
  /** Tenant IANA timezone used for cashier closing note business-day checks. */
  timeZone?: string;
  /** Optional clock override for deterministic tests. */
  now?: Date;
}

/** UTC day (YYYY-MM-DD) of an ISO timestamp. */
function utcDayOf(iso: string): string {
  return iso.slice(0, 10);
}

function utcDayOffset(day: string, offsetDays: number): string {
  return new Date(Date.parse(`${day}T00:00:00.000Z`) + offsetDays * MILLISECONDS_PER_DAY)
    .toISOString()
    .slice(0, 10);
}

function percentageChange(current: number, previous: number): number | null {
  if (previous <= 0) return null;
  const rounded = Math.round(((current - previous) / previous) * 1_000) / 10;
  return Object.is(rounded, -0) ? 0 : rounded;
}

export function computeDayCloseSummary(
  db: DatabaseInstance,
  input: ComputeDayCloseSummaryInput
): DayCloseSummary {
  const session = db
    .select({
      registerName: cashSessions.registerName,
      cashierId: cashSessions.cashierId,
      status: cashSessions.status,
      closedAt: cashSessions.closedAt,
      actualCount: cashSessions.actualCount,
      overShort: cashSessions.overShort,
      differenceReason: cashSessions.differenceReason,
      cashierClosingNote: cashSessions.cashierClosingNote,
      cashierClosingNoteAt: cashSessions.cashierClosingNoteAt,
    })
    .from(cashSessions)
    .where(and(eq(cashSessions.tenantId, input.tenantId), eq(cashSessions.id, input.sessionId)))
    .get();

  if (!session || (!input.canViewAnyCashierSession && session.cashierId !== input.viewerUserId)) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'CASH_SESSION_NOT_FOUND',
      message: 'Cash session not found for this tenant',
      details: { sessionId: input.sessionId },
    });
  }
  if (session.status !== 'closed' || !session.closedAt) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CASH_SESSION_NOT_CLOSED',
      message: 'The day-close summary is only available for a closed session',
      details: { sessionId: input.sessionId },
    });
  }

  const day = utcDayOf(session.closedAt);
  const dayStart = `${day}T00:00:00.000Z`;
  const dayEnd = `${day}T23:59:59.999Z`;

  // Realized revenue of the day — the same dated-event model dashboard.summary
  // and the companion snapshot use, so every surface tells one story.
  //
  // RESTATEMENT NOTICE. Because a refund now lands on the day it was booked
  // rather than on the day its ticket was sold, a day close recomputed after
  // a later return shows a different revenue figure than the one the operator
  // signed. That is the deliberate trade of dated events: the number is
  // correct for the period, but it is no longer frozen at signature time. If
  // a signed close must never move, this specific call is the one to pin.
  // Half-open refund window: the day after, not the inclusive dayEnd used by
  // the createdAt comparisons around it.
  const dayEndExclusive = `${utcDayOffset(day, 1)}T00:00:00.000Z`;
  const dayRefunds = windowReturnedAmountSql(input.tenantId, dayStart, dayEndExclusive);
  const dayStats = db
    .select({
      salesCount: sql<number>`sum(case when ${sales.returnState} is null or ${sales.returnState} != 'refunded' then 1 else 0 end)`,
      revenue: sql<number>`round(coalesce(sum(${sales.total}), 0) - ${dayRefunds}, 2)`,
    })
    .from(sales)
    .where(
      and(
        eq(sales.tenantId, input.tenantId),
        eq(sales.status, 'completed'),
        gte(sales.createdAt, dayStart),
        lte(sales.createdAt, dayEnd)
      )
    )
    .get();
  const salesCount = dayStats?.salesCount ?? 0;
  // the SQL float sum is a monetary accumulation; round it once
  // before deriving every  pulse metric.
  const revenue = roundMoney(dayStats?.revenue ?? 0);

  // same weekday last week, for the shareable pulse comparison.
  const prevWeekDay = new Date(Date.parse(dayStart) - 7 * 24 * 60 * 60 * 1000)
    .toISOString()
    .slice(0, 10);
  const prevWeekStart = `${prevWeekDay}T00:00:00.000Z`;
  const prevWeekEnd = `${prevWeekDay}T23:59:59.999Z`;
  const prevWeekEndExclusive = `${utcDayOffset(prevWeekDay, 1)}T00:00:00.000Z`;
  const prevWeekRefunds = windowReturnedAmountSql(
    input.tenantId,
    prevWeekStart,
    prevWeekEndExclusive
  );
  const prevWeekStats = db
    .select({
      salesCount: sql<number>`sum(case when ${sales.returnState} is null or ${sales.returnState} != 'refunded' then 1 else 0 end)`,
      revenue: sql<number>`round(coalesce(sum(${sales.total}), 0) - ${prevWeekRefunds}, 2)`,
    })
    .from(sales)
    .where(
      and(
        eq(sales.tenantId, input.tenantId),
        eq(sales.status, 'completed'),
        gte(sales.createdAt, prevWeekStart),
        lte(sales.createdAt, prevWeekEnd)
      )
    )
    .get();
  const previousWeek =
    (prevWeekStats?.salesCount ?? 0) > 0
      ? { revenue: roundMoney(prevWeekStats?.revenue ?? 0) }
      : null;

  let topProducts: DayCloseTopProduct[];
  let margin: DayCloseSummary['margin'];
  let pulse: DayCloseSummary['pulse'];
  if (input.includeProfit) {
    // Owner view: real per-lot COGS/margin from , bounded to the three
    // profit leaders the ritual renders.
    const profitReport = computeProfitMarginReport(db, {
      tenantId: input.tenantId,
      fromDate: dayStart,
      toDate: dayEnd,
      limit: DAY_CLOSE_TOP_PRODUCT_LIMIT,
    });
    topProducts = profitReport.products.map(row => ({
      productId: row.productId,
      name: row.name,
      sku: row.sku,
      revenue: row.revenue,
      grossProfit: isPurelyUncostedRow(row) ? null : row.grossProfit,
      grossMarginPct: row.grossMarginPct,
    }));
    margin = isPurelyUncostedRow(profitReport.summary)
      ? {
          grossProfit: null,
          grossMarginPct: null,
          uncostedRevenue: profitReport.summary.uncostedRevenue,
        }
      : {
          grossProfit: profitReport.summary.grossProfit,
          grossMarginPct: profitReport.summary.grossMarginPct,
          uncostedRevenue: profitReport.summary.uncostedRevenue,
        };

    // owner pulse compares identical UTC calendar windows. This
    // intentionally follows the existing day-close/dashboard boundary until
    // the tracked tenant-timezone follow-up moves both surfaces together.
    const previousWeekDay = utcDayOffset(day, -PULSE_COMPARISON_DAYS);
    const previousWeekStart = `${previousWeekDay}T00:00:00.000Z`;
    const previousWeekEnd = `${previousWeekDay}T23:59:59.999Z`;
    const previousWeekEndExclusive = `${utcDayOffset(previousWeekDay, 1)}T00:00:00.000Z`;
    // Dated events here too, so the pulse compares like with like against the
    // day revenue computed above.
    const previousWeekRefunds = windowReturnedAmountSql(
      input.tenantId,
      previousWeekStart,
      previousWeekEndExclusive
    );
    const previousWeekStats = db
      .select({
        revenue: sql<number>`round(coalesce(sum(${sales.total}), 0) - ${previousWeekRefunds}, 2)`,
      })
      .from(sales)
      .where(
        and(
          eq(sales.tenantId, input.tenantId),
          eq(sales.status, 'completed'),
          gte(sales.createdAt, previousWeekStart),
          lte(sales.createdAt, previousWeekEnd)
        )
      )
      .get();
    const previousWeekRevenue = roundMoney(previousWeekStats?.revenue ?? 0);
    pulse = {
      averageTicket: salesCount > 0 ? roundMoney(revenue / salesCount) : 0,
      previousWeekRevenue,
      revenueChangePct: percentageChange(revenue, previousWeekRevenue),
    };
  } else {
    // Cashier view: do not compute owner-only COGS/margin at all. Aggregate
    // revenue directly and let SQLite enforce the top-three bound, avoiding
    // both profit-order leakage and an unbounded JS materialization.
    const realized = buildProductRevenueQuery(db, {
      tenantId: input.tenantId,
      fromDate: dayStart,
      toDate: dayEnd,
    });
    const productRevenue = sql<number>`round(coalesce(sum(${realized.revenue}), 0), 2)`;
    const revenueLeaders = db
      .with(realized.returns, realized.lines, realized.weights)
      .select({
        productId: realized.weights.productId,
        name: products.name,
        sku: products.sku,
        revenue: productRevenue,
      })
      .from(realized.weights)
      .innerJoin(
        products,
        and(eq(realized.weights.productId, products.id), eq(products.tenantId, input.tenantId))
      )
      .where(sql`${realized.weights.baseQuantity} > 0`)
      .groupBy(realized.weights.productId, products.name, products.sku)
      .orderBy(desc(productRevenue), asc(products.name), asc(realized.weights.productId))
      .limit(DAY_CLOSE_TOP_PRODUCT_LIMIT)
      .all();

    topProducts = revenueLeaders.map(row => ({
      productId: row.productId,
      name: row.name,
      sku: row.sku,
      // aggregated monetary values cross the money boundary here.
      revenue: roundMoney(row.revenue),
      grossProfit: null,
      grossMarginPct: null,
    }));
    margin = null;
    pulse = null;
  }

  // Streak: one grouped scan of the tenant's closed sessions, then walk the
  // days backwards from the session's close day. Days without sessions are
  // transparent; a day with any unbalanced close breaks the streak.
  const lookbackStart = new Date(
    Date.parse(dayStart) - (STREAK_LOOKBACK_DAYS - 1) * MILLISECONDS_PER_DAY
  ).toISOString();
  const dayRows = db
    .select({
      day: sql<string>`date(${cashSessions.closedAt})`,
      maxAbsOverShort: sql<number>`max(abs(coalesce(${cashSessions.overShort}, 0)))`,
    })
    .from(cashSessions)
    .where(
      and(
        eq(cashSessions.tenantId, input.tenantId),
        eq(cashSessions.status, 'closed'),
        isNotNull(cashSessions.closedAt),
        gte(cashSessions.closedAt, lookbackStart),
        sql`${cashSessions.closedAt} <= ${dayEnd}`
      )
    )
    .groupBy(sql`date(${cashSessions.closedAt})`)
    .all();

  const balancedByDay = new Map(
    dayRows.map(row => [row.day, row.maxAbsOverShort <= DAY_CLOSE_BALANCED_EPSILON])
  );
  let streakDays = 0;
  const cursor = new Date(`${day}T00:00:00.000Z`);
  for (let i = 0; i < STREAK_LOOKBACK_DAYS; i++) {
    const cursorDay = cursor.toISOString().slice(0, 10);
    const dayBalanced = balancedByDay.get(cursorDay);
    if (dayBalanced === false) break;
    if (dayBalanced === true) streakDays += 1;
    // undefined → no closed sessions that day → transparent.
    cursor.setUTCDate(cursor.getUTCDate() - 1);
  }

  const overShort = session.overShort ?? null;
  const noteEligibility = evaluateCashierClosingNoteEligibility({
    db,
    tenantId: input.tenantId,
    session: {
      id: input.sessionId,
      cashierId: session.cashierId,
      status: session.status,
      closedAt: session.closedAt,
      overShort,
      cashierClosingNote: session.cashierClosingNote,
      differenceReason: session.differenceReason,
    },
    actorUserId: input.viewerUserId,
    timeZone: input.timeZone ?? 'UTC',
    nowMs: (input.now ?? new Date()).getTime(),
  });

  return {
    session: {
      registerName: session.registerName,
      closedAt: session.closedAt,
      actualCount: session.actualCount ?? null,
      overShort,
      balanced: Math.abs(overShort ?? 0) <= DAY_CLOSE_BALANCED_EPSILON,
      cashierClosingNote: session.cashierClosingNote,
      cashierClosingNoteAt: session.cashierClosingNoteAt,
      canSubmitCashierClosingNote: noteEligibility.eligible,
    },
    previousWeek,
    day: {
      date: day,
      salesCount,
      revenue,
    },
    pulse,
    topProducts,
    margin,
    streakDays,
  };
}
