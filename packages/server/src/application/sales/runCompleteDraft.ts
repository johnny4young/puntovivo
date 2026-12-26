import { assertExternalSaleCanProceed } from '../external-orders/sale-binding.js';
/**
 * Draft-completion path of the `completeSale` use-case,
 * extracted from the former monolithic `completeSale.ts` during the
 * megafile decomposition.
 *
 * The pre-tx guards, the frozen-base total computation, and the
 * `db.transaction(...)` body move VERBATIM; the orchestration shared
 * with the fresh path (payment plan, credit pre-flight, credit ledger,
 * fiscal emit, journal effects, KDS enqueue) is delegated to the shared
 * leaves. Behavior parity is the explicit acceptance criterion — proven
 * by the unchanged caller suite.
 *
 * @module application/sales/runCompleteDraft
 */

import { submitKitchenSaleInTransaction } from '../kds/submit.js';
import { and, eq, inArray, isNull } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import type { UserRole } from '@puntovivo/shared/roles';
import {
  getCheckoutApprovalDiscountAmount,
  type CheckoutApprovalContext,
} from '@puntovivo/shared/checkout-approval';
import {
  inventoryLots,
  products,
  saleItemLots,
  saleItemTaxComponents,
  salePayments,
  saleItems,
  sales,
  unitXProduct,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { resolveTenantCurrency } from '../../lib/currency.js';
import { isCashOnlyTender, resolvePayableTotal, roundMoney } from '../../lib/money.js';
import { resolveCashCloseSettings } from '../../services/cash-close-settings.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import {
  evaluateCheckoutLossPrevention,
  recordCheckoutLossPreventionTriggers,
} from '../../services/loss-prevention/index.js';
import { checkoutApprovalResourceId } from '../../services/manager-approvals.js';
import {
  assertCashSessionStillOpen,
  insertCashMovement,
  requireActiveCashSession,
} from '../../services/cash-session.js';
import { assertServiceChargeMatchesTenant } from '../../services/restaurant/settings.js';
import { transitionSaleSerials } from '../../services/product-serials.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import { earnPointsForSale, resolveLoyaltySettings } from '../../services/loyalty.js';
import {
  assertSaleCustomerStillEligible,
  detectPriceOverrides,
  resolveSaleCustomer,
  type PriceOverrideCandidate,
} from './item-resolution.js';
import { isPriceTier, resolveTierUnitPrice } from '@puntovivo/shared/price-tier';
import { resolveSalePaymentPlan, resolveSalePaymentSnapshot } from './pricing.js';
import {
  enforceCreditLimit,
  recordCreditSaleLedgerInTransaction,
  runCreditPreflight,
} from './creditPolicy.js';
import { broadcastSaleCompleted, emitSaleFiscalDocument } from './fiscalPostHook.js';
import {
  buildDraftSaleEffects,
  emitCompleteSaleEffects,
  lookupJournalEventId,
  safeUpdateSaleCompletedSummary,
  type PersistedPaymentEffect,
} from './journal-effects.js';
import { getSaleRecord, type CompleteSaleSaleRecord } from './sale-read.js';
import { resolveCheckoutTiming } from './checkout-timing.js';
import type {
  CompleteSaleContext,
  CompleteSaleInput,
  CompleteSaleLogger,
  CompleteSaleResult,
} from './types.js';
import {
  claimCheckoutApprovals,
  consumeCheckoutApprovals,
  enqueueCheckoutApprovalConsumptions,
  releaseCheckoutApprovals,
  requiredCheckoutApprovalActions,
} from './checkout-approvals.js';
import { resolveSaleHeaderReceiptSnapshots } from './receipt-snapshots.js';
import { createSaleCompletionCommandResultRef } from '../../services/idempotency/commandResultRef.js';
import {
  assertCustomerValueTenderInputs,
  captureEarnedLoyaltyRefs,
  createCustomerValueRedemptionRefs,
  enqueueCustomerValueRedemptions,
  loyaltyEarningBase,
  redeemCustomerValueTender,
} from './customer-value-tenders.js';
import { quotePersistedDraftPromotions } from './promotion-quote.js';
import {
  assertPromotionQuoteFingerprint,
  persistSaleItemPromotionSnapshots,
  type PromotionCheckoutQuote,
} from '../../services/promotions.js';
import { isLotExpiredAt } from '../../services/inventory-lots/index.js';
import { resolveTenantBusinessClock } from '../../services/pharmacy/business-clock.js';
import { allocatePharmacyEvidenceForSale } from '../pharmacy/checkout.js';
import { closeRestaurantCheckForSale } from '../restaurant/service-lifecycle.js';
import { resolveDraftSiteEvidence } from './draft-site.js';
import { ownsActiveDraftClaim } from './draft-ownership.js';
import {
  insertFiscalIntentInTransaction,
  prepareSaleFiscalIntent,
} from '../../services/fiscal/orchestrator/intents.js';
import { resolveFiscalLineDiscountAmount } from '../../services/fiscal/orchestrator/tax-lines.js';
import { resolvePricingSettings } from '../../services/pricing-settings.js';
import type { ResolvedLine } from '../../services/fiscal/orchestrator/types.js';
import { linkPresentationToTender } from '../../services/payments/presentation.js';
import {
  findLinkableWalletCharge,
  linkWalletChargeToTender,
} from '../../services/payments/wallet-confirmation.js';
import { resolveElectronicInvoiceBuyer } from './electronicInvoice.js';
import { transferConfirmationColumns } from './transfer-confirmation.js';

function assertDraftLotsRemainSellable(
  db: DatabaseInstance,
  tenantId: string,
  saleItemIds: readonly string[],
  nowIso: string,
  businessDate: string
): void {
  if (saleItemIds.length === 0) return;
  const lots = db
    .select({
      saleItemId: saleItemLots.saleItemId,
      lotId: inventoryLots.id,
      status: inventoryLots.status,
      expiresAt: inventoryLots.expiresAt,
    })
    .from(saleItemLots)
    .innerJoin(
      inventoryLots,
      and(eq(inventoryLots.id, saleItemLots.lotId), eq(inventoryLots.tenantId, tenantId))
    )
    .where(
      and(eq(saleItemLots.tenantId, tenantId), inArray(saleItemLots.saleItemId, [...saleItemIds]))
    )
    .all();
  const blocked = lots.find(
    lot =>
      (lot.status !== 'active' && lot.status !== 'depleted') ||
      isLotExpiredAt(lot.expiresAt, nowIso, businessDate)
  );
  if (blocked) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'LOT_STOCK_INCONSISTENT',
      message: 'A reserved lot is expired, quarantined or otherwise not sellable',
      details: {
        saleItemId: blocked.saleItemId,
        lotId: blocked.lotId,
        status: blocked.status,
      },
    });
  }
}

/**
 * Draft-completion path (formerly `sales.completeDraft`): finalize a sale
 * already persisted with `status='draft'`.
 *
 * Invariants:
 * - The draft's items + subtotal + tax + discount are IMMUTABLE from the
 * create-time call; only tip / service charge are captured at completion.
 * `baseTotal` is RECOMPUTED from the frozen monetary pieces
 * (`existing.subtotal + existing.taxAmount - existing.discountAmount`),
 * NOT from `existing.total`. This is the no-compounding rule: a draft
 * created with a tip/service-charge already baked into `total` would
 * otherwise see the second tip/charge stack on top of the first and leave
 * `total` out of sync with the `tipAmount` / `serviceChargeAmount`
 * columns. All amounts `roundMoney`-ed, country-agnostic (see `completeSale`).
 *
 * Preconditions: the sale exists, is still `draft` (not already completed),
 * is not suspended (`SALE_COMPLETE_DRAFT_SUSPENDED`), has line items, the
 * actor owns the active resume claim OR is a manager/admin override, and an
 * active cash session exists. A same-site restaurant cashier must claim the
 * parked check through `sales.resume` before settlement.
 *
 * Postconditions: the draft is flipped to a completed sale in one
 * transaction (status, totals, payments, stock, cash movement, audit logs,
 * and a frozen fiscal intent when applicable); materialization, provider
 * delivery, and journal effects run best-effort after commit.
 */
export async function runCompleteDraft(
  ctx: CompleteSaleContext,
  log: CompleteSaleLogger,
  input: Extract<CompleteSaleInput, { mode: 'fromDraft' }>
): Promise<CompleteSaleResult<CompleteSaleSaleRecord>> {
  const existing = await ctx.db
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

  if (existing.status !== 'draft') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_DRAFT_REQUIRED',
      message: 'Only draft sales can be completed',
      details: { operation: 'complete', actualStatus: existing.status },
    });
  }

  if (existing.suspendedAt) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_COMPLETE_DRAFT_SUSPENDED',
      message: 'Resume the draft with sales.resume before completing it',
      details: { saleId: input.saleId },
    });
  }

  const draftSite = resolveDraftSiteEvidence(ctx.db, ctx.tenantId, {
    saleId: existing.id,
    cashSessionId: existing.cashSessionId,
    tableId: existing.tableId,
  });
  const actorRole = ctx.user.role;
  const canOverride = actorRole === 'manager' || actorRole === 'admin';
  const ownsActiveClaim = ownsActiveDraftClaim(existing, ctx.user.id, ctx.deviceId);
  if (!ownsActiveClaim && !canOverride) {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'SALE_SUSPEND_OWNERSHIP_REQUIRED',
      message: 'Resume and claim this draft before completing it',
      details: {
        operation: 'complete',
        claimed: existing.resumedBy !== null,
      },
    });
  }

  const activeCashSession = await requireActiveCashSession(
    ctx.db,
    ctx.tenantId,
    ctx.siteId,
    ctx.user.id
  );
  if (draftSite.siteId && draftSite.siteId !== activeCashSession.siteId) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'SALE_DRAFT_SITE_MISMATCH',
      message: 'Complete the draft at the site where its inventory was reserved',
      details: {
        expectedSiteId: draftSite.siteId,
        actualSiteId: activeCashSession.siteId,
      },
    });
  }

  const draftApprovalItems = await ctx.db
    .select({
      id: saleItems.id,
      productId: saleItems.productId,
      unitId: saleItems.unitId,
      quantity: saleItems.quantity,
      unitPrice: saleItems.unitPrice,
      restaurantModifierAmount: saleItems.restaurantModifierAmount,
      tracksStock: saleItems.tracksStockSnapshot,
      discount: saleItems.discount,
      taxRate: saleItems.taxRate,
      taxKind: saleItems.taxKind,
      taxAmount: saleItems.taxAmount,
      total: saleItems.total,
      unitStandardCode: saleItems.unitStandardCode,
      productNameSnapshot: saleItems.productNameSnapshot,
      productSkuSnapshot: saleItems.productSkuSnapshot,
      productName: products.name,
      productSku: products.sku,
      catalogUnitPrice1: saleItems.catalogUnitPrice1,
      catalogUnitPrice2: saleItems.catalogUnitPrice2,
      catalogUnitPrice3: saleItems.catalogUnitPrice3,
      assignmentPrice: unitXProduct.price,
      assignmentPrice2: unitXProduct.price2,
      assignmentPrice3: unitXProduct.price3,
      assignmentIsBase: unitXProduct.isBase,
      productPrice: products.price,
      productPrice2: products.price2,
      productPrice3: products.price3,
    })
    .from(saleItems)
    .leftJoin(
      products,
      and(eq(products.id, saleItems.productId), eq(products.tenantId, ctx.tenantId))
    )
    .leftJoin(
      unitXProduct,
      and(eq(unitXProduct.productId, products.id), eq(unitXProduct.unitId, saleItems.unitId))
    )
    .where(eq(saleItems.saleId, input.saleId))
    .orderBy(saleItems.id)
    .all();

  if (draftApprovalItems.length === 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_WITHOUT_ITEMS',
      message: 'Cannot complete a draft without line items',
    });
  }

  if (!draftSite.siteId && draftApprovalItems.some(item => item.tracksStock ?? true)) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'SALE_DRAFT_SITE_UNKNOWN',
      message: 'A stock-managed draft cannot be completed without verifiable site provenance',
      details: { saleId: input.saleId },
    });
  }

  const tenantForeignProduct = draftApprovalItems.find(item => item.productName === null);
  if (tenantForeignProduct) {
    // sale_items has no tenant column, so a corrupt/imported row can satisfy
    // the sale FK while pointing at another tenant's product. The scoped
    // LEFT JOIN above deliberately makes that mismatch observable; never
    // complete such a draft using only its frozen price/name snapshots.
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_PRODUCT_INVALID',
      message: 'A draft product no longer belongs to the current tenant',
      details: {
        productId: tenantForeignProduct.productId,
        productName: tenantForeignProduct.productNameSnapshot ?? tenantForeignProduct.productId,
      },
    });
  }

  // Resolve the final customer before pricing: promotions, price-tier
  // validation, internal tenders, receivables and the fiscal buyer must all
  // observe the same tenant-scoped identity.
  const draftCustomerId =
    input.customerId === undefined ? existing.customerId : (input.customerId ?? null);
  const resolvedCustomer = await resolveSaleCustomer(ctx.db, ctx.tenantId, draftCustomerId);
  const finalCustomerId = resolvedCustomer.customerId;
  const appliedPriceTier = isPriceTier(existing.priceTier) ? existing.priceTier : 1;
  if (input.priceTier !== undefined && input.priceTier !== appliedPriceTier) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'SALE_PRICE_TIER_MISMATCH',
      message: 'The selected price tier no longer matches the persisted draft',
      details: { expectedPriceTier: appliedPriceTier, receivedPriceTier: input.priceTier },
    });
  }

  const businessClock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const now = businessClock.nowIso;
  const invoiceBuyer = input.electronicInvoice
    ? await resolveElectronicInvoiceBuyer(ctx.db, ctx.tenantId, input.electronicInvoice, {
        customerId: finalCustomerId,
        siteId: activeCashSession.siteId,
        now,
      })
    : undefined;
  assertDraftLotsRemainSellable(
    ctx.db,
    ctx.tenantId,
    draftApprovalItems.map(item => item.id),
    now,
    businessClock.businessDate
  );
  let appliedPromotionQuote: PromotionCheckoutQuote | null = null;
  if (input.promotionFingerprint) {
    appliedPromotionQuote = quotePersistedDraftPromotions(ctx.db, {
      tenantId: ctx.tenantId,
      siteId: activeCashSession.siteId,
      saleId: input.saleId,
      customerId: finalCustomerId,
      nowIso: now,
      businessDate: businessClock.businessDate,
      timezone: businessClock.timezone,
    });
    assertPromotionQuoteFingerprint(appliedPromotionQuote, input.promotionFingerprint);
  }
  const draftSubtotal = appliedPromotionQuote?.subtotal ?? existing.subtotal ?? 0;
  const draftTaxAmount = appliedPromotionQuote?.taxAmount ?? existing.taxAmount ?? 0;
  const promotionLineByItemId = new Map(
    (appliedPromotionQuote?.lines ?? []).map(line => [line.lineKey.replace(/^draft:/, ''), line])
  );

  // tip / propina layered on top of the frozen draft base.
  // The draft's items + subtotal + tax + discount are immutable from
  // the create-time call (sales.create stored them with status='draft');
  // tip is captured at complete-time so the cashier can confirm it
  // after the customer settles. We recompute `baseTotal` from the
  // frozen monetary pieces rather than `existing.total` — a draft that
  // was created with a tip already baked into `total` would otherwise
  // see the second tip compound on top of the first, leaving
  // `total` out of sync with the new `tipAmount` column.
  const tipAmount = roundMoney(Math.max(0, input.tipAmount ?? 0));
  const tipMethod = tipAmount > 0 ? (input.tipMethod ?? null) : null;
  // service charge layered onto the frozen draft base. The
  // same baseTotal-from-frozen-pieces logic that prevents tip compounding
  // (a draft that was opened with a service charge already in `total`
  // would otherwise see the new charge double-stacked) applies here too.
  const serviceChargeAmount = roundMoney(Math.max(0, input.serviceChargeAmount ?? 0));
  const baseTotal = roundMoney(draftSubtotal + draftTaxAmount - (existing.discountAmount ?? 0));
  const restaurantSettings = await assertServiceChargeMatchesTenant({
    db: ctx.db,
    tenantId: ctx.tenantId,
    base: baseTotal,
    serviceChargeAmount,
  });
  const serviceChargeRate = serviceChargeAmount > 0 ? restaurantSettings.serviceChargeRate : null;
  const grossTotal = roundMoney(baseTotal + tipAmount + serviceChargeAmount);
  const saleCurrencyCode = existing.currencyCode ?? resolveTenantCurrency(ctx.db, ctx.tenantId);
  const cashCloseSettings = await resolveCashCloseSettings(ctx.db, ctx.tenantId);
  const cashRoundingStep = isCashOnlyTender({
    paymentMethod: input.paymentMethod,
    payments: input.payments,
  })
    ? cashCloseSettings.cashRoundingStep
    : null;
  const { total, roundingAdjustment } = resolvePayableTotal(
    grossTotal,
    saleCurrencyCode,
    cashRoundingStep
  );

  // resolve the tender list (split or legacy),
  // payment status, change, and cash collected. The draft is always
  // completing, so `collectCash` is unconditionally true.
  const {
    resolvedPayments,
    creditSaleAmount,
    paymentStatus,
    change,
    cashCollectedAmount,
    cashReceivedSnapshot,
    cashChangeSnapshot,
  } = resolveSalePaymentPlan({
    amountReceived: input.amountReceived,
    payments: input.payments,
    paymentMethod: input.paymentMethod,
    requestedStatus: input.paymentStatus,
    total,
    collectCash: true,
    currencyCode: saleCurrencyCode,
  });

  const persistedTaxComponents = await ctx.db
    .select({
      saleItemId: saleItemTaxComponents.saleItemId,
      componentKey: saleItemTaxComponents.componentKey,
      vatRateId: saleItemTaxComponents.vatRateId,
      taxKind: saleItemTaxComponents.taxKind,
      taxRate: saleItemTaxComponents.taxRate,
      taxableAmount: saleItemTaxComponents.taxableAmount,
      taxAmount: saleItemTaxComponents.taxAmount,
      position: saleItemTaxComponents.position,
    })
    .from(saleItemTaxComponents)
    .where(
      and(
        eq(saleItemTaxComponents.tenantId, ctx.tenantId),
        inArray(
          saleItemTaxComponents.saleItemId,
          draftApprovalItems.map(item => item.id)
        )
      )
    )
    .orderBy(saleItemTaxComponents.saleItemId, saleItemTaxComponents.position)
    .all();
  const persistedTaxComponentsByItem = new Map<string, typeof persistedTaxComponents>();
  for (const component of persistedTaxComponents) {
    const group = persistedTaxComponentsByItem.get(component.saleItemId) ?? [];
    group.push(component);
    persistedTaxComponentsByItem.set(component.saleItemId, group);
  }
  const checkoutPricingSettings = await resolvePricingSettings(ctx.db, ctx.tenantId);
  const priceIncludesTax = appliedPromotionQuote
    ? checkoutPricingSettings.priceIncludesTax
    : (existing.priceIncludesTax ?? checkoutPricingSettings.priceIncludesTax);
  const fiscalLines: ResolvedLine[] = draftApprovalItems.map((item, index) => {
    const promotionLine = promotionLineByItemId.get(item.id);
    const taxComponents =
      promotionLine?.taxComponents ?? persistedTaxComponentsByItem.get(item.id) ?? [];
    const discountPercent = promotionLine
      ? roundMoney(promotionLine.effectiveDiscountRate)
      : item.discount;
    const lineTotal = promotionLine?.lineTotal ?? item.total;
    const taxAmount = promotionLine?.lineTax ?? item.taxAmount;
    return {
      lineNumber: index + 1,
      productId: item.productId,
      // Draft labels are refreshed at checkout. Use the same tenant-scoped
      // catalog read that the transaction freezes on sale_items below, not
      // the earlier draft labels; receipt and fiscal evidence must agree.
      productName: item.productName,
      productSku: item.productSku,
      quantity: item.quantity,
      unitPrice: item.unitPrice,
      discountAmount: resolveFiscalLineDiscountAmount({
        unitPrice: item.unitPrice,
        quantity: item.quantity,
        discountPercent,
        lineTotal,
        taxAmount,
        priceIncludesTax,
        hasPromotions: (promotionLine?.promotions.length ?? 0) > 0,
      }),
      taxRate: item.taxRate,
      taxKind: item.taxKind,
      taxAmount,
      ...(taxComponents.length > 0 ? { taxComponents } : {}),
      lineTotal,
      unitStandardCode: item.unitStandardCode,
    };
  });
  const preparedFiscalIntent = await prepareSaleFiscalIntent({
    db: ctx.db,
    tenantId: ctx.tenantId,
    userId: ctx.user.id,
    saleId: input.saleId,
    siteId: activeCashSession.siteId,
    customerId: finalCustomerId,
    paymentMethod: resolvedPayments.dominantMethod,
    payments: resolvedPayments.rows,
    amounts: {
      subtotal: draftSubtotal,
      taxAmount: draftTaxAmount,
      discountAmount: existing.discountAmount ?? 0,
      tipAmount,
      serviceChargeAmount,
      total: grossTotal,
    },
    lines: fiscalLines,
    completedAt: now,
    log,
    ...(invoiceBuyer ? { kind: 'FEV' as const, buyer: invoiceBuyer } : {}),
  });

  const draftPriceOverrideCandidates: PriceOverrideCandidate[] = draftApprovalItems.map(item => {
    const modifierAmount = roundMoney(item.restaurantModifierAmount ?? 0);
    const baseRetailUnitPrice = roundMoney(
      item.catalogUnitPrice1 ?? item.assignmentPrice ?? item.unitPrice - modifierAmount
    );
    const retailUnitPrice = roundMoney(baseRetailUnitPrice + modifierAmount);
    const fallbackProductPrices = {
      price: item.productPrice ?? baseRetailUnitPrice,
      price2: item.productPrice2 ?? 0,
      price3: item.productPrice3 ?? 0,
    };
    const price2 = roundMoney(
      (item.catalogUnitPrice2 ??
        resolveTierUnitPrice({
          tier: 2,
          assignmentPrice: baseRetailUnitPrice,
          assignmentPrice2: item.assignmentPrice2 ?? 0,
          assignmentPrice3: item.assignmentPrice3 ?? 0,
          isBaseUnit: item.assignmentIsBase === true,
          productPrices: fallbackProductPrices,
        })) + modifierAmount
    );
    const price3 = roundMoney(
      (item.catalogUnitPrice3 ??
        resolveTierUnitPrice({
          tier: 3,
          assignmentPrice: baseRetailUnitPrice,
          assignmentPrice2: item.assignmentPrice2 ?? 0,
          assignmentPrice3: item.assignmentPrice3 ?? 0,
          isBaseUnit: item.assignmentIsBase === true,
          productPrices: fallbackProductPrices,
        })) + modifierAmount
    );
    const referenceUnitPrice =
      appliedPriceTier === 1 ? retailUnitPrice : appliedPriceTier === 2 ? price2 : price3;
    return {
      id: item.id,
      productId: item.productId,
      productName: item.productNameSnapshot ?? item.productName ?? item.productId,
      referenceUnitPrice,
      retailUnitPrice,
      unitPrice: item.unitPrice,
      quantity: item.quantity,
    };
  });
  const draftPriceOverrides = detectPriceOverrides(draftPriceOverrideCandidates);
  // Rows written before catalog-price snapshots shipped cannot prove that a
  // frozen draft price was authorized. Treat them as overrides at completion
  // so a cashier fails closed instead of inheriting today's mutable catalog.
  const hasLegacyUnverifiablePrice = draftApprovalItems.some(
    item =>
      item.catalogUnitPrice1 === null ||
      item.catalogUnitPrice2 === null ||
      item.catalogUnitPrice3 === null
  );
  const headerReceiptSnapshots = await resolveSaleHeaderReceiptSnapshots(ctx.db, ctx.tenantId, {
    customerId: finalCustomerId,
    siteId: activeCashSession.siteId,
    // Restaurant checks preserve their opener on restaurant_checks.opened_by;
    // the receipt must identify the cashier who physically settled the check.
    // Generic retail manager overrides keep their legacy creator semantics.
    cashierId: draftSite.restaurant ? ctx.user.id : existing.createdBy,
  });
  // resolved before the tx (a settings read is a DB round trip and
  // the tx body is sync). A resumed draft is the same sale as a fresh one for
  // the customer, so it must earn the same points.
  const loyaltySettings = await resolveLoyaltySettings(ctx.db, ctx.tenantId);
  assertCustomerValueTenderInputs({
    customerId: finalCustomerId,
    payments: resolvedPayments.rows,
    legacyMethod: input.paymentMethod,
    loyaltySettings,
    isCompletion: true,
  });
  const loyaltyAccrualTotal = loyaltyEarningBase(total, resolvedPayments.rows);

  let loyaltyPointsEarned = 0;
  let creditProjection = await runCreditPreflight({
    db: ctx.db,
    tenantId: ctx.tenantId,
    creditSaleAmount,
    customerId: finalCustomerId,
    allowOverride: input.creditOverride === true,
    enabled: true,
  });

  const checkoutTiming = resolveCheckoutTiming(input.checkoutStartedAt, now);
  const nextSyncVersion = (existing.syncVersion ?? 0) + 1;
  const expectedSyncVersion =
    existing.syncVersion === null
      ? isNull(sales.syncVersion)
      : eq(sales.syncVersion, existing.syncVersion);

  let cashMovementId: string | null = null;
  let completionAuditId: string | null = null;
  let priceOverrideAuditId: string | null = null;
  const paymentEffects: PersistedPaymentEffect[] = [];
  const syncOutboxIds: string[] = [];
  const customerValueRefs = createCustomerValueRedemptionRefs();

  const approvalContext: CheckoutApprovalContext = {
    mode: 'fromDraft',
    saleId: input.saleId,
    customerId: finalCustomerId,
    items: draftApprovalItems.map(item => ({
      productId: item.productId,
      unitId: item.unitId ?? '',
      quantity: item.quantity,
      unitPrice: item.unitPrice,
      discount: item.discount,
    })),
    paymentMethod: input.paymentMethod,
    payments: (input.payments ?? []).map(payment => ({
      method: payment.method,
      amount: payment.amount,
      reference: payment.reference,
      loyaltyPoints: payment.loyaltyPoints ?? null,
    })),
    amountReceived: input.amountReceived ?? null,
    discountAmount: getCheckoutApprovalDiscountAmount(
      draftApprovalItems,
      existing.discountAmount ?? 0
    ),
    total,
    creditAmount: creditSaleAmount,
    tipAmount,
    serviceChargeAmount,
    currencyCode: saleCurrencyCode,
  };
  const baselineApprovalActions = requiredCheckoutApprovalActions({
    role: ctx.user.role as UserRole,
    isCompletion: true,
    // discounts now use the configured per-role threshold.
    hasDiscount: false,
    hasPriceOverride: draftPriceOverrides.length > 0 || hasLegacyUnverifiablePrice,
    hasCreditTender: creditSaleAmount > 0,
    creditOverride: input.creditOverride === true,
  });
  const lossPreventionEvaluation = await evaluateCheckoutLossPrevention({
    db: ctx.db,
    tenantId: ctx.tenantId,
    role: ctx.user.role,
    isCompletion: true,
    items: approvalContext.items,
    discountAmount: approvalContext.discountAmount,
  });
  const requiredApprovalActions = [
    ...new Set([...baselineApprovalActions, ...lossPreventionEvaluation.requiredActions]),
  ];
  recordCheckoutLossPreventionTriggers({
    db: ctx.db,
    tenantId: ctx.tenantId,
    actorId: ctx.user.id,
    siteId: activeCashSession.siteId,
    checkoutResourceId: checkoutApprovalResourceId(approvalContext),
    mode: 'fromDraft',
    evaluation: lossPreventionEvaluation,
    providedActions: (input.approvalRequests ?? []).map(reference => reference.action),
    operationId: ctx.envelope?.operationId,
  });
  const approvalClaims = claimCheckoutApprovals({
    db: ctx.db,
    tenantId: ctx.tenantId,
    siteId: activeCashSession.siteId,
    requesterId: ctx.user.id,
    requiredActions: requiredApprovalActions,
    references: input.approvalRequests,
    context: approvalContext,
  });

  try {
    ctx.db.transaction(
      tx => {
        // Eligibility must be judged by the clock at the moment the writer was
        // actually acquired. A draft that queues behind another writer can
        // cross a promotion's endsAt, or a lot's expiry, while still being
        // validated against the preflight instant captured far earlier.
        //
        // Deliberately SEPARATE from `now`: that one is the frozen business
        // timestamp sealed into the sale rows, the loyalty movement and the
        // fiscal record, and it must not drift. This clock only authorises.
        const writerNow = new Date().toISOString();
        // TOCTOU defense.
        assertCashSessionStillOpen(tx, ctx.tenantId, activeCashSession.id);
        assertExternalSaleCanProceed(tx as unknown as typeof ctx.db, ctx.tenantId, input.saleId);
        const currentDraft = tx
          .select({
            id: sales.id,
            status: sales.status,
            suspendedAt: sales.suspendedAt,
            resumedBy: sales.resumedBy,
            resumedDeviceId: sales.resumedDeviceId,
            cashSessionId: sales.cashSessionId,
            tableId: sales.tableId,
          })
          .from(sales)
          .where(and(eq(sales.id, input.saleId), eq(sales.tenantId, ctx.tenantId)))
          .get();
        if (!currentDraft || currentDraft.status !== 'draft' || currentDraft.suspendedAt) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'SALE_DRAFT_REQUIRED',
            message: 'The draft changed while checkout was being completed',
            details: { operation: 'complete', actualStatus: currentDraft?.status ?? 'missing' },
          });
        }
        const currentDraftSite = resolveDraftSiteEvidence(
          tx as unknown as typeof ctx.db,
          ctx.tenantId,
          {
            saleId: currentDraft.id,
            cashSessionId: currentDraft.cashSessionId,
            tableId: currentDraft.tableId,
          }
        );
        const currentOwnsActiveClaim = ownsActiveDraftClaim(
          currentDraft,
          ctx.user.id,
          ctx.deviceId
        );
        if (!currentOwnsActiveClaim && !canOverride) {
          throwServerError({
            trpcCode: 'FORBIDDEN',
            errorCode: 'SALE_SUSPEND_OWNERSHIP_REQUIRED',
            message: 'Resume and claim this draft before completing it',
            details: {
              operation: 'complete',
              claimed: currentDraft.resumedBy !== null,
            },
          });
        }
        if (currentDraftSite.siteId && currentDraftSite.siteId !== activeCashSession.siteId) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'SALE_DRAFT_SITE_MISMATCH',
            message: 'Complete the draft at the site where its inventory was reserved',
            details: {
              expectedSiteId: currentDraftSite.siteId,
              actualSiteId: activeCashSession.siteId,
            },
          });
        }
        if (!currentDraftSite.siteId && draftApprovalItems.some(item => item.tracksStock ?? true)) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'SALE_DRAFT_SITE_UNKNOWN',
            message: 'A stock-managed draft cannot be completed without verifiable site provenance',
            details: { saleId: input.saleId },
          });
        }
        assertSaleCustomerStillEligible(tx, ctx.tenantId, finalCustomerId);
        assertDraftLotsRemainSellable(
          tx as unknown as typeof ctx.db,
          ctx.tenantId,
          draftApprovalItems.map(item => item.id),
          writerNow,
          businessClock.businessDate
        );
        if (appliedPromotionQuote) {
          const transactionalQuote = quotePersistedDraftPromotions(tx as unknown as typeof ctx.db, {
            tenantId: ctx.tenantId,
            siteId: activeCashSession.siteId,
            saleId: input.saleId,
            customerId: finalCustomerId,
            nowIso: writerNow,
            businessDate: businessClock.businessDate,
            timezone: businessClock.timezone,
          });
          assertPromotionQuoteFingerprint(transactionalQuote, input.promotionFingerprint);
        }

        // Re-run the cupo projection while holding the writer reservation. The
        // pre-flight is deliberately outside the transaction for fast feedback,
        // but it cannot serialize two drafts completed for the same customer.
        creditProjection = enforceCreditLimit({
          db: tx as unknown as typeof ctx.db,
          tenantId: ctx.tenantId,
          creditSaleAmount,
          customerId: finalCustomerId,
          allowOverride: input.creditOverride === true,
          enabled: true,
        });

        // claim the exact draft snapshot before writing any
        // payments or consuming approvals. Suspend, discard, split, and draft
        // edits advance syncVersion/updatedAt, so a concurrent lifecycle change
        // cannot be resurrected as a completed sale from this stale snapshot.
        const completedDraft = tx
          .update(sales)
          .set({
            paymentMethod: resolvedPayments.dominantMethod,
            paymentStatus,
            status: 'completed',
            resumedBy: null,
            resumedDeviceId: null,
            // persist the customer attached at payment time. Resolves
            // to the draft's stored value when the caller omitted the field, so
            // an older client that never sends it is a no-op.
            customerId: finalCustomerId,
            ...headerReceiptSnapshots,
            cashReceivedSnapshot,
            cashChangeSnapshot,
            // Re-bind to the active session so cash reports show the
            // income where it physically arrived.
            cashSessionId: activeCashSession.id,
            notes: input.notes ?? existing.notes,
            // persist the tip captured at complete-time. When
            // no tip was entered we still write 0 / null so a previously
            // partially-staged value never sticks.
            tipAmount,
            tipMethod,
            // persist service charge captured at complete-time.
            serviceChargeAmount,
            serviceChargeRate,
            subtotal: draftSubtotal,
            taxAmount: draftTaxAmount,
            total,
            roundingAdjustment,
            priceIncludesTax,
            ...checkoutTiming,
            syncStatus: 'pending',
            syncVersion: nextSyncVersion,
            updatedAt: now,
          })
          .where(
            and(
              eq(sales.id, input.saleId),
              eq(sales.tenantId, ctx.tenantId),
              eq(sales.status, 'draft'),
              isNull(sales.suspendedAt),
              expectedSyncVersion,
              eq(sales.updatedAt, existing.updatedAt)
            )
          )
          .run();
        if (completedDraft.changes !== 1) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'SALE_DRAFT_REQUIRED',
            message: 'The draft changed while checkout was being completed',
            details: { operation: 'complete', actualStatus: 'stale_snapshot' },
          });
        }

        closeRestaurantCheckForSale(
          tx as unknown as typeof ctx.db,
          {
            tenantId: ctx.tenantId,
            siteId: activeCashSession.siteId,
            actorId: ctx.user.id,
            now,
          },
          input.saleId,
          'settled'
        );

        recordCreditSaleLedgerInTransaction({
          db: tx as unknown as typeof ctx.db,
          tenantId: ctx.tenantId,
          customerId: finalCustomerId,
          creditSaleAmount,
          saleId: input.saleId,
          createdBy: ctx.user.id,
          note: existing.saleNumber,
          businessDate: businessClock.businessDate,
          enabled: true,
        });

        // A draft can remain open while catalog labels change. Refresh every
        // line snapshot at the completion boundary so a later reprint matches
        // what the completed receipt showed, not the earlier draft label.
        // These are the same preflight values used by fiscalLines, so no
        // second catalog read can split receipt and fiscal identities.
        for (const item of draftApprovalItems) {
          const promotionLine = promotionLineByItemId.get(item.id);
          const snapshottedItem = tx
            .update(saleItems)
            .set({
              productNameSnapshot: item.productName,
              productSkuSnapshot: item.productSku,
              ...(promotionLine
                ? {
                    manualDiscountRate: promotionLine.manualDiscountRate,
                    discount: roundMoney(promotionLine.effectiveDiscountRate),
                    taxAmount: promotionLine.lineTax,
                    total: promotionLine.lineTotal,
                  }
                : {}),
            })
            .where(and(eq(saleItems.id, item.id), eq(saleItems.saleId, input.saleId)))
            .run();
          if (snapshottedItem.changes !== 1) {
            throwServerError({
              trpcCode: 'CONFLICT',
              errorCode: 'SALE_DRAFT_REQUIRED',
              message: 'The draft items changed while checkout was being completed',
              details: { operation: 'complete', actualStatus: 'stale_snapshot' },
            });
          }
          if (promotionLine) {
            tx.delete(saleItemTaxComponents)
              .where(
                and(
                  eq(saleItemTaxComponents.tenantId, ctx.tenantId),
                  eq(saleItemTaxComponents.saleItemId, item.id)
                )
              )
              .run();
            for (const component of promotionLine.taxComponents) {
              tx.insert(saleItemTaxComponents)
                .values({
                  id: nanoid(),
                  tenantId: ctx.tenantId,
                  saleItemId: item.id,
                  componentKey: component.componentKey,
                  vatRateId: component.vatRateId,
                  taxKind: component.taxKind,
                  taxRate: component.taxRate,
                  taxableAmount: component.taxableAmount,
                  taxAmount: component.taxAmount,
                  position: component.position,
                  createdAt: now,
                })
                .run();
            }
            const persistedPromotions = persistSaleItemPromotionSnapshots(
              tx as unknown as typeof ctx.db,
              {
                tenantId: ctx.tenantId,
                saleItemId: item.id,
                promotions: promotionLine.promotions,
                createdAt: now,
                sync: { envelope: ctx.envelope ?? null, deviceId: ctx.deviceId ?? null },
              }
            );
            syncOutboxIds.push(...persistedPromotions.outboxIds);
          }
        }

        const pharmacyAllocation = allocatePharmacyEvidenceForSale(
          tx as unknown as typeof ctx.db,
          {
            tenantId: ctx.tenantId,
            actorId: ctx.user.id,
            siteId: activeCashSession.siteId,
            envelope: ctx.envelope ?? null,
            deviceId: ctx.deviceId ?? null,
          },
          {
            saleId: input.saleId,
            evidenceIds: input.pharmacyEvidenceIds ?? [],
            countryCode: businessClock.countryCode,
            businessDate: businessClock.businessDate,
            timezone: businessClock.timezone,
            localeVersion: businessClock.localeVersion,
            nowIso: now,
          }
        );
        syncOutboxIds.push(...pharmacyAllocation.syncOutboxIds);

        // Replace any placeholder payment rows the draft might have
        // carried from its initial `sales.create` call with the real
        // tenders captured at complete-time.
        tx.delete(salePayments)
          .where(
            and(eq(salePayments.saleId, input.saleId), eq(salePayments.tenantId, ctx.tenantId))
          )
          .run();

        for (const payment of resolvedPayments.rows) {
          const paymentId = nanoid();
          const tenderAmount = roundMoney(payment.amount);
          const paymentSnapshot = resolveSalePaymentSnapshot(tx, {
            tenantId: ctx.tenantId,
            siteId: activeCashSession.siteId,
            method: payment.method,
            amount: tenderAmount,
            transferDestinationId: payment.transferDestinationId,
            feeRates: cashCloseSettings.paymentFeeRates,
          });
          const walletChargeId = findLinkableWalletCharge(tx, {
            tenantId: ctx.tenantId,
            method: payment.method,
            reference: payment.reference ?? null,
            amount: tenderAmount,
          });
          tx.insert(salePayments)
            .values({
              id: paymentId,
              tenantId: ctx.tenantId,
              saleId: input.saleId,
              method: payment.method,
              amount: tenderAmount,
              reference: payment.reference,
              loyaltyPoints: payment.loyaltyPoints ?? null,
              transferDestinationId: paymentSnapshot.transferDestinationId,
              transferDestinationLabel: paymentSnapshot.transferDestinationLabel,
              feeRatePct: paymentSnapshot.feeRatePct,
              feeAmount: paymentSnapshot.feeAmount,
              ...transferConfirmationColumns({
                method: payment.method,
                reference: payment.reference,
                providerConfirmed: walletChargeId !== null,
                actorId: ctx.user.id,
                now,
              }),
              syncStatus: 'pending',
              syncVersion: 1,
              createdAt: now,
            })
            .run();
          if (payment.method === 'transfer' && payment.presentationId) {
            linkPresentationToTender(tx, {
              tenantId: ctx.tenantId,
              siteId: activeCashSession.siteId,
              saleId: input.saleId,
              salePaymentId: paymentId,
              presentationId: payment.presentationId,
              amount: tenderAmount,
              actorId: ctx.user.id,
            });
          }
          paymentEffects.push({
            id: paymentId,
            method: payment.method,
            amount: tenderAmount,
          });
          if (walletChargeId) {
            linkWalletChargeToTender(tx, {
              tenantId: ctx.tenantId,
              chargeId: walletChargeId,
              salePaymentId: paymentId,
            });
          }
          redeemCustomerValueTender(tx, {
            tenantId: ctx.tenantId,
            customerId: finalCustomerId,
            saleId: input.saleId,
            salePaymentId: paymentId,
            payment,
            currencyCode: existing.currencyCode,
            loyaltySettings,
            createdBy: ctx.user.id,
            now,
            refs: customerValueRefs,
          });
        }

        cashMovementId = insertCashMovement({
          tx,
          tenantId: ctx.tenantId,
          sessionId: activeCashSession.id,
          type: 'sale',
          amount: cashCollectedAmount,
          referenceId: input.saleId,
          note: `Sale ${existing.saleNumber} · completed from draft`,
          createdBy: ctx.user.id,
          createdAt: now,
        });

        // a resumed draft earns exactly like a fresh sale: same money,
        // same customer, so the same points. Suspending a change is a cashier
        // workflow detail the customer never agreed to be charged for. Mirrors
        // the fresh path: idempotent per (account, sale), wrapped in a SAVEPOINT
        // so a half-written ledger can never ride to COMMIT, and best-effort so
        // a loyalty failure never blocks the register.
        try {
          tx.transaction(loyaltyTx => {
            loyaltyPointsEarned = earnPointsForSale(loyaltyTx, {
              tenantId: ctx.tenantId,
              customerId: finalCustomerId,
              saleId: input.saleId,
              total: loyaltyAccrualTotal,
              settings: loyaltySettings,
              nowIso: now,
            });
            if (loyaltyPointsEarned > 0) {
              captureEarnedLoyaltyRefs(loyaltyTx as unknown as typeof ctx.db, {
                tenantId: ctx.tenantId,
                saleId: input.saleId,
                refs: customerValueRefs,
              });
            }
          });
        } catch (error) {
          loyaltyPointsEarned = 0;
          log?.warn?.({ err: error, saleId: input.saleId }, 'loyalty accrual skipped');
        }

        if (draftPriceOverrides.length > 0) {
          priceOverrideAuditId = writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId: ctx.user.id,
            action: 'sale.price_override',
            resourceType: 'sale',
            resourceId: input.saleId,
            before: null,
            after: {
              saleNumber: existing.saleNumber,
              overrideCount: draftPriceOverrides.length,
            },
            metadata: {
              overrides: draftPriceOverrides,
              priceTier: appliedPriceTier,
              evaluatedAtCompletion: true,
            },
          });
        }

        // Parity with void / return / park / resume / discard / reprint:
        // every state-change on an existing sale leaves a `sale.*` audit row.
        completionAuditId = writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user.id,
          action: 'sale.complete',
          resourceType: 'sale',
          resourceId: input.saleId,
          before: {
            status: 'draft',
            cashSessionId: existing.cashSessionId,
            paymentStatus: existing.paymentStatus,
            resumedBy: existing.resumedBy,
            resumedDeviceId: existing.resumedDeviceId,
            // the customer became mutable at completion, and a
            // manager can complete someone else's draft. Re-assigning moves the
            // receivable, the loyalty accrual, and the fiscal buyer, so the
            // before/after pair has to carry it or the change is
            // unreconstructible from the audit log.
            customerId: existing.customerId,
          },
          after: {
            status: 'completed',
            cashSessionId: activeCashSession.id,
            paymentStatus,
            total,
            customerId: finalCustomerId,
            resumedBy: null,
            resumedDeviceId: null,
          },
          metadata: {
            completedFromDraft: true,
            saleNumber: existing.saleNumber,
            ...(draftSite.restaurant
              ? {
                  restaurantServiceId: draftSite.restaurant.serviceId,
                  restaurantOpenedBy: draftSite.restaurant.openedBy,
                  settledBy: ctx.user.id,
                  restaurantHandoff: draftSite.restaurant.openedBy !== ctx.user.id,
                }
              : {}),
            ...(input.payments && input.payments.length > 0
              ? { tenderCount: input.payments.length }
              : {}),
            // surface tip in the audit row only when captured;
            // suppressing the keys at zero keeps audit reads scannable.
            // `tipMethod` is omitted (rather than written as `null`) when
            // the caller did not specify a method.
            ...(tipAmount > 0 ? { tipAmount, ...(tipMethod ? { tipMethod } : {}) } : {}),
            // mirror the tip pattern for service charge.
            ...(serviceChargeAmount > 0
              ? {
                  serviceChargeAmount,
                  ...(serviceChargeRate !== null ? { serviceChargeRate } : {}),
                }
              : {}),
          },
        });

        // closure — admin authorised a credit sale whose projected
        // balance exceeded the customer's cupo. `overrideApplied` is true
        // only when (exceedsLimit && allowOverride === true), so the row
        // never fires for admin-completed sales that stayed under the limit.
        // `finalCustomerId` is the customer resolved above: the input value
        // when supplied, otherwise the customer already frozen on the draft.
        if (creditProjection?.overrideApplied === true && finalCustomerId) {
          writeAuditLog({
            tx,
            tenantId: ctx.tenantId,
            actorId: ctx.user.id,
            action: 'sale.credit_override',
            resourceType: 'sale',
            resourceId: input.saleId,
            before: null,
            after: {
              customerId: finalCustomerId,
              creditLimit: creditProjection.creditLimit,
              currentBalance: creditProjection.currentBalance,
              projectedBalance: creditProjection.projectedBalance,
              attemptedAmount: creditProjection.attemptedAmount,
            },
            metadata: {
              actorRole: ctx.user.role,
              saleNumber: existing.saleNumber,
              completedFromDraft: true,
            },
          });
        }
        consumeCheckoutApprovals({
          tx,
          tenantId: ctx.tenantId,
          requesterId: ctx.user.id,
          claims: approvalClaims,
          saleId: input.saleId,
          saleNumber: existing.saleNumber,
        });
        transitionSaleSerials(tx as unknown as typeof ctx.db, {
          tenantId: ctx.tenantId,
          saleItemIds: draftApprovalItems.map(item => item.id),
          from: 'reserved',
          to: 'sold',
          now,
          syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
        });
        syncOutboxIds.push(
          enqueueSyncInTransaction(
            {
              db: tx as unknown as typeof ctx.db,
              tenantId: ctx.tenantId,
              envelope: ctx.envelope ?? null,
              deviceId: ctx.deviceId ?? null,
            },
            {
              entityType: 'sales',
              entityId: input.saleId,
              operation: 'update',
              data: {
                id: input.saleId,
                status: 'completed',
                completedFromDraft: true,
                total,
                subtotal: draftSubtotal,
                taxAmount: draftTaxAmount,
                paymentStatus,
                // A completion can attach or reassign the customer; the
                // outbox snapshot must not leave a peer on the draft value.
                customerId: finalCustomerId,
              },
            }
          ).id
        );
        syncOutboxIds.push(
          ...enqueueCustomerValueRedemptions(tx as unknown as typeof ctx.db, ctx, customerValueRefs)
        );
        insertFiscalIntentInTransaction(tx as unknown as typeof ctx.db, preparedFiscalIntent);
        submitKitchenSaleInTransaction(
          tx as unknown as typeof ctx.db,
          { tenantId: ctx.tenantId, siteId: activeCashSession.siteId, actorId: ctx.user.id },
          input.saleId
        );
        ctx.completeInTransaction?.(
          tx as unknown as typeof ctx.db,
          createSaleCompletionCommandResultRef({
            saleId: input.saleId,
            responseShape: 'completed_draft',
            change,
            loyaltyPointsEarned,
          })
        );
      },
      { behavior: 'immediate' }
    );
  } catch (error) {
    releaseCheckoutApprovals(ctx.db, ctx.tenantId, approvalClaims);
    throw error;
  }

  await enqueueCheckoutApprovalConsumptions(ctx, approvalClaims);

  // emit the sale document (DEE, or FEV on request) on first completion of the draft.
  const fiscalEmitId = await emitSaleFiscalDocument({
    db: ctx.db,
    tenantId: ctx.tenantId,
    userId: ctx.user.id,
    log,
    saleId: input.saleId,
    enabled: true,
  });

  const completed = await getSaleRecord(ctx.db, ctx.tenantId, input.saleId);

  const journalEventId = await lookupJournalEventId(
    ctx.db,
    ctx.tenantId,
    ctx.envelope?.operationId
  );
  if (journalEventId) {
    await safeUpdateSaleCompletedSummary(ctx, log, journalEventId, {
      saleId: input.saleId,
      saleNumber: existing.saleNumber,
      siteId: activeCashSession.siteId,
      cashSessionId: activeCashSession.id,
      customerId: completed.customerId,
      subtotal: completed.subtotal,
      taxAmount: completed.taxAmount,
      discountAmount: completed.discountAmount,
      total: completed.total,
      paymentMethod: resolvedPayments.dominantMethod,
    });

    const effects = buildDraftSaleEffects({
      saleId: input.saleId,
      saleNumber: existing.saleNumber,
      total,
      dominantMethod: resolvedPayments.dominantMethod,
      paymentStatus,
      paymentEffects,
      cashMovementId,
      sessionId: activeCashSession.id,
      cashCollectedAmount,
      completionAuditId,
      priceOverrideAuditId,
      syncOutboxIds,
      fiscalEmitId,
    });
    await emitCompleteSaleEffects(ctx.db, log, journalEventId, effects);
  }

  // Kitchen preparation and invalidation already committed with the sale.

  // Feed the read-only companion ticker; post-commit and best-effort.
  broadcastSaleCompleted(ctx, {
    id: input.saleId,
    saleNumber: completed.saleNumber,
    total: completed.total,
  });

  return {
    sale: completed as CompleteSaleSaleRecord,
    change,
    journalEventId,
    loyaltyPointsEarned,
  };
}
