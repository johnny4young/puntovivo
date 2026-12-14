/**
 * Sales router read-side procedures (summary KPIs, list, getById, listDrafts).
 *
 * extracted verbatim from the former flat `trpc/routers/sales.ts`
 * during the megafile decomposition. Exported as a procedure record that
 * `index.ts` spreads into the assembled `salesRouter` (paths unchanged).
 *
 * @module trpc/routers/sales/queries
 */
import { and, desc, eq, gte, inArray, isNull, lt, lte, ne, or, sql } from 'drizzle-orm';
import {
  assertCanViewSaleDraft,
  parkedDraftOwnedBy,
} from '../../../application/sales/draft-ownership.js';
import { isCarriedOverSql } from '../../../application/sales/carryDraftOver.js';

import { tenantProcedure } from '../../middleware/tenant.js';
import { cashierManagerOrAdminProcedure, dashboardReadProcedure } from '../../middleware/roles.js';
import {
  cashSessions,
  customers,
  restaurantChecks,
  restaurantServices,
  restaurantTables,
  saleItems,
  sales,
} from '../../../db/schema.js';
import {
  findSaleByReceiptInput,
  getSaleInput,
  listDraftsInput,
  listSalesInput,
} from '../../schemas/sales.js';
import { getSaleRecord } from '../../../application/sales/sale-read.js';
import {
  datedRevenueSaleConditions,
  netSaleTotalSql,
  soldAtSiteCondition,
  windowReturnedAmountSql,
} from '../../../services/reports/net-sales.js';
import { getRevenueEligibleSaleConditions } from './helpers.js';
import { getElectronicInvoiceAvailability } from '../../../application/sales/electronicInvoice.js';
import { assertPairedDeviceSite, ensureTenantSite } from '../../middleware/tenantSite.js';
import { resolveTenantBusinessClock } from '../../../services/pharmacy/business-clock.js';
import { resolveUtcDayWindow } from '../../../services/reports/day-window.js';

/** The drawer a sale was rung on; its site is where the sale can be returned. */
const saleDrawer = (tenantId: string) =>
  and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, tenantId));

/** Rung at the site, or a draft whose drawer and table do not place it at another one. */
const saleReachableAtSite = (tenantId: string, siteId: string) =>
  sql`(${sales.cashSessionId} IS NULL OR ${sales.cashSessionId} IN (SELECT id FROM ${cashSessions} WHERE ${cashSessions.siteId} = ${siteId} AND ${cashSessions.tenantId} = ${tenantId})) AND (${sales.tableId} IS NULL OR ${sales.tableId} IN (SELECT id FROM ${restaurantTables} WHERE ${restaurantTables.siteId} = ${siteId} AND ${restaurantTables.tenantId} = ${tenantId}))`;

const completedInstant = sql<string>`strftime('%Y-%m-%dT%H:%M:%fZ', coalesce(${sales.checkoutCompletedAt}, ${sales.createdAt}))`;

export const salesQueryProcedures = {
  /** Whether checkout may offer the buyer an electronic invoice at the active site. */
  electronicInvoiceAvailability: cashierManagerOrAdminProcedure.query(async ({ ctx }) => {
    if (!ctx.siteId) return { available: false, identificationTypes: [] };
    await ensureTenantSite(ctx.db, ctx.tenantId, ctx.siteId);
    return getElectronicInvoiceAvailability(ctx.db, ctx.tenantId, ctx.siteId);
  }),
  summary: dashboardReadProcedure.query(async ({ ctx }) => {
    const now = new Date();
    const startOfToday = new Date(now);
    startOfToday.setHours(0, 0, 0, 0);
    const endOfToday = new Date(startOfToday);
    endOfToday.setDate(endOfToday.getDate() + 1);

    const atPairedSite = soldAtSiteCondition(ctx.tenantId, ctx.pairedSiteId);
    const completedSaleConditions = [
      ...getRevenueEligibleSaleConditions(ctx.tenantId),
      atPairedSite,
    ];
    const netSaleTotal = netSaleTotalSql(ctx.tenantId);
    // Today's revenue is a PERIOD figure, so returns book as dated events:
    // gross sold today, minus refunds recorded today whatever day their sale
    // belongs to. The lifetime totals below keep the per-ticket subtraction,
    // where an unbounded window makes the two models agree anyway.
    const todayFrom = startOfToday.toISOString();
    const todayTo = endOfToday.toISOString();
    // Half-open refund window: the next day's start, not the inclusive
    // 23:59:59.999 the gross-sales comparison uses. Passing the inclusive
    // bound dropped a refund recorded in that final millisecond.
    const todayToExclusive = new Date(startOfToday.getTime() + 24 * 60 * 60 * 1000).toISOString();
    const todayRefunds = windowReturnedAmountSql(
      ctx.tenantId,
      todayFrom,
      todayToExclusive,
      ctx.pairedSiteId
    );

    const [today, totals, pending] = await Promise.all([
      ctx.db
        .select({
          total: sql<number>`round(coalesce(sum(${sales.total}), 0) - ${todayRefunds}, 2)`,
        })
        .from(sales)
        .where(
          and(
            ...datedRevenueSaleConditions(ctx.tenantId),
            atPairedSite,
            gte(sales.createdAt, todayFrom),
            lte(sales.createdAt, todayTo)
          )
        )
        .get(),
      ctx.db
        .select({
          transactionCount: sql<number>`count(*)`,
          grossTotal: sql<number>`round(coalesce(sum(${netSaleTotal}), 0), 2)`,
        })
        .from(sales)
        .where(and(...completedSaleConditions))
        .get(),
      ctx.db
        .select({
          total: sql<number>`round(coalesce(sum(${netSaleTotal}), 0), 2)`,
        })
        .from(sales)
        .where(and(...completedSaleConditions, eq(sales.paymentStatus, 'pending')))
        .get(),
    ]);

    const transactionCount = totals?.transactionCount ?? 0;
    const grossTotal = totals?.grossTotal ?? 0;

    return {
      todaySalesTotal: today?.total ?? 0,
      transactionCount,
      averageOrder: transactionCount > 0 ? grossTotal / transactionCount : 0,
      pendingPaymentsTotal: pending?.total ?? 0,
    };
  }),

  /**
   * List sales for the current tenant with pagination and filtering
   */
  list: tenantProcedure.input(listSalesInput).query(async ({ ctx, input }) => {
    const { page, perPage, customerId, status, paymentStatus, fromDate, toDate } = input;
    const offset = (page - 1) * perPage;

    const conditions = [eq(sales.tenantId, ctx.tenantId)];
    if (ctx.pairedSiteId) conditions.push(saleReachableAtSite(ctx.tenantId, ctx.pairedSiteId));
    if (customerId) conditions.push(eq(sales.customerId, customerId));
    if (status) {
      conditions.push(eq(sales.status, status));
      if (status === 'draft') {
        const actorRole = ctx.user?.role;
        if (actorRole === 'cashier') {
          conditions.push(
            sql`(
              (${sales.suspendedAt} IS NULL AND ${sales.resumedBy} = ${ctx.user!.id})
              OR (${sales.suspendedAt} IS NOT NULL AND ${parkedDraftOwnedBy(ctx.user!.id)})
            )`
          );
        } else if (actorRole === 'admin' || actorRole === 'manager') {
          conditions.push(
            sql`(${sales.suspendedAt} IS NOT NULL OR (${sales.suspendedAt} IS NULL AND ${sales.resumedBy} = ${ctx.user!.id}))`
          );
        } else {
          conditions.push(sql`1 = 0`);
        }
      }
    } else {
      // Unfiltered sales history must not expose active/parked drafts.
      conditions.push(ne(sales.status, 'draft'));
    }
    if (paymentStatus) conditions.push(eq(sales.paymentStatus, paymentStatus));
    if (fromDate) conditions.push(gte(sales.createdAt, fromDate));
    if (toDate) conditions.push(lte(sales.createdAt, toDate));

    const where = and(...conditions);

    const [items, countResult] = await Promise.all([
      ctx.db
        .select({
          id: sales.id,
          tenantId: sales.tenantId,
          saleNumber: sales.saleNumber,
          currencyCode: sales.currencyCode,
          customerId: sales.customerId,
          customerName: sql<
            string | null
          >`coalesce(${sales.customerNameSnapshot}, ${customers.name})`,
          customerNameSnapshot: sales.customerNameSnapshot,
          subtotal: sales.subtotal,
          taxAmount: sales.taxAmount,
          discountAmount: sales.discountAmount,
          total: sales.total,
          paymentMethod: sales.paymentMethod,
          paymentStatus: sales.paymentStatus,
          returnState: sales.returnState,
          status: sales.status,
          notes: sales.notes,
          createdBy: sales.createdBy,
          syncStatus: sales.syncStatus,
          syncVersion: sales.syncVersion,
          createdAt: sales.createdAt,
          updatedAt: sales.updatedAt,
          // Partial returns are one-to-many. Correlated summaries keep one
          // list row per sale so pagination/counts cannot be multiplied by
          // the number of return events. Detail/history remains authoritative
          // through getSaleRecord.
          returnId: sql<string | null>`(
            select sr.id from sale_returns sr
            where sr.sale_id = ${sales.id} and sr.tenant_id = ${ctx.tenantId}
            order by sr.created_at desc, sr.id desc limit 1
          )`,
          returnReason: sql<string | null>`(
            select sr.reason from sale_returns sr
            where sr.sale_id = ${sales.id} and sr.tenant_id = ${ctx.tenantId}
            order by sr.created_at desc, sr.id desc limit 1
          )`,
          refundAmount: sql<number>`coalesce((
            select sum(sr.refund_amount) from sale_returns sr
            where sr.sale_id = ${sales.id} and sr.tenant_id = ${ctx.tenantId}
          ), 0)`,
          returnedAt: sql<string | null>`(
            select sr.created_at from sale_returns sr
            where sr.sale_id = ${sales.id} and sr.tenant_id = ${ctx.tenantId}
            order by sr.created_at desc, sr.id desc limit 1
          )`,
        })
        .from(sales)
        .leftJoin(
          customers,
          and(eq(sales.customerId, customers.id), eq(customers.tenantId, ctx.tenantId))
        )
        .where(where)
        .orderBy(desc(sales.createdAt), desc(sales.id))
        .limit(perPage)
        .offset(offset)
        .all(),
      ctx.db
        .select({ count: sql<number>`count(*)` })
        .from(sales)
        .where(where)
        .get(),
    ]);

    const totalItems = countResult?.count ?? 0;

    return {
      items,
      page,
      perPage,
      totalItems,
      totalPages: Math.ceil(totalItems / perPage),
    };
  }),

  /** Resolve a scanned receipt (sale number, or a URL ending in it) to a completed sale. */
  findByReceipt: cashierManagerOrAdminProcedure
    .input(findSaleByReceiptInput)
    .query(({ ctx, input }) => {
      const saleNumber = receiptCodeToSaleNumber(input.code);
      const row = ctx.db
        .select({
          id: sales.id,
          saleNumber: sales.saleNumber,
          total: sales.total,
          completedAt: completedInstant,
          registerName: cashSessions.registerName,
          siteId: cashSessions.siteId,
        })
        .from(sales)
        .leftJoin(cashSessions, saleDrawer(ctx.tenantId))
        .where(
          and(
            eq(sales.tenantId, ctx.tenantId),
            eq(sales.status, 'completed'),
            // Exact and upper-cased matches keep the (tenant, sale_number) index usable.
            inArray(sales.saleNumber, [...new Set([saleNumber, saleNumber.toUpperCase()])])
          )
        )
        .get();
      if (!row) return null;
      const { siteId, ...receipt } = row;
      assertPairedDeviceSite(ctx, siteId);
      return receipt;
    }),
  /** Today's completed sales at the active site that still have something to return. */
  returnableToday: cashierManagerOrAdminProcedure.query(async ({ ctx }) => {
    if (!ctx.siteId) return [];
    const { businessDate, timezone } = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
    const day = resolveUtcDayWindow(businessDate, timezone);
    return (
      ctx.db
        .select({
          id: sales.id,
          saleNumber: sales.saleNumber,
          total: sales.total,
          currencyCode: sales.currencyCode,
          completedAt: completedInstant,
          customerName: sql<
            string | null
          >`coalesce(${sales.customerNameSnapshot}, ${customers.name})`,
          registerName: cashSessions.registerName,
        })
        .from(sales)
        // Returns run at the sale's own site, which its drawer records.
        .innerJoin(cashSessions, saleDrawer(ctx.tenantId))
        .leftJoin(
          customers,
          and(eq(sales.customerId, customers.id), eq(customers.tenantId, ctx.tenantId))
        )
        .where(
          and(
            eq(sales.tenantId, ctx.tenantId),
            eq(sales.status, 'completed'),
            eq(cashSessions.siteId, ctx.siteId),
            // A drawer closed before today cannot hold a sale completed today; the
            // date prefix also admits legacy space-separated timestamps.
            or(
              isNull(cashSessions.closedAt),
              gte(cashSessions.closedAt, day.startIso.slice(0, 10))
            ),
            or(isNull(sales.returnState), ne(sales.returnState, 'refunded')),
            gte(completedInstant, day.startIso),
            lt(completedInstant, day.endExclusiveIso)
          )
        )
        .orderBy(desc(completedInstant), desc(sales.id))
        .limit(30)
        .all()
    );
  }),
  /** Get a single sale with its line items. */
  getById: tenantProcedure.input(getSaleInput).query(async ({ ctx, input }) => {
    const sale = await getSaleRecord(ctx.db, ctx.tenantId, input.id);
    if (ctx.user) {
      assertCanViewSaleDraft(
        ctx.db,
        {
          tenantId: ctx.tenantId,
          siteId: ctx.siteId,
          userId: ctx.user.id,
          role: ctx.user.role,
        },
        sale
      );
    }
    return sale;
  }),

  /**
   * List parked drafts plus the caller's own active recovery claims. Cashiers
   * see drafts they parked, legacy ownerless parks they created, and open
   * normalized restaurant checks at the explicitly requested site, enabling
   * waiter-to-register handoff without exposing unrelated retail carts.
   * Managers and admins see every suspended draft for the tenant (optionally
   * narrowed by site).
   *
   * Returned shape is intentionally flat (no items/payments) so the
   * resume panel renders fast. The full sale is fetched via
   * `sales.resume` or `sales.getById` when the operator picks one.
   */
  listDrafts: cashierManagerOrAdminProcedure
    .input(listDraftsInput)
    .query(async ({ ctx, input }) => {
      const { page, perPage, siteId: siteFilter, search } = input;
      const offset = (page - 1) * perPage;

      if (siteFilter) {
        await ensureTenantSite(ctx.db, ctx.tenantId, siteFilter);
      }

      const conditions = [eq(sales.tenantId, ctx.tenantId), eq(sales.status, 'draft')];

      const actorRole = ctx.user?.role;
      if (actorRole === 'cashier') {
        // An active claim is visible only to its actor so a re-authenticated
        // session can recover it after local-storage loss or token expiry.
        // Parked generic retail drafts remain owner-only. Historical rows
        // migrated from an active legacy draft have no suspendedBy; createdBy
        // is the conservative compatibility owner. A normalized open check is
        // shared only when the caller deliberately requests that service's
        // site; an unfiltered query must never become tenant-wide handoff.
        conditions.push(
          siteFilter
            ? sql`(
                (${sales.suspendedAt} IS NULL AND ${sales.resumedBy} = ${ctx.user!.id})
                OR (${sales.suspendedAt} IS NOT NULL AND (
                  ${parkedDraftOwnedBy(ctx.user!.id)}
                  OR EXISTS (
                    SELECT 1
                    FROM ${restaurantChecks}
                    INNER JOIN ${restaurantServices}
                      ON ${restaurantServices.id} = ${restaurantChecks.serviceId}
                      AND ${restaurantServices.tenantId} = ${ctx.tenantId}
                    WHERE ${restaurantChecks.tenantId} = ${ctx.tenantId}
                      AND ${restaurantChecks.saleId} = ${sales.id}
                      AND ${restaurantChecks.status} = 'open'
                      AND ${restaurantServices.status} = 'open'
                      AND ${restaurantServices.siteId} = ${siteFilter}
                      AND ${restaurantServices.tableId} = ${sales.tableId}
                  )
                ))
              )`
            : sql`(
                (${sales.suspendedAt} IS NULL AND ${sales.resumedBy} = ${ctx.user!.id})
                OR (${sales.suspendedAt} IS NOT NULL AND (
                  ${parkedDraftOwnedBy(ctx.user!.id)}
                ))
              )`
        );
      } else {
        // Managers/admins see every parked draft, but an active draft remains
        // private to its current actor. Their server-side override still
        // applies when they address a known id deliberately.
        conditions.push(
          sql`(${sales.suspendedAt} IS NOT NULL OR (${sales.suspendedAt} IS NULL AND ${sales.resumedBy} = ${ctx.user!.id}))`
        );
      }

      const reachableSiteId = siteFilter ?? ctx.pairedSiteId;
      if (reachableSiteId) conditions.push(saleReachableAtSite(ctx.tenantId, reachableSiteId));

      if (search && search.length > 0) {
        const pattern = `%${search.toLowerCase()}%`;
        conditions.push(
          sql`(lower(${sales.saleNumber}) LIKE ${pattern} OR lower(coalesce(${sales.suspendedLabel}, '')) LIKE ${pattern} OR lower(coalesce((SELECT ${restaurantChecks.label} FROM ${restaurantChecks} WHERE ${restaurantChecks.tenantId} = ${ctx.tenantId} AND ${restaurantChecks.saleId} = ${sales.id} LIMIT 1), '')) LIKE ${pattern})`
        );
      }

      const where = and(...conditions);

      const [items, countResult] = await Promise.all([
        ctx.db
          .select({
            id: sales.id,
            saleNumber: sales.saleNumber,
            customerId: sales.customerId,
            customerName: customers.name,
            subtotal: sales.subtotal,
            taxAmount: sales.taxAmount,
            total: sales.total,
            notes: sales.notes,
            suspendedAt: sales.suspendedAt,
            suspendedBy: sales.suspendedBy,
            resumedBy: sales.resumedBy,
            resumedDeviceId: sales.resumedDeviceId,
            suspendedLabel: sales.suspendedLabel,
            carriedOver: isCarriedOverSql().mapWith(Boolean),
            restaurantCheckLabel: sql<
              string | null
            >`(SELECT ${restaurantChecks.label} FROM ${restaurantChecks} WHERE ${restaurantChecks.tenantId} = ${ctx.tenantId} AND ${restaurantChecks.saleId} = ${sales.id} LIMIT 1)`,
            restaurantCheckId: sql<
              string | null
            >`(SELECT ${restaurantChecks.id} FROM ${restaurantChecks} WHERE ${restaurantChecks.tenantId} = ${ctx.tenantId} AND ${restaurantChecks.saleId} = ${sales.id} LIMIT 1)`,
            // surface the restaurant table linkage so the
            // suspended-sales panel can render a resolved badge instead
            // of relying on the denormalized free-text label.
            tableId: sales.tableId,
            tableName: restaurantTables.name,
            createdBy: sales.createdBy,
            cashSessionId: sales.cashSessionId,
            createdAt: sales.createdAt,
            updatedAt: sales.updatedAt,
            itemCount: sql<number>`(SELECT count(*) FROM ${saleItems} WHERE ${saleItems.saleId} = ${sales.id})`,
          })
          .from(sales)
          .leftJoin(
            customers,
            and(eq(sales.customerId, customers.id), eq(customers.tenantId, ctx.tenantId))
          )
          .leftJoin(
            restaurantTables,
            and(eq(sales.tableId, restaurantTables.id), eq(restaurantTables.tenantId, ctx.tenantId))
          )
          .where(where)
          .orderBy(desc(sales.suspendedAt), desc(sales.id))
          .limit(perPage)
          .offset(offset)
          .all(),
        ctx.db
          .select({ count: sql<number>`count(*)` })
          .from(sales)
          .where(where)
          .get(),
      ]);

      const totalItems = countResult?.count ?? 0;

      return {
        items,
        page,
        perPage,
        totalItems,
        totalPages: Math.ceil(totalItems / perPage),
      };
    }),
};

/** Receipt barcodes carry the sale number, sometimes as the last segment or `sale` query of a URL. */
export function receiptCodeToSaleNumber(code: string): string {
  const trimmed = code.trim();
  if (!/^https?:\/\//i.test(trimmed)) return trimmed;
  try {
    const url = new URL(trimmed);
    const fromQuery = url.searchParams.get('sale');
    if (fromQuery) return fromQuery.trim();
    const segments = url.pathname.split('/').filter(Boolean);
    return decodeURIComponent(segments.at(-1) ?? '').trim();
  } catch {
    return trimmed;
  }
}
