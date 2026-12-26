/**
 * Accounting export sub-router (`reports.accounting.*`).
 *
 * Read-only admin surface feeding the accountant hand-off page: one
 * voucher per accounting event in a date range: sales are dated by
 * checkout completion, returns by their own creation time, a void of a
 * sale from an earlier range by the void itself, and store credit issued
 * by a void by its movement time. A sale voided inside the same range is
 * omitted together with its void. A resolved transfer difference is its
 * own voucher, dated by the resolution: a later one never changes a filed period.
 * Each event carries the source sale's frozen lines and tenders plus the
 * event's emitted fiscal document reference when one exists. The client builds the vendor-specific
 * files (Siigo template, balanced journal entries, generic CSV) from
 * these rows — the server ships data, not formats.
 *
 * ---
 * **ARCHITECTURAL INVARIANT (enforced by `architectural-lint.test.ts`)**:
 * nothing under `trpc/routers/reports/` may import `customers` or
 * `products`. This router reads the SALE-TIME SNAPSHOTS
 * (`customerNameSnapshot`, `customerTaxIdSnapshot`,
 * `productNameSnapshot`, `productSkuSnapshot`, frozen `taxKind`) so an
 * exported voucher can never drift when the source rows are edited
 * later — the same immutability contract the fiscal surface holds.
 * ---
 *
 * @module trpc/routers/reports/accounting
 */

import { TRPCError } from '@trpc/server';
import { and, asc, eq, gte, inArray, isNull, lt, or, sql, type SQL } from 'drizzle-orm';
import { router } from '../../init.js';
import { adminProcedure } from '../../middleware/roles.js';
import {
  auditLogs,
  cashSessions,
  fiscalDocuments,
  saleItemTaxComponents,
  saleReturnItems,
  saleReturnItemTaxComponents,
  saleReturnPaymentAllocations,
  salePayments,
  saleItems,
  saleReturns,
  sales,
  storeCreditMovements,
} from '../../../db/schema.js';
import {
  accountingPucAccountsInput,
  accountingRememberSiteInput,
  accountingVouchersInput,
} from '../../schemas/reports.js';
import { roundMoney } from '../../../lib/money.js';
import { resolveTenantLocale } from '../../../services/tenant-locale.js';
import {
  calendarDayInTimeZone,
  resolveUtcDayWindow,
} from '../../../services/reports/day-window.js';
import {
  assertNotPairedDeviceForTenantWideAction,
  ensureTenantSite,
  resolveReportScopedSiteId,
} from '../../middleware/tenantSite.js';
import {
  readTransferDifference,
  RESOLUTION_AUDIT_ACTION,
} from '../../../services/payments/transfer-reconciliation.js';
import {
  ACCOUNTING_EXPORT_SETTINGS_VERSION,
  ACCOUNTING_PUC_DEFAULTS_VERSION,
  DEFAULT_ACCOUNTING_PUC_ACCOUNTS,
  resolveAccountingExportSettings,
  writeAccountingLastSite,
  writeAccountingPucAccounts,
} from '../../../services/accounting-export-settings.js';

/**
 * Statuses where the stored CUFE is the real one the adapter returned.
 * Every other status (pending, contingency, rejected, voided) still
 * carries the placeholder minted when the consecutive was reserved.
 */
const CONFIRMED_FISCAL_STATUSES = new Set([
  'accepted',
  'sent',
  'notified_correction',
  'partial_send',
]);

export interface AccountingVoucherLine {
  productNameSnapshot: string | null;
  productSkuSnapshot: string | null;
  quantity: number;
  unitPrice: number;
  discount: number;
  taxRate: number;
  taxKind: 'iva' | 'inc';
  taxAmount: number;
  total: number;
}

export interface AccountingVoucherPayment {
  method: string;
  amount: number;
  /**
   * Refund destination. Null only for ordinary sale tenders; return
   * allocations always freeze the actual refund destination.
   */
  destination?: 'cash' | 'receivable' | 'external' | 'loyalty' | 'store_credit' | null;
}

export interface AccountingVoucher {
  /**
   * `void` reverses a sale of an earlier range (positive figures, exporters flip signs);
   * `void_store_credit` is credit for its abonos. `transfer_shortfall` and `transfer_surplus`
   * are accepted differences between a transfer tender and the money received (also positive);
   * `transfer_shortfall_void` reverses an earlier range's shortfall when its sale is voided.
   */
  kind:
    | 'sale'
    | 'refund'
    | 'void'
    | 'void_store_credit'
    | 'transfer_shortfall'
    | 'transfer_surplus'
    | 'transfer_shortfall_void';
  /**
   * Sale id for sales and voids, sale-return id for refunds, movement id for void credit,
   * resolution audit id for transfer differences.
   */
  eventId: string;
  saleNumber: string;
  createdAt: string;
  /**
   * Tenant-local calendar day (YYYY-MM-DD) of the sale. The exported
   * files date rows from THIS, never from the browser clock: a
   * workstation in another timezone would otherwise write rows dated
   * into a closed accounting period.
   */
  localDate: string;
  siteNameSnapshot: string | null;
  customerNameSnapshot: string | null;
  customerTaxIdSnapshot: string | null;
  currencyCode: string;
  subtotal: number;
  discountAmount: number;
  taxAmount: number;
  tipAmount: number;
  serviceChargeAmount: number;
  roundingAdjustment: number;
  total: number;
  /** IVA portion of taxAmount, from the frozen line tax kinds. */
  ivaAmount: number;
  /** INC portion of taxAmount, from the frozen line tax kinds. */
  incAmount: number;
  lines: AccountingVoucherLine[];
  payments: AccountingVoucherPayment[];
  fiscalDocumentNumber: string | null;
  /**
   * Only present once the country adapter accepted the document. A
   * reserved-but-unemitted row still carries a `pending-<nanoid>`
   * placeholder, which must never reach an accountant's importer as a
   * fiscal reference.
   */
  fiscalCufe: string | null;
  /** Emission status, so the export can label an unconfirmed document. */
  fiscalStatus: string | null;
  /**
   * Amount booked by this refund event; zero for every other kind.
   */
  refundAmount: number;
  /**
   * False when the line tax kinds do not add up to the header tax —
   * a header that arrived through sync without its lines, or a
   * data-repair row. The export refuses to build files in that state
   * instead of silently reclassifying tax as income.
   */
  taxReconciled: boolean;
  /**
   * False when a refund's frozen payment allocations do not add up to
   * its refund amount. Sale and void vouchers are always true because an unpaid
   * sale balance is deliberately posted as accounts receivable by the
   * journal builder; refund destinations must instead be explicit.
   */
  paymentReconciled: boolean;
}

export const accountingReportsRouter = router({
  settings: adminProcedure.query(async ({ ctx }) => {
    const settings = await resolveAccountingExportSettings(ctx.db, ctx.tenantId);
    let lastSiteId = settings.lastSiteId;
    if (lastSiteId) {
      try {
        await ensureTenantSite(ctx.db, ctx.tenantId, lastSiteId);
      } catch (error) {
        if (!(error instanceof TRPCError) || error.code !== 'NOT_FOUND') {
          throw error;
        }
        // A deleted or cross-tenant id in a legacy JSON blob is not a valid
        // preference. Return the honest multi-site default without mutating
        // state during a read.
        lastSiteId = null;
      }
    }
    return {
      schemaVersion: ACCOUNTING_EXPORT_SETTINGS_VERSION,
      pucDefaultsVersion: ACCOUNTING_PUC_DEFAULTS_VERSION,
      accounts: settings.accounts,
      defaults: DEFAULT_ACCOUNTING_PUC_ACCOUNTS,
      lastSiteId: ctx.pairedSiteId ?? lastSiteId,
    };
  }),

  updateAccounts: adminProcedure
    .input(accountingPucAccountsInput)
    .mutation(async ({ ctx, input }) => {
      // Older clients omit these accounts; keep the stored ones instead of resetting them.
      const { accounts: stored } = await resolveAccountingExportSettings(ctx.db, ctx.tenantId);
      const settings = await writeAccountingPucAccounts(ctx.db, ctx.tenantId, {
        ...input,
        rounding: input.rounding ?? stored.rounding,
        transferShortfall: input.transferShortfall ?? stored.transferShortfall,
        transferSurplus: input.transferSurplus ?? stored.transferSurplus,
      });
      return {
        schemaVersion: settings.schemaVersion,
        pucDefaultsVersion: settings.pucDefaultsVersion,
        accounts: settings.accounts,
      };
    }),

  rememberSite: adminProcedure
    .input(accountingRememberSiteInput)
    .mutation(async ({ ctx, input }) => {
      assertNotPairedDeviceForTenantWideAction(ctx);
      const scopedSiteId =
        (await resolveReportScopedSiteId(ctx, input.siteId)) ?? input.siteId ?? null;
      const settings = await writeAccountingLastSite(ctx.db, ctx.tenantId, scopedSiteId);
      return { lastSiteId: settings.lastSiteId };
    }),

  vouchers: adminProcedure.input(accountingVouchersInput).query(async ({ ctx, input }) => {
    const scopedSiteId = await resolveReportScopedSiteId(ctx, input.siteId);

    // Tenant-local calendar days → half-open UTC window, the same
    // resolution the day-close report uses. Without it a Bogota month
    // would start and end five hours off and never reconcile with the
    // day-close evidence the operator signs.
    const locale = await resolveTenantLocale(ctx.db, ctx.tenantId);
    const { startIso } = resolveUtcDayWindow(input.from, locale.timezone);
    // The `to` day is INCLUSIVE, so the window ends where that day ends.
    const { endExclusiveIso } = resolveUtcDayWindow(input.to, locale.timezone);
    // A parked draft may be opened in one accounting period and paid
    // in another. Completion is the voucher date; created-at is only
    // the fallback for rows written before checkout timing shipped.
    const completedAt = sql<string>`coalesce(${sales.checkoutCompletedAt}, ${sales.createdAt})`;
    // The audited void is the event, as in the day-close. Without it the void
    // counts as same-day: sales.updated_at moves on reprints and would let a
    // filed void reappear in a later range.
    const voidedAt = sql<string>`coalesce((select min(${auditLogs.createdAt}) from ${auditLogs} where ${auditLogs.tenantId} = ${sales.tenantId} and ${auditLogs.action} = 'sale.void' and ${auditLogs.resourceType} = 'sale' and ${auditLogs.resourceId} = ${sales.id}), ${completedAt})`;
    const saleHeaderColumns = {
      saleId: sales.id,
      saleNumber: sales.saleNumber,
      siteNameSnapshot: sales.siteNameSnapshot,
      customerNameSnapshot: sales.customerNameSnapshot,
      customerTaxIdSnapshot: sales.customerTaxIdSnapshot,
      currencyCode: sales.currencyCode,
      subtotal: sales.subtotal,
      discountAmount: sales.discountAmount,
      taxAmount: sales.taxAmount,
      tipAmount: sales.tipAmount,
      serviceChargeAmount: sales.serviceChargeAmount,
      roundingAdjustment: sales.roundingAdjustment,
      total: sales.total,
    };

    const saleHeaderRows = await ctx.db
      .select({ ...saleHeaderColumns, createdAt: completedAt })
      .from(sales)
      // The sale's site lives on its cash session; a completed sale
      // always carries one (schema CHECK), so the inner join only
      // narrows drafts — which the status filter already excludes.
      .innerJoin(
        cashSessions,
        and(eq(sales.cashSessionId, cashSessions.id), eq(cashSessions.tenantId, ctx.tenantId))
      )
      .where(
        and(
          eq(sales.tenantId, ctx.tenantId),
          // A sale voided after this range was still in force within it.
          or(
            eq(sales.status, 'completed'),
            and(eq(sales.status, 'voided'), gte(voidedAt, endExclusiveIso))
          ),
          gte(completedAt, startIso),
          lt(completedAt, endExclusiveIso),
          ...(scopedSiteId ? [eq(cashSessions.siteId, scopedSiteId)] : [])
        )
      )
      .orderBy(asc(completedAt), asc(sales.saleNumber))
      .limit(input.limit + 1);

    const voidHeaderRows = await ctx.db
      .select({ ...saleHeaderColumns, createdAt: voidedAt })
      .from(sales)
      .innerJoin(
        cashSessions,
        and(eq(sales.cashSessionId, cashSessions.id), eq(cashSessions.tenantId, ctx.tenantId))
      )
      .where(
        and(
          eq(sales.tenantId, ctx.tenantId),
          eq(sales.status, 'voided'),
          lt(completedAt, startIso),
          gte(voidedAt, startIso),
          lt(voidedAt, endExclusiveIso),
          ...(scopedSiteId ? [eq(cashSessions.siteId, scopedSiteId)] : [])
        )
      )
      .orderBy(asc(voidedAt), asc(sales.saleNumber))
      .limit(input.limit + 1);

    const refundHeaderRows = await ctx.db
      .select({
        eventId: saleReturns.id,
        saleId: sales.id,
        saleNumber: sales.saleNumber,
        createdAt: saleReturns.createdAt,
        siteNameSnapshot: sales.siteNameSnapshot,
        customerNameSnapshot: sales.customerNameSnapshot,
        customerTaxIdSnapshot: sales.customerTaxIdSnapshot,
        currencyCode: saleReturns.currencyCode,
        subtotal: saleReturns.subtotal,
        discountAmount: saleReturns.discountAmount,
        taxAmount: saleReturns.taxAmount,
        tipAmount: saleReturns.tipAmount,
        serviceChargeAmount: saleReturns.serviceChargeAmount,
        roundingAdjustment: saleReturns.roundingAdjustment,
        total: saleReturns.refundAmount,
        refundAmount: saleReturns.refundAmount,
      })
      .from(saleReturns)
      .innerJoin(sales, and(eq(saleReturns.saleId, sales.id), eq(sales.tenantId, ctx.tenantId)))
      .innerJoin(
        cashSessions,
        and(eq(sales.cashSessionId, cashSessions.id), eq(cashSessions.tenantId, ctx.tenantId))
      )
      .where(
        and(
          eq(saleReturns.tenantId, ctx.tenantId),
          eq(sales.status, 'completed'),
          gte(saleReturns.createdAt, startIso),
          lt(saleReturns.createdAt, endExclusiveIso),
          ...(scopedSiteId ? [eq(cashSessions.siteId, scopedSiteId)] : [])
        )
      )
      .orderBy(asc(saleReturns.createdAt), asc(sales.saleNumber))
      .limit(input.limit + 1);

    const voidCreditRows = await ctx.db
      .select({
        eventId: storeCreditMovements.id,
        saleId: sales.id,
        saleNumber: sales.saleNumber,
        createdAt: storeCreditMovements.createdAt,
        siteNameSnapshot: sales.siteNameSnapshot,
        customerNameSnapshot: sales.customerNameSnapshot,
        customerTaxIdSnapshot: sales.customerTaxIdSnapshot,
        currencyCode: storeCreditMovements.currencyCode,
        amount: storeCreditMovements.amount,
      })
      .from(storeCreditMovements)
      .innerJoin(
        sales,
        and(eq(storeCreditMovements.saleId, sales.id), eq(sales.tenantId, ctx.tenantId))
      )
      .innerJoin(
        cashSessions,
        and(eq(sales.cashSessionId, cashSessions.id), eq(cashSessions.tenantId, ctx.tenantId))
      )
      .where(
        and(
          eq(storeCreditMovements.tenantId, ctx.tenantId),
          eq(storeCreditMovements.kind, 'issue'),
          isNull(storeCreditMovements.saleReturnId),
          gte(storeCreditMovements.createdAt, startIso),
          lt(storeCreditMovements.createdAt, endExclusiveIso),
          ...(scopedSiteId ? [eq(cashSessions.siteId, scopedSiteId)] : [])
        )
      )
      .orderBy(asc(storeCreditMovements.createdAt), asc(sales.saleNumber))
      .limit(input.limit + 1);

    const selectTransferResolutions = (eventAt: SQL<string>, ...conditions: SQL[]) =>
      ctx.db
        .select({
          ...saleHeaderColumns,
          eventId: auditLogs.id,
          after: auditLogs.after,
          redactedAt: auditLogs.redactedAt,
          tenderId: salePayments.id,
          status: sales.status,
          voidedAt,
          createdAt: eventAt,
        })
        .from(auditLogs)
        .innerJoin(sales, and(eq(auditLogs.resourceId, sales.id), eq(sales.tenantId, ctx.tenantId)))
        .innerJoin(
          cashSessions,
          and(eq(sales.cashSessionId, cashSessions.id), eq(cashSessions.tenantId, ctx.tenantId))
        )
        .innerJoin(
          salePayments,
          and(
            eq(salePayments.saleId, sales.id),
            eq(salePayments.tenantId, ctx.tenantId),
            eq(salePayments.method, 'transfer')
          )
        )
        .where(
          and(
            eq(auditLogs.tenantId, ctx.tenantId),
            eq(auditLogs.action, RESOLUTION_AUDIT_ACTION),
            eq(auditLogs.resourceType, 'sale'),
            ...conditions,
            ...(scopedSiteId ? [eq(cashSessions.siteId, scopedSiteId)] : [])
          )
        );
    // No SQL limit: rows are dropped after parsing, so one could hide valid events.
    const resolutionRows = input.includeTransferDifferences
      ? await selectTransferResolutions(
          sql<string>`${auditLogs.createdAt}`,
          inArray(sales.status, ['completed', 'voided']),
          gte(auditLogs.createdAt, startIso),
          lt(auditLogs.createdAt, endExclusiveIso)
        )
      : [];
    const voidedResolutionRows = input.includeTransferDifferences
      ? await selectTransferResolutions(
          voidedAt,
          eq(sales.status, 'voided'),
          lt(auditLogs.createdAt, startIso),
          gte(voidedAt, startIso),
          lt(voidedAt, endExclusiveIso)
        )
      : [];
    // Retention erases the amount for good, so the export can only say which sales to check.
    const erasedTransferResolutions = [
      ...new Set(
        [...resolutionRows, ...voidedResolutionRows]
          .filter(row => row.redactedAt !== null)
          .map(row => row.saleNumber)
      ),
    ].sort((a, b) => a.localeCompare(b));
    // Completing a draft replaces its tenders: a resolution of one that is gone books nothing.
    const readLiveDifference = (row: (typeof resolutionRows)[number]) => {
      const difference = readTransferDifference(row.after, row.saleId);
      return difference?.salePaymentId === row.tenderId ? difference : null;
    };

    const zeroHeader = {
      subtotal: 0,
      discountAmount: 0,
      taxAmount: 0,
      tipAmount: 0,
      serviceChargeAmount: 0,
      roundingAdjustment: 0,
      total: 0,
      refundAmount: 0,
    };
    const transferDifferenceEvents = [
      ...resolutionRows.flatMap(row => {
        const difference = readLiveDifference(row);
        if (!difference) return [];
        const kind =
          difference.kind === 'shortfall'
            ? ('transfer_shortfall' as const)
            : ('transfer_surplus' as const);
        // Resolved and voided inside this range: the shortfall and its reversal cancel out.
        const cancelled = row.status === 'voided' && row.voidedAt < endExclusiveIso;
        if (kind === 'transfer_shortfall' && cancelled) return [];
        return [{ ...row, ...zeroHeader, kind, movementAmount: difference.amount }];
      }),
      // No record says a kept surplus was returned, so a void only reverses shortfalls.
      ...voidedResolutionRows.flatMap(row => {
        const difference = readLiveDifference(row);
        if (difference?.kind !== 'shortfall') return [];
        return [
          {
            ...row,
            ...zeroHeader,
            kind: 'transfer_shortfall_void' as const,
            movementAmount: difference.amount,
          },
        ];
      }),
    ];
    const eventCandidates = [
      ...saleHeaderRows.map(row => ({
        ...row,
        kind: 'sale' as const,
        eventId: row.saleId,
        refundAmount: 0,
        movementAmount: 0,
      })),
      ...voidHeaderRows.map(row => ({
        ...row,
        kind: 'void' as const,
        eventId: row.saleId,
        refundAmount: 0,
        movementAmount: 0,
      })),
      ...refundHeaderRows.map(row => ({ ...row, kind: 'refund' as const, movementAmount: 0 })),
      ...voidCreditRows.map(({ amount, ...row }) => ({
        ...row,
        ...zeroHeader,
        kind: 'void_store_credit' as const,
        movementAmount: roundMoney(amount),
      })),
      ...transferDifferenceEvents,
    ].sort(
      (a, b) =>
        a.createdAt.localeCompare(b.createdAt) ||
        a.saleNumber.localeCompare(b.saleNumber) ||
        a.kind.localeCompare(b.kind) ||
        // One void can reverse several tenders of the same sale.
        a.eventId.localeCompare(b.eventId)
    );
    const truncated = eventCandidates.length > input.limit;
    const headers = eventCandidates.slice(0, input.limit);
    const saleIds = [
      ...new Set(
        headers
          .filter(row => row.kind === 'sale' || row.kind === 'void' || row.kind === 'refund')
          .map(row => row.saleId)
      ),
    ];
    const returnIds = headers.filter(row => row.kind === 'refund').map(row => row.eventId);
    const voidSaleIds = headers.filter(row => row.kind === 'void').map(row => row.saleId);

    const [
      lineRows,
      paymentRows,
      returnLineRows,
      returnPaymentRows,
      saleTaxComponentRows,
      returnTaxComponentRows,
      saleFiscalRows,
      returnFiscalRows,
      voidFiscalRows,
    ] = saleIds.length
      ? await Promise.all([
          ctx.db
            .select({
              id: saleItems.id,
              saleId: saleItems.saleId,
              productNameSnapshot: saleItems.productNameSnapshot,
              productSkuSnapshot: saleItems.productSkuSnapshot,
              quantity: saleItems.quantity,
              unitPrice: saleItems.unitPrice,
              discount: saleItems.discount,
              taxRate: saleItems.taxRate,
              taxKind: saleItems.taxKind,
              taxAmount: saleItems.taxAmount,
              total: saleItems.total,
            })
            .from(saleItems)
            .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, ctx.tenantId)))
            .where(and(eq(sales.tenantId, ctx.tenantId), inArray(saleItems.saleId, saleIds)))
            .orderBy(asc(saleItems.id)),
          ctx.db
            .select({
              saleId: salePayments.saleId,
              method: salePayments.method,
              amount: salePayments.amount,
            })
            .from(salePayments)
            .where(
              and(eq(salePayments.tenantId, ctx.tenantId), inArray(salePayments.saleId, saleIds))
            )
            .orderBy(asc(salePayments.id)),
          returnIds.length > 0
            ? ctx.db
                .select({
                  id: saleReturnItems.id,
                  saleReturnId: saleReturnItems.saleReturnId,
                  productNameSnapshot: saleReturnItems.productNameSnapshot,
                  productSkuSnapshot: saleReturnItems.productSkuSnapshot,
                  quantity: saleReturnItems.quantity,
                  unitPrice: saleReturnItems.unitPrice,
                  discount: saleReturnItems.discountRate,
                  taxRate: saleReturnItems.taxRate,
                  taxKind: saleReturnItems.taxKind,
                  taxAmount: saleReturnItems.taxAmount,
                  total: saleReturnItems.total,
                })
                .from(saleReturnItems)
                .where(
                  and(
                    eq(saleReturnItems.tenantId, ctx.tenantId),
                    inArray(saleReturnItems.saleReturnId, returnIds)
                  )
                )
                .orderBy(asc(saleReturnItems.id))
            : Promise.resolve([]),
          returnIds.length > 0
            ? ctx.db
                .select({
                  saleReturnId: saleReturnPaymentAllocations.saleReturnId,
                  method: saleReturnPaymentAllocations.originalMethod,
                  destination: saleReturnPaymentAllocations.destination,
                  amount: saleReturnPaymentAllocations.amount,
                })
                .from(saleReturnPaymentAllocations)
                .where(
                  and(
                    eq(saleReturnPaymentAllocations.tenantId, ctx.tenantId),
                    inArray(saleReturnPaymentAllocations.saleReturnId, returnIds)
                  )
                )
                .orderBy(asc(saleReturnPaymentAllocations.id))
            : Promise.resolve([]),
          ctx.db
            .select({
              saleId: saleItems.saleId,
              saleItemId: saleItemTaxComponents.saleItemId,
              taxKind: saleItemTaxComponents.taxKind,
              taxAmount: saleItemTaxComponents.taxAmount,
            })
            .from(saleItemTaxComponents)
            .innerJoin(saleItems, eq(saleItemTaxComponents.saleItemId, saleItems.id))
            .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, ctx.tenantId)))
            .where(
              and(
                eq(saleItemTaxComponents.tenantId, ctx.tenantId),
                eq(sales.tenantId, ctx.tenantId),
                inArray(saleItems.saleId, saleIds)
              )
            )
            .orderBy(asc(saleItemTaxComponents.saleItemId), asc(saleItemTaxComponents.position)),
          returnIds.length > 0
            ? ctx.db
                .select({
                  saleReturnId: saleReturnItems.saleReturnId,
                  saleReturnItemId: saleReturnItemTaxComponents.saleReturnItemId,
                  taxKind: saleReturnItemTaxComponents.taxKind,
                  taxAmount: saleReturnItemTaxComponents.taxAmount,
                })
                .from(saleReturnItemTaxComponents)
                .innerJoin(
                  saleReturnItems,
                  and(
                    eq(saleReturnItemTaxComponents.saleReturnItemId, saleReturnItems.id),
                    eq(saleReturnItems.tenantId, ctx.tenantId)
                  )
                )
                .where(
                  and(
                    eq(saleReturnItemTaxComponents.tenantId, ctx.tenantId),
                    eq(saleReturnItems.tenantId, ctx.tenantId),
                    inArray(saleReturnItems.saleReturnId, returnIds)
                  )
                )
                .orderBy(
                  asc(saleReturnItemTaxComponents.saleReturnItemId),
                  asc(saleReturnItemTaxComponents.position)
                )
            : Promise.resolve([]),
          ctx.db
            .select({
              sourceId: fiscalDocuments.sourceId,
              documentNumber: fiscalDocuments.documentNumber,
              cufe: fiscalDocuments.cufe,
              status: fiscalDocuments.status,
              emittedAt: fiscalDocuments.emittedAt,
            })
            .from(fiscalDocuments)
            .where(
              and(
                eq(fiscalDocuments.tenantId, ctx.tenantId),
                eq(fiscalDocuments.source, 'sale'),
                inArray(fiscalDocuments.sourceId, saleIds)
              )
            ),
          returnIds.length > 0
            ? ctx.db
                .select({
                  sourceId: fiscalDocuments.sourceId,
                  documentNumber: fiscalDocuments.documentNumber,
                  cufe: fiscalDocuments.cufe,
                  status: fiscalDocuments.status,
                  emittedAt: fiscalDocuments.emittedAt,
                })
                .from(fiscalDocuments)
                .where(
                  and(
                    eq(fiscalDocuments.tenantId, ctx.tenantId),
                    eq(fiscalDocuments.source, 'return'),
                    inArray(fiscalDocuments.sourceId, returnIds)
                  )
                )
            : Promise.resolve([]),
          voidSaleIds.length > 0
            ? ctx.db
                .select({
                  sourceId: fiscalDocuments.sourceId,
                  documentNumber: fiscalDocuments.documentNumber,
                  cufe: fiscalDocuments.cufe,
                  status: fiscalDocuments.status,
                  emittedAt: fiscalDocuments.emittedAt,
                })
                .from(fiscalDocuments)
                .where(
                  and(
                    eq(fiscalDocuments.tenantId, ctx.tenantId),
                    eq(fiscalDocuments.source, 'void'),
                    inArray(fiscalDocuments.sourceId, voidSaleIds)
                  )
                )
            : Promise.resolve([]),
        ])
      : [[], [], [], [], [], [], [], [], []];

    const linesBySale = new Map<string, AccountingVoucherLine[]>();
    for (const line of lineRows) {
      const bucket = linesBySale.get(line.saleId) ?? [];
      bucket.push({
        productNameSnapshot: line.productNameSnapshot,
        productSkuSnapshot: line.productSkuSnapshot,
        quantity: line.quantity,
        unitPrice: line.unitPrice,
        discount: line.discount,
        taxRate: line.taxRate,
        taxKind: line.taxKind,
        taxAmount: line.taxAmount,
        total: line.total,
      });
      linesBySale.set(line.saleId, bucket);
    }
    const paymentsBySale = new Map<string, AccountingVoucherPayment[]>();
    for (const payment of paymentRows) {
      const bucket = paymentsBySale.get(payment.saleId) ?? [];
      bucket.push({ method: payment.method, amount: payment.amount, destination: null });
      paymentsBySale.set(payment.saleId, bucket);
    }
    const linesByReturn = new Map<string, AccountingVoucherLine[]>();
    for (const line of returnLineRows) {
      const bucket = linesByReturn.get(line.saleReturnId) ?? [];
      bucket.push({
        productNameSnapshot: line.productNameSnapshot,
        productSkuSnapshot: line.productSkuSnapshot,
        quantity: line.quantity,
        unitPrice: line.unitPrice,
        discount: line.discount,
        taxRate: line.taxRate,
        taxKind: line.taxKind,
        taxAmount: line.taxAmount,
        total: line.total,
      });
      linesByReturn.set(line.saleReturnId, bucket);
    }
    const paymentsByReturn = new Map<string, AccountingVoucherPayment[]>();
    for (const payment of returnPaymentRows) {
      const bucket = paymentsByReturn.get(payment.saleReturnId) ?? [];
      bucket.push({
        method: payment.method,
        amount: payment.amount,
        destination: payment.destination,
      });
      paymentsByReturn.set(payment.saleReturnId, bucket);
    }
    const legacyReturnIds = new Set(
      returnLineRows
        .filter(line => line.id.startsWith(`legacy-return-item:${line.saleReturnId}:`))
        .map(line => line.saleReturnId)
    );
    const resolveReturnPayments = (
      saleReturnId: string,
      refundAmount: number
    ): AccountingVoucherPayment[] => {
      const payments = [...(paymentsByReturn.get(saleReturnId) ?? [])];
      if (!legacyReturnIds.has(saleReturnId)) {
        return payments;
      }

      // Migration 0052 could only preserve the persisted tenders of a legacy
      // sale. When that sale was partially paid, its remaining balance was an
      // accounting receivable rather than a sale_payment row. Reconstruct that
      // missing side only for rows carrying the migration's stable legacy id;
      // a short allocation on a new return remains visible to the exporter.
      const allocatedAmount = payments.reduce(
        (sum, payment) => (payment.amount > 0 ? roundMoney(sum + payment.amount) : sum),
        0
      );
      const receivableAmount = roundMoney(refundAmount - allocatedAmount);
      if (receivableAmount > 0) {
        payments.push({
          method: 'credit',
          destination: 'receivable',
          amount: receivableAmount,
        });
      }
      return payments;
    };
    const buildFiscalMap = (
      rows: typeof saleFiscalRows
    ): Map<string, { documentNumber: string | null; cufe: string | null; status: string }> => {
      const result = new Map<
        string,
        { documentNumber: string | null; cufe: string | null; status: string }
      >();
      const orderedRows = [...rows].sort((a, b) =>
        (a.emittedAt ?? '').localeCompare(b.emittedAt ?? '')
      );
      for (const doc of orderedRows) {
        if (doc.sourceId !== null) {
          result.set(doc.sourceId, {
            documentNumber: doc.documentNumber,
            cufe: CONFIRMED_FISCAL_STATUSES.has(doc.status) ? doc.cufe : null,
            status: doc.status,
          });
        }
      }
      return result;
    };
    const fiscalBySale = buildFiscalMap(saleFiscalRows);
    const fiscalByReturn = buildFiscalMap(returnFiscalRows);
    const fiscalByVoid = buildFiscalMap(voidFiscalRows);

    type TaxSplit = { ivaAmount: number; incAmount: number };
    const addTax = (
      target: Map<string, TaxSplit>,
      parentId: string,
      taxKind: 'iva' | 'inc',
      amount: number
    ): void => {
      const split = target.get(parentId) ?? { ivaAmount: 0, incAmount: 0 };
      if (taxKind === 'inc') {
        split.incAmount = roundMoney(split.incAmount + amount);
      } else {
        split.ivaAmount = roundMoney(split.ivaAmount + amount);
      }
      target.set(parentId, split);
    };

    // Normalized components are authoritative. The summary columns remain a
    // compatibility fallback only for legacy lines that have no components.
    // Mixing both would double-count every post-migration sale.
    const taxBySale = new Map<string, TaxSplit>();
    const saleLinesWithComponents = new Set<string>();
    for (const component of saleTaxComponentRows) {
      saleLinesWithComponents.add(component.saleItemId);
      addTax(taxBySale, component.saleId, component.taxKind, component.taxAmount);
    }
    for (const line of lineRows) {
      if (!saleLinesWithComponents.has(line.id)) {
        addTax(taxBySale, line.saleId, line.taxKind, line.taxAmount);
      }
    }

    const taxByReturn = new Map<string, TaxSplit>();
    const returnLinesWithComponents = new Set<string>();
    for (const component of returnTaxComponentRows) {
      returnLinesWithComponents.add(component.saleReturnItemId);
      addTax(taxByReturn, component.saleReturnId, component.taxKind, component.taxAmount);
    }
    for (const line of returnLineRows) {
      if (!returnLinesWithComponents.has(line.id)) {
        addTax(taxByReturn, line.saleReturnId, line.taxKind, line.taxAmount);
      }
    }

    const vouchers: AccountingVoucher[] = headers.map(row => {
      // A void mirrors its sale's frozen lines, tax split and tenders.
      const saleLike = row.kind === 'sale' || row.kind === 'void';
      const lines = saleLike
        ? (linesBySale.get(row.saleId) ?? [])
        : row.kind === 'refund'
          ? (linesByReturn.get(row.eventId) ?? [])
          : [];
      // Split by the frozen normalized components when present; legacy lines
      // fall back to their single summary tax kind.
      const { ivaAmount, incAmount } =
        (saleLike
          ? taxBySale.get(row.saleId)
          : row.kind === 'refund'
            ? taxByReturn.get(row.eventId)
            : undefined) ?? ({ ivaAmount: 0, incAmount: 0 } satisfies TaxSplit);
      const fiscal =
        row.kind === 'sale'
          ? fiscalBySale.get(row.saleId)
          : row.kind === 'void'
            ? fiscalByVoid.get(row.saleId)
            : row.kind === 'refund'
              ? fiscalByReturn.get(row.eventId)
              : undefined;
      // The header tax and the line tax kinds must agree; otherwise the
      // IVA/INC split (and any journal built from it) is fiction.
      const taxReconciled = roundMoney(ivaAmount + incAmount) === roundMoney(row.taxAmount);
      const payments: AccountingVoucherPayment[] = saleLike
        ? (paymentsBySale.get(row.saleId) ?? [])
        : row.kind === 'refund'
          ? resolveReturnPayments(row.eventId, row.refundAmount)
          : row.kind === 'void_store_credit'
            ? [{ method: 'credit', destination: 'store_credit', amount: row.movementAmount }]
            : [{ method: 'transfer', destination: null, amount: row.movementAmount }];
      const allocatedRefundAmount = payments.reduce(
        (sum, payment) => roundMoney(sum + payment.amount),
        0
      );
      const paymentReconciled =
        saleLike ||
        (row.kind === 'refund'
          ? payments.every(payment => Number.isFinite(payment.amount) && payment.amount >= 0) &&
            allocatedRefundAmount === roundMoney(row.refundAmount)
          : Number.isFinite(row.movementAmount) && row.movementAmount > 0);
      return {
        kind: row.kind,
        eventId: row.eventId,
        saleNumber: row.saleNumber,
        createdAt: row.createdAt,
        localDate: calendarDayInTimeZone(new Date(row.createdAt), locale.timezone),
        siteNameSnapshot: row.siteNameSnapshot,
        customerNameSnapshot: row.customerNameSnapshot,
        customerTaxIdSnapshot: row.customerTaxIdSnapshot,
        currencyCode: row.currencyCode,
        subtotal: row.subtotal,
        discountAmount: row.discountAmount,
        taxAmount: row.taxAmount,
        tipAmount: row.tipAmount,
        serviceChargeAmount: row.serviceChargeAmount,
        roundingAdjustment: row.roundingAdjustment,
        total: row.total,
        ivaAmount,
        incAmount,
        lines,
        payments,
        fiscalDocumentNumber: fiscal?.documentNumber ?? null,
        fiscalCufe: fiscal?.cufe ?? null,
        fiscalStatus: fiscal?.status ?? null,
        refundAmount: row.refundAmount,
        taxReconciled,
        paymentReconciled,
      };
    });

    return { vouchers, truncated, erasedTransferResolutions };
  }),
});
