/**
 * Sales router lifecycle procedures (create, update, returnSale, void,
 * completeDraft, getForReprint).
 *
 * extracted verbatim from the former flat `trpc/routers/sales.ts`
 * during the megafile decomposition.  /  — the heavy sale
 * orchestration already lives in `application/sales/`; these procedures
 * adapt tRPC input to the use-case shape (create / completeDraft) or are
 * thin wrappers (returnSale / void / discardDraft). `update` and
 * `getForReprint` keep their small inline bodies. Exported as a procedure
 * record that `index.ts` spreads into `salesRouter` (paths unchanged).
 *
 * @module trpc/routers/sales/lifecycle
 */
import { and, eq } from 'drizzle-orm';

import { cashierManagerOrAdminProcedure, managerOrAdminProcedure } from '../../middleware/roles.js';
import { criticalCommandCashierManagerOrAdminProcedure } from '../../middleware/criticalCommand.js';
import { asCriticalCommandContext } from '../../middleware/commandEnvelope.js';
import { assertPairedDeviceRecordSite, requireRequestSiteId } from '../../middleware/tenantSite.js';
import { cashSessions, sales } from '../../../db/schema.js';
import { enqueueSync } from '../../../services/sync/enqueue.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import {
  completeDraftInput,
  createSaleInput,
  getForReprintInput,
  previewReturnInput,
  promotionQuoteInput,
  returnSaleInput,
  updateSaleInput,
  voidSaleInput,
} from '../../schemas/sales.js';
import { writeAuditLog } from '../../../services/audit-logs.js';
import { completeSale } from '../../../application/sales/completeSale.js';
import {
  previewSaleReturn,
  returnSale as returnSaleService,
} from '../../../application/sales/returnSale.js';
import { previewReturnApproval } from '../../../application/sales/returnApproval.js';
import { voidSale as voidSaleService } from '../../../application/sales/voidSale.js';
import { getSaleRecord } from '../../../application/sales/sale-read.js';
import { quoteSalePromotions } from '../../../application/sales/promotion-quote.js';
import { createSaleResourceCommandResultRef } from '../../../services/idempotency/commandResultRef.js';
import {
  assertCanCreateCreditSale,
  buildLifecycleContext,
  inputCarriesCreditTender,
  resolveActiveRestaurantTable,
} from './helpers.js';

export const salesLifecycleProcedures = {
  /** Server-authoritative promotion quote bound by a checkout fingerprint. */
  quotePromotions: cashierManagerOrAdminProcedure
    .input(promotionQuoteInput)
    .query(({ ctx, input }) => {
      const { db, tenantId, siteId } = ctx;
      if (!siteId) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'CASH_SESSION_SITE_REQUIRED',
          message: 'Select an active site before quoting a sale',
        });
      }
      return quoteSalePromotions({ db, tenantId, siteId }, input);
    }),

  /**
   * Server-authoritative preview of the line and tender deltas, plus the
   * approval the commit will demand for this exact refund amount.
   */
  previewReturn: cashierManagerOrAdminProcedure
    .input(previewReturnInput)
    .query(async ({ ctx, input }) => {
      const plan = await previewSaleReturn(ctx.db, ctx.tenantId, ctx.siteId, {
        id: input.id,
        items: input.items,
        destination: input.destination,
      });
      const approval = previewReturnApproval(
        ctx.db,
        {
          tenantId: ctx.tenantId,
          // previewSaleReturn has already rejected a missing site.
          siteId: ctx.siteId!,
          actorId: ctx.user!.id,
          role: ctx.user!.role,
        },
        plan.refundAmount
      );
      return { ...plan, approval };
    }),

  /**
   * Create a sale with items in a single transaction.
   *
   * - Extracts VAT from VAT-inclusive prices
   * - Persists unit snapshots for every line
   * - Decrements product stock using normalized quantities
   * - Creates inventory movements and advances the site sequential
   *
   * orchestration delegated to
   * `application/sales/completeSale`. The router only adapts tRPC
   * input to the use-case shape and returns the resulting record.
   */
  create: criticalCommandCashierManagerOrAdminProcedure
    .input(createSaleInput)
    .mutation(async ({ ctx, input }) => {
      requireRequestSiteId(ctx);
      // when the renderer passes a tableId (voice-ordering
      // screen), resolve + validate it against the tenant/site catalog BEFORE
      // entering the transactional sale flow so a cross-tenant or
      // archived FK fails fast with a clear error code.
      if (input.tableId) {
        await resolveActiveRestaurantTable(ctx.db, ctx.tenantId, input.tableId, ctx.siteId);
      }

      // Draft creation is not a checkout and cannot consume a grant yet. Keep
      // the original direct role gate on the unusual credit-draft path; a real
      // completion is authorized atomically inside completeSale below.
      if (input.status !== 'completed' && inputCarriesCreditTender(input)) {
        assertCanCreateCreditSale(ctx);
      }

      // Use the shared builder rather than an inline literal: it also
      // carries the SSE manager, without which every realtime hook on
      // this path (KDS card, companion ticker) is a silent no-op.
      const result = await completeSale(buildLifecycleContext(ctx), {
        mode: 'fresh',
        customerId: input.customerId,
        priceTier: input.priceTier,
        sourceQuotationId: input.sourceQuotationId,
        sourceReturnId: input.sourceReturnId,
        items: input.items,
        payments: input.payments,
        paymentMethod: input.paymentMethod,
        amountReceived: input.amountReceived,
        paymentStatus: input.paymentStatus,
        discountAmount: input.discountAmount,
        status: input.status,
        notes: input.notes,
        tableId: input.tableId,
        tipAmount: input.tipAmount,
        tipMethod: input.tipMethod ?? null,
        // auto-applied restaurant service charge passes
        // through to the use-case. The Zod schema defaults amount to 0
        // and leaves rate optional so retail tenants pay zero contract
        // cost; `runFreshSale` re-validates against the tenant rate.
        serviceChargeAmount: input.serviceChargeAmount,
        serviceChargeRate: input.serviceChargeRate ?? null,
        // admin override for the credit-limit invariant.
        creditOverride: input.creditOverride ?? false,
        approvalRequests: input.approvalRequests,
        pharmacyEvidenceIds: input.pharmacyEvidenceIds,
        checkoutStartedAt: input.checkoutStartedAt,
        promotionFingerprint: input.promotionFingerprint,
        electronicInvoice: input.electronicInvoice,
      });
      // the accrued points ride back alongside the sale record so
      // the cashier's completion toast can name them without a second round
      // trip. Additive: existing consumers keep reading the same Sale fields,
      // and a tenant without the program always sees 0.
      return {
        ...result.sale,
        change: result.change,
        loyaltyPointsEarned: result.loyaltyPointsEarned ?? 0,
      };
    }),

  /**
   * Update payment method, payment status, or notes on a sale
   */
  update: managerOrAdminProcedure.input(updateSaleInput).mutation(async ({ ctx, input }) => {
    const { id, ...updates } = input;

    const existing = await ctx.db
      .select()
      .from(sales)
      .where(and(eq(sales.id, id), eq(sales.tenantId, ctx.tenantId)))
      .get();

    if (!existing) {
      throwServerError({
        trpcCode: 'NOT_FOUND',
        errorCode: 'SALE_NOT_FOUND',
        message: 'Sale not found',
      });
    }

    if (ctx.pairedSiteId && existing.cashSessionId) {
      const saleSession = await ctx.db
        .select({ siteId: cashSessions.siteId })
        .from(cashSessions)
        .where(
          and(eq(cashSessions.id, existing.cashSessionId), eq(cashSessions.tenantId, ctx.tenantId))
        )
        .get();
      assertPairedDeviceRecordSite(ctx, saleSession?.siteId);
    }

    if (existing.status === 'voided') {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SALE_UPDATE_VOIDED_FORBIDDEN',
        message: 'Cannot update a voided sale',
      });
    }

    if (updates.paymentStatus !== undefined && existing.returnState !== null) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SALE_PAYMENT_STATUS_RETURN_MANAGED',
        message: 'Refund payment status can only be derived from recorded returns',
      });
    }

    const now = new Date().toISOString();
    const updateData: Record<string, unknown> = {
      updatedAt: now,
      syncStatus: 'pending',
      syncVersion: (existing.syncVersion ?? 0) + 1,
    };

    if (updates.paymentMethod !== undefined) updateData.paymentMethod = updates.paymentMethod;
    if (updates.paymentStatus !== undefined) updateData.paymentStatus = updates.paymentStatus;
    if (updates.notes !== undefined) updateData.notes = updates.notes;

    await ctx.db
      .update(sales)
      .set(updateData)
      .where(and(eq(sales.id, id), eq(sales.tenantId, ctx.tenantId)));

    await enqueueSync(ctx, {
      entityType: 'sales',
      entityId: id,
      operation: 'update',
      data: { id, ...updateData },
    });

    const updated = await ctx.db
      .select()
      .from(sales)
      .where(and(eq(sales.id, id), eq(sales.tenantId, ctx.tenantId)))
      .get();

    return updated!;
  }),

  /**
   * Refund a completed sale and restore the related stock movements.
   *
   * orchestration delegated to `application/sales/returnSale`.
   */
  returnSale: criticalCommandCashierManagerOrAdminProcedure
    .input(returnSaleInput)
    .mutation(async ({ ctx, input }) => {
      requireRequestSiteId(ctx);
      const result = await returnSaleService(buildLifecycleContext(ctx), {
        id: input.id,
        reason: input.reason,
        correctionConceptCode: input.correctionConceptCode,
        approvalRequestId: input.approvalRequestId,
        items: input.items,
        destination: input.destination,
        externalReferences: input.externalReferences,
        expectedSettlement: input.expectedSettlement,
      });
      return result.sale;
    }),

  /**
   * Void a completed sale and reverse its stock and cash movements.
   *
   * Admins act directly; managers and cashiers require an exact admin grant.
   * Cash refunds reverse against the original session while open, or against
   * the actor's active open session at the sale's site once closed.
   */
  void: criticalCommandCashierManagerOrAdminProcedure
    .input(voidSaleInput)
    .mutation(async ({ ctx, input }) => {
      requireRequestSiteId(ctx);
      if (ctx.pairedSiteId) {
        const targetSale = await ctx.db
          .select({ cashSessionId: sales.cashSessionId })
          .from(sales)
          .where(and(eq(sales.id, input.id), eq(sales.tenantId, ctx.tenantId)))
          .get();
        if (targetSale?.cashSessionId) {
          const targetSession = await ctx.db
            .select({ siteId: cashSessions.siteId })
            .from(cashSessions)
            .where(
              and(
                eq(cashSessions.id, targetSale.cashSessionId),
                eq(cashSessions.tenantId, ctx.tenantId)
              )
            )
            .get();
          assertPairedDeviceRecordSite(ctx, targetSession?.siteId);
        }
      }
      const result = await voidSaleService(buildLifecycleContext(ctx), {
        id: input.id,
        reason: input.reason,
        correctionConceptCode: input.correctionConceptCode,
        approvalRequestId: input.approvalRequestId,
      });
      return result.sale;
    }),

  /**
   * Complete a draft sale that was previously created via
   * `sales.create({ status: 'draft' })` and possibly suspended +
   * resumed in between. Flips `status` to `'completed'`, attaches
   * payments + the cash movement, and binds the sale to the caller's
   * currently active cash session (so reports aggregate cash where
   * the money physically landed, not where the draft was born).
   *
   * Invariants:
   * - Target must be `status='draft'` and NOT currently suspended
   * (caller must `sales.resume` first to clear `suspended_at`).
   * - Items are locked at complete-time: no `items` input is accepted.
   * If the operator wants to change the basket they discard this
   * draft (which now reverses stock) and start a fresh one.
   * - The draft's stock was already debited at `sales.create` time, so
   * completing does NOT touch `inventory_balances` (the single source of
   * truth for stock). This is the whole point of the split — double-debit
   * is what we're avoiding.
   * - Any pre-existing `sale_payments` rows (drafts carry placeholder
   * rows from the initial create) are deleted and replaced with the
   * real tenders supplied by the operator.
   *
   * Permissions:
   * - Cashier who owns the active resume claim, or any manager / admin.
   * A restaurant handoff must call `sales.resume` before settlement.
   * - Caller must have an active cash session for their (tenant, site)
   * pair — enforced via `requireActiveCashSession`.
   */
  completeDraft: criticalCommandCashierManagerOrAdminProcedure
    .input(completeDraftInput)
    .mutation(async ({ ctx, input }) => {
      requireRequestSiteId(ctx);
      // orchestration delegated to
      // `application/sales/completeSale`. The fromDraft path covers:
      // ownership check, suspension check, draft-only invariant, line
      // item count, payment resolution, cash session rebind, audit
      // log emission, and post-commit fiscal emit.
      // Use the shared builder rather than an inline literal: it also
      // carries the SSE manager, without which every realtime hook on
      // this path (KDS card, companion ticker) is a silent no-op.
      const result = await completeSale(buildLifecycleContext(ctx), {
        mode: 'fromDraft',
        saleId: input.saleId,
        priceTier: input.priceTier,
        // the customer the cashier attached at payment time.
        // Omitted by an older client, which keeps the draft's value.
        customerId: input.customerId,
        payments: input.payments,
        paymentMethod: input.paymentMethod,
        amountReceived: input.amountReceived,
        paymentStatus: input.paymentStatus,
        notes: input.notes,
        tipAmount: input.tipAmount,
        tipMethod: input.tipMethod ?? null,
        // same pass-through as the fresh path; the
        // use-case re-validates the amount against the live tenant
        // rate at commit time.
        serviceChargeAmount: input.serviceChargeAmount,
        serviceChargeRate: input.serviceChargeRate ?? null,
        // admin override for the credit-limit invariant.
        creditOverride: input.creditOverride ?? false,
        approvalRequests: input.approvalRequests,
        pharmacyEvidenceIds: input.pharmacyEvidenceIds,
        checkoutStartedAt: input.checkoutStartedAt,
        promotionFingerprint: input.promotionFingerprint,
        electronicInvoice: input.electronicInvoice,
      });
      // same shape as the fresh path, so a resumed draft reports
      // its points to the cashier too.
      return {
        ...result.sale,
        change: result.change,
        loyaltyPointsEarned: result.loyaltyPointsEarned ?? 0,
      };
    }),

  /**
   * Reprint a sale receipt. Returns the full sale record so
   * the caller can hand it to the receipt renderer, AND increments
   * `reprintCount` + stamps `lastReprintedAt` / `lastReprintedBy`.
   * One `sale.reprint` audit row is emitted per call.
   *
   * Permissions:
   * - Completed and voided sales can be reprinted (voided prints a
   * copy with an "ANULADA" watermark on the renderer side).
   * - Drafts cannot be reprinted — there is no receipt for a draft.
   * - Cashiers can only reprint sales whose `cashSessionId` matches
   * their currently-active session; manager and admin override the
   * session check.
   */
  // Same class as the cash-drawer writes: this ran on the ungated
  // criticalCommandProcedure, bumping reprintCount and returning full sale
  // PII. It fails closed today only because the in-body ownership check
  // requires the caller's own open session - an accident, not a guard.
  getForReprint: criticalCommandCashierManagerOrAdminProcedure
    .input(getForReprintInput)
    .mutation(async ({ ctx, input }) => {
      const commandContext = asCriticalCommandContext(ctx);
      ctx.db.transaction(
        tx => {
          const existing = tx
            .select()
            .from(sales)
            .where(and(eq(sales.id, input.saleId), eq(sales.tenantId, ctx.tenantId)))
            .get();

          if (!existing) {
            throwServerError({
              trpcCode: 'NOT_FOUND',
              errorCode: 'SALE_NOT_FOUND',
              message: 'Sale not found',
            });
          }
          if (existing.status === 'draft') {
            throwServerError({
              trpcCode: 'BAD_REQUEST',
              errorCode: 'SALE_REPRINT_DRAFT_FORBIDDEN',
              message: 'Draft sales have no receipt to reprint',
            });
          }

          if (ctx.pairedSiteId && existing.cashSessionId) {
            const saleSession = tx
              .select({ siteId: cashSessions.siteId })
              .from(cashSessions)
              .where(
                and(
                  eq(cashSessions.id, existing.cashSessionId),
                  eq(cashSessions.tenantId, ctx.tenantId)
                )
              )
              .get();
            assertPairedDeviceRecordSite(ctx, saleSession?.siteId);
          }

          const actorRole = ctx.user?.role;
          const canOverride = actorRole === 'manager' || actorRole === 'admin';
          if (!canOverride) {
            const activeSession = tx
              .select({ id: cashSessions.id })
              .from(cashSessions)
              .where(
                and(
                  eq(cashSessions.tenantId, ctx.tenantId),
                  eq(cashSessions.cashierId, ctx.user!.id),
                  eq(cashSessions.status, 'open')
                )
              )
              .get();
            if (!activeSession || existing.cashSessionId !== activeSession.id) {
              throwServerError({
                trpcCode: 'FORBIDDEN',
                errorCode: 'SALE_REPRINT_ACTIVE_SESSION_REQUIRED',
                message: 'Cashiers can only reprint sales from their active cash session',
              });
            }
          }

          const now = new Date().toISOString();
          const nextCount = (existing.reprintCount ?? 0) + 1;
          tx.update(sales)
            .set({
              reprintCount: nextCount,
              lastReprintedAt: now,
              lastReprintedBy: ctx.user!.id,
              updatedAt: now,
            })
            .where(and(eq(sales.id, input.saleId), eq(sales.tenantId, ctx.tenantId)))
            .run();

          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            action: 'sale.reprint',
            resourceType: 'sale',
            resourceId: input.saleId,
            before: {
              reprintCount: existing.reprintCount ?? 0,
              lastReprintedAt: existing.lastReprintedAt,
            },
            after: {
              reprintCount: nextCount,
              lastReprintedAt: now,
            },
            metadata: {
              count: nextCount,
              ...(input.reason ? { reason: input.reason } : {}),
              ...(input.reasonDetail ? { reasonDetail: input.reasonDetail } : {}),
            },
          });
          commandContext.completeInTransaction(
            tx as unknown as typeof ctx.db,
            createSaleResourceCommandResultRef(input.saleId)
          );
        },
        { behavior: 'immediate' }
      );

      return getSaleRecord(ctx.db, ctx.tenantId, input.saleId);
    }),
};
