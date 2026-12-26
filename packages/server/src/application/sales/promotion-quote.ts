/** Authoritative promotion previews for fresh carts and persisted drafts. */
import { and, asc, eq, inArray } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  inventoryLots,
  products,
  restaurantCheckLines,
  restaurantChecks,
  restaurantRounds,
  saleItemLots,
  saleItemPromotions,
  saleItemTaxComponents,
  saleItems,
  sales,
  tenants,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import { isLotExpiredAt } from '../../services/inventory-lots/index.js';
import { parsePricingSettings } from '../../services/pricing-settings.js';
import {
  quotePromotions,
  type PromotionCheckoutQuote,
  type PromotionPricingLine,
  type SettledLinePromotionGrant,
} from '../../services/promotions.js';
import { legacyComponent } from '../../services/tax-components.js';
import type { PromotionQuoteInput } from '../../trpc/schemas/sales.js';
import { getNormalizedSaleQuantity } from './policies.js';
import {
  resolveSaleCustomer,
  resolveSaleItems,
  type ResolvedSaleCustomer,
} from './item-resolution.js';
import { quoteResolvedSalePromotions } from './promotion-pricing.js';
import { resolveDraftSiteEvidence } from './draft-site.js';
import { resolveTenantBusinessClock } from '../../services/pharmacy/business-clock.js';

export interface PromotionQuoteContext {
  db: DatabaseInstance;
  tenantId: string;
  siteId: string;
}

function requireDraft(
  sale: typeof sales.$inferSelect | undefined
): asserts sale is typeof sales.$inferSelect {
  if (!sale) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'SALE_NOT_FOUND',
      message: 'Sale not found',
    });
  }
  if (sale.status !== 'draft' || sale.suspendedAt !== null) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_DRAFT_REQUIRED',
      message: 'Only a resumed draft can be quoted for completion',
    });
  }
}

async function quoteFresh(
  ctx: PromotionQuoteContext,
  input: Extract<PromotionQuoteInput, { mode: 'fresh' }>
) {
  const customer = await resolveSaleCustomer(ctx.db, ctx.tenantId, input.customerId);
  const businessClock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const priceTier = input.priceTier ?? customer.priceTier;
  const resolved = await resolveSaleItems(ctx.db, ctx.tenantId, ctx.siteId, input.items, priceTier);
  return quoteResolvedSalePromotions(ctx.db, {
    tenantId: ctx.tenantId,
    siteId: ctx.siteId,
    customerId: customer.customerId,
    resolvedItems: resolved,
    headerDiscountAmount: input.discountAmount,
    nowIso: businessClock.nowIso,
    businessDate: businessClock.businessDate,
    timezone: businessClock.timezone,
  });
}

async function resolveDraftCustomer(
  db: DatabaseInstance,
  tenantId: string,
  sale: typeof sales.$inferSelect,
  inputCustomerId: string | null | undefined
): Promise<ResolvedSaleCustomer> {
  return resolveSaleCustomer(
    db,
    tenantId,
    inputCustomerId === undefined ? sale.customerId : inputCustomerId
  );
}

interface QuoteSaleScopeEntry {
  saleId: string;
  settled: boolean;
  includeInOutput: boolean;
  customerId: string | null;
  discountAmount?: number | undefined;
}

function quotePersistedSalesScope(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    primaryCustomerId: string | null;
    entries: readonly QuoteSaleScopeEntry[];
    headerDiscountAmount: number;
    allowEmptyTarget: boolean;
    loadRestaurantOrderTimes: boolean;
    nowIso: string;
    businessDate?: string | undefined;
    timezone?: string | undefined;
  }
): PromotionCheckoutQuote {
  const allSaleIds = args.entries.map(entry => entry.saleId);
  const tenant = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, args.tenantId))
    .get();
  const pricing = parsePricingSettings(tenant?.settings);

  const emptyQuote = () =>
    quotePromotions(db, {
      tenantId: args.tenantId,
      siteId: args.siteId,
      customerId: args.primaryCustomerId,
      lines: [],
      priceIncludesTax: pricing.priceIncludesTax,
      headerDiscountAmount: args.headerDiscountAmount,
      nowIso: args.nowIso,
      ...(args.businessDate ? { businessDate: args.businessDate } : {}),
      ...(args.timezone ? { timezone: args.timezone } : {}),
    });

  if (allSaleIds.length === 0) {
    if (!args.allowEmptyTarget) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SALE_WITHOUT_ITEMS',
        message: 'Cannot quote a draft without line items',
      });
    }
    return emptyQuote();
  }

  const rawRows = args.loadRestaurantOrderTimes
    ? db
        .select({
          id: saleItems.id,
          saleId: saleItems.saleId,
          productId: saleItems.productId,
          categoryId: products.categoryId,
          quantity: saleItems.quantity,
          unitPrice: saleItems.unitPrice,
          unitEquivalence: saleItems.unitEquivalence,
          discount: saleItems.discount,
          manualDiscountRate: saleItems.manualDiscountRate,
          taxKind: saleItems.taxKind,
          taxRate: saleItems.taxRate,
          taxAmount: saleItems.taxAmount,
          total: saleItems.total,
          tracksLots: products.tracksLots,
          roundSubmittedAt: restaurantRounds.submittedAt,
          checkLineCreatedAt: restaurantCheckLines.createdAt,
        })
        .from(saleItems)
        .innerJoin(
          products,
          and(eq(products.id, saleItems.productId), eq(products.tenantId, args.tenantId))
        )
        .leftJoin(
          restaurantCheckLines,
          and(
            eq(restaurantCheckLines.saleItemId, saleItems.id),
            eq(restaurantCheckLines.tenantId, args.tenantId)
          )
        )
        .leftJoin(
          restaurantRounds,
          and(
            eq(restaurantRounds.id, restaurantCheckLines.roundId),
            eq(restaurantRounds.tenantId, args.tenantId)
          )
        )
        .where(inArray(saleItems.saleId, allSaleIds))
        .orderBy(asc(saleItems.id))
        .all()
    : db
        .select({
          id: saleItems.id,
          saleId: saleItems.saleId,
          productId: saleItems.productId,
          categoryId: products.categoryId,
          quantity: saleItems.quantity,
          unitPrice: saleItems.unitPrice,
          unitEquivalence: saleItems.unitEquivalence,
          discount: saleItems.discount,
          manualDiscountRate: saleItems.manualDiscountRate,
          taxKind: saleItems.taxKind,
          taxRate: saleItems.taxRate,
          taxAmount: saleItems.taxAmount,
          total: saleItems.total,
          tracksLots: products.tracksLots,
        })
        .from(saleItems)
        .innerJoin(
          products,
          and(eq(products.id, saleItems.productId), eq(products.tenantId, args.tenantId))
        )
        .where(inArray(saleItems.saleId, allSaleIds))
        .orderBy(asc(saleItems.id))
        .all()
        .map(row => ({ ...row, roundSubmittedAt: null, checkLineCreatedAt: null }));

  const rowsBySaleId = new Map<string, typeof rawRows>();
  for (const row of rawRows) {
    const group = rowsBySaleId.get(row.saleId) ?? [];
    group.push(row);
    rowsBySaleId.set(row.saleId, group);
  }

  let targetItemCount = 0;
  for (const entry of args.entries) {
    if (entry.includeInOutput) {
      targetItemCount += rowsBySaleId.get(entry.saleId)?.length ?? 0;
    }
  }
  if (targetItemCount === 0) {
    if (!args.allowEmptyTarget) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'SALE_WITHOUT_ITEMS',
        message: 'Cannot quote a draft without line items',
      });
    }
    return emptyQuote();
  }

  const allItemIds = rawRows.map(row => row.id);
  const openSaleIds = new Set(args.entries.filter(e => !e.settled).map(e => e.saleId));
  const openItemIds = rawRows.filter(r => openSaleIds.has(r.saleId)).map(r => r.id);
  const settledItemIds = rawRows.filter(r => !openSaleIds.has(r.saleId)).map(r => r.id);

  const componentRows =
    allItemIds.length === 0
      ? []
      : db
          .select()
          .from(saleItemTaxComponents)
          .where(
            and(
              eq(saleItemTaxComponents.tenantId, args.tenantId),
              inArray(saleItemTaxComponents.saleItemId, allItemIds)
            )
          )
          .orderBy(asc(saleItemTaxComponents.saleItemId), asc(saleItemTaxComponents.position))
          .all();
  const componentsByItem = new Map<string, typeof componentRows>();
  for (const component of componentRows) {
    const group = componentsByItem.get(component.saleItemId) ?? [];
    group.push(component);
    componentsByItem.set(component.saleItemId, group);
  }

  const lotRows =
    openItemIds.length === 0
      ? []
      : db
          .select({
            saleItemId: saleItemLots.saleItemId,
            lotId: saleItemLots.lotId,
            quantity: saleItemLots.quantity,
            status: inventoryLots.status,
            expiresAt: inventoryLots.expiresAt,
          })
          .from(saleItemLots)
          .innerJoin(
            inventoryLots,
            and(eq(inventoryLots.id, saleItemLots.lotId), eq(inventoryLots.tenantId, args.tenantId))
          )
          .where(
            and(
              eq(saleItemLots.tenantId, args.tenantId),
              inArray(saleItemLots.saleItemId, openItemIds)
            )
          )
          .orderBy(asc(saleItemLots.saleItemId), asc(saleItemLots.id))
          .all();
  const lotsByItem = new Map<string, typeof lotRows>();
  for (const lot of lotRows) {
    const group = lotsByItem.get(lot.saleItemId) ?? [];
    group.push(lot);
    lotsByItem.set(lot.saleItemId, group);
  }

  const settledPromoRows =
    settledItemIds.length === 0
      ? []
      : db
          .select({
            saleItemId: saleItemPromotions.saleItemId,
            promotionId: saleItemPromotions.promotionId,
            discountAmount: saleItemPromotions.discountAmount,
            combinable: saleItemPromotions.combinable,
          })
          .from(saleItemPromotions)
          .where(
            and(
              eq(saleItemPromotions.tenantId, args.tenantId),
              inArray(saleItemPromotions.saleItemId, settledItemIds)
            )
          )
          .orderBy(asc(saleItemPromotions.saleItemId), asc(saleItemPromotions.position))
          .all();
  const settledPromosByItem = new Map<string, SettledLinePromotionGrant[]>();
  for (const promo of settledPromoRows) {
    const group = settledPromosByItem.get(promo.saleItemId) ?? [];
    group.push({
      promotionId: promo.promotionId,
      discountAmount: promo.discountAmount,
      combinable: promo.combinable,
    });
    settledPromosByItem.set(promo.saleItemId, group);
  }

  const lines: PromotionPricingLine[] = [];
  for (const entry of args.entries) {
    const saleRows = rowsBySaleId.get(entry.saleId) ?? [];
    for (const row of saleRows) {
      const persistedComponents = componentsByItem.get(row.id);
      const taxComponents = persistedComponents ?? [
        legacyComponent({
          vatRateId: null,
          taxKind: row.taxKind,
          taxRate: row.taxRate,
        }),
      ];
      const pricedAt = args.loadRestaurantOrderTimes
        ? (row.roundSubmittedAt ?? row.checkLineCreatedAt ?? undefined)
        : undefined;

      if (entry.settled) {
        const settledGrants = settledPromosByItem.get(row.id) ?? [];
        const settledPromoSum = settledGrants.reduce(
          (sum, grant) => roundMoney(sum + grant.discountAmount),
          0
        );
        lines.push({
          lineKey: `settled:${row.id}`,
          productId: row.productId,
          categoryId: row.categoryId,
          quantity: row.quantity,
          normalizedQuantity: getNormalizedSaleQuantity(row.quantity, row.unitEquivalence),
          unitPrice: row.unitPrice,
          manualDiscountRate:
            row.manualDiscountRate ?? (settledGrants.length > 0 ? 0 : row.discount),
          taxComponents,
          tracksLots: row.tracksLots,
          pricedAt,
          customerId: entry.customerId,
          settled: true,
          settledPromotions: settledGrants,
          settledPrePromoTotal: roundMoney(row.total + settledPromoSum),
          includeInOutput: false,
        });
        continue;
      }

      const lineBase = roundMoney(row.total - row.taxAmount);
      lines.push({
        lineKey: `draft:${row.id}`,
        productId: row.productId,
        categoryId: row.categoryId,
        quantity: row.quantity,
        normalizedQuantity: getNormalizedSaleQuantity(row.quantity, row.unitEquivalence),
        unitPrice: row.unitPrice,
        manualDiscountRate: row.manualDiscountRate ?? row.discount,
        taxComponents,
        tracksLots: row.tracksLots,
        pricedAt,
        customerId: entry.customerId,
        settled: false,
        includeInOutput: entry.includeInOutput,
        lotAllocations: (lotsByItem.get(row.id) ?? []).map(lot => ({
          lotId: lot.lotId,
          quantity: lot.quantity,
          sellable:
            (lot.status === 'active' || lot.status === 'depleted') &&
            !isLotExpiredAt(lot.expiresAt, args.nowIso, args.businessDate),
        })),
        frozenDraftTotals: {
          lineBase,
          lineTax: row.taxAmount,
          lineTotal: row.total,
          components: persistedComponents
            ? persistedComponents.map((comp, idx) => ({
                componentKey: comp.componentKey,
                position: comp.position ?? idx,
                vatRateId: comp.vatRateId,
                taxKind: comp.taxKind,
                taxRate: comp.taxRate,
                taxableAmount: comp.taxableAmount,
                taxAmount: comp.taxAmount,
              }))
            : [
                {
                  ...legacyComponent({
                    vatRateId: null,
                    taxKind: row.taxKind,
                    taxRate: row.taxRate,
                  }),
                  position: 0,
                  taxableAmount: lineBase,
                  taxAmount: row.taxAmount,
                },
              ],
        },
      });
    }
  }

  const quote = quotePromotions(db, {
    tenantId: args.tenantId,
    siteId: args.siteId,
    customerId: args.primaryCustomerId,
    lines,
    priceIncludesTax: pricing.priceIncludesTax,
    headerDiscountAmount: args.headerDiscountAmount,
    nowIso: args.nowIso,
    ...(args.businessDate ? { businessDate: args.businessDate } : {}),
    ...(args.timezone ? { timezone: args.timezone } : {}),
  });

  // In multi-check prechecks, ensure no individual open check has a header
  // discount exceeding its post-promotion total (which completeDraft rejects).
  const targetEntriesWithHeaderDiscount = args.entries.filter(
    entry => entry.includeInOutput && (entry.discountAmount ?? 0) > 0
  );
  if (
    targetEntriesWithHeaderDiscount.length > 0 &&
    args.entries.filter(e => e.includeInOutput).length > 1
  ) {
    const saleIdByLineKey = new Map<string, string>();
    for (const entry of args.entries) {
      if (!entry.includeInOutput) continue;
      for (const row of rowsBySaleId.get(entry.saleId) ?? []) {
        saleIdByLineKey.set(`draft:${row.id}`, entry.saleId);
      }
    }
    const totalBySaleId = new Map<string, number>();
    for (const line of quote.lines) {
      const sid = saleIdByLineKey.get(line.lineKey);
      if (!sid) continue;
      totalBySaleId.set(sid, roundMoney((totalBySaleId.get(sid) ?? 0) + line.lineTotal));
    }
    for (const entry of targetEntriesWithHeaderDiscount) {
      const checkTotal = totalBySaleId.get(entry.saleId) ?? 0;
      if (roundMoney(checkTotal - (entry.discountAmount ?? 0)) < 0) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PROMOTION_STATE_INVALID',
          message: 'Discounts exceed the quoted checkout total',
        });
      }
    }
  }

  return quote;
}

function loadRestaurantServiceScopeEntries(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    serviceId: string;
    targetSaleIds: ReadonlySet<string>;
    customerIdOverrides?: ReadonlyMap<string, string | null> | undefined;
  }
): QuoteSaleScopeEntry[] {
  const rows = db
    .select({
      checkStatus: restaurantChecks.status,
      saleId: sales.id,
      saleStatus: sales.status,
      customerId: sales.customerId,
      discountAmount: sales.discountAmount,
      returnState: sales.returnState,
    })
    .from(restaurantChecks)
    .innerJoin(sales, and(eq(sales.id, restaurantChecks.saleId), eq(sales.tenantId, args.tenantId)))
    .where(
      and(
        eq(restaurantChecks.tenantId, args.tenantId),
        eq(restaurantChecks.serviceId, args.serviceId),
        inArray(restaurantChecks.status, ['open', 'settled']),
        inArray(sales.status, ['draft', 'completed'])
      )
    )
    .orderBy(asc(restaurantChecks.openedAt), asc(restaurantChecks.id))
    .all();

  const entries: QuoteSaleScopeEntry[] = [];
  for (const row of rows) {
    const isTarget = args.targetSaleIds.has(row.saleId);
    if (row.checkStatus === 'open') {
      if (row.saleStatus !== 'draft') continue;
      entries.push({
        saleId: row.saleId,
        settled: false,
        includeInOutput: isTarget,
        customerId: args.customerIdOverrides?.has(row.saleId)
          ? (args.customerIdOverrides.get(row.saleId) ?? null)
          : row.customerId,
        discountAmount: row.discountAmount,
      });
      continue;
    }
    // Settled sibling checks stay frozen in pools unless fully refunded.
    if (isTarget) continue;
    if (row.saleStatus !== 'completed' || row.returnState === 'refunded') continue;
    entries.push({
      saleId: row.saleId,
      settled: true,
      includeInOutput: false,
      customerId: row.customerId,
    });
  }
  return entries;
}

/**
 * Quote promotions for one or more open checks of a restaurant service
 * (used by precheck previews, including suspended checks and empty drafts).
 */
export function quoteRestaurantServicePromotions(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    serviceId: string;
    targetSaleIds: readonly string[];
    nowIso: string;
    businessDate?: string | undefined;
    timezone?: string | undefined;
  }
): PromotionCheckoutQuote {
  const targetSaleIdSet = new Set(args.targetSaleIds);
  const entries = loadRestaurantServiceScopeEntries(db, {
    tenantId: args.tenantId,
    serviceId: args.serviceId,
    targetSaleIds: targetSaleIdSet,
  });
  const targetEntries = entries.filter(entry => entry.includeInOutput);
  const primaryCustomerId =
    targetEntries.length === 1 ? (targetEntries[0]!.customerId ?? null) : null;
  const headerDiscountAmount = targetEntries.reduce(
    (sum, entry) => roundMoney(sum + (entry.discountAmount ?? 0)),
    0
  );
  return quotePersistedSalesScope(db, {
    tenantId: args.tenantId,
    siteId: args.siteId,
    primaryCustomerId,
    entries,
    headerDiscountAmount,
    allowEmptyTarget: true,
    loadRestaurantOrderTimes: true,
    nowIso: args.nowIso,
    businessDate: args.businessDate,
    timezone: args.timezone,
  });
}

export function quotePersistedDraftPromotions(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    siteId: string;
    saleId: string;
    customerId: string | null;
    nowIso: string;
    businessDate?: string;
    timezone?: string;
  }
) {
  const sale = db
    .select()
    .from(sales)
    .where(and(eq(sales.tenantId, args.tenantId), eq(sales.id, args.saleId)))
    .get();
  requireDraft(sale);
  const draftSite = resolveDraftSiteEvidence(db, args.tenantId, {
    saleId: sale.id,
    cashSessionId: sale.cashSessionId,
    tableId: sale.tableId,
  });
  const siteId = draftSite.siteId ?? args.siteId;
  if (siteId !== args.siteId) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'SALE_DRAFT_SITE_MISMATCH',
      message: 'Complete the draft at the site where its inventory was reserved',
      details: { expectedSiteId: siteId, actualSiteId: args.siteId },
    });
  }

  if (draftSite.restaurant) {
    const entries = loadRestaurantServiceScopeEntries(db, {
      tenantId: args.tenantId,
      serviceId: draftSite.restaurant.serviceId,
      targetSaleIds: new Set([sale.id]),
      customerIdOverrides: new Map([[sale.id, args.customerId]]),
    });
    return quotePersistedSalesScope(db, {
      tenantId: args.tenantId,
      siteId,
      primaryCustomerId: args.customerId,
      entries,
      headerDiscountAmount: sale.discountAmount,
      allowEmptyTarget: false,
      loadRestaurantOrderTimes: true,
      nowIso: args.nowIso,
      businessDate: args.businessDate,
      timezone: args.timezone,
    });
  }

  return quotePersistedSalesScope(db, {
    tenantId: args.tenantId,
    siteId,
    primaryCustomerId: args.customerId,
    entries: [
      {
        saleId: sale.id,
        settled: false,
        includeInOutput: true,
        customerId: args.customerId,
      },
    ],
    headerDiscountAmount: sale.discountAmount,
    allowEmptyTarget: false,
    loadRestaurantOrderTimes: false,
    nowIso: args.nowIso,
    businessDate: args.businessDate,
    timezone: args.timezone,
  });
}

async function quoteDraft(
  ctx: PromotionQuoteContext,
  input: Extract<PromotionQuoteInput, { mode: 'fromDraft' }>
) {
  const sale = await ctx.db
    .select()
    .from(sales)
    .where(and(eq(sales.tenantId, ctx.tenantId), eq(sales.id, input.saleId)))
    .get();
  requireDraft(sale);
  const customer = await resolveDraftCustomer(ctx.db, ctx.tenantId, sale, input.customerId);
  const businessClock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  return quotePersistedDraftPromotions(ctx.db, {
    tenantId: ctx.tenantId,
    siteId: ctx.siteId,
    saleId: sale.id,
    customerId: customer.customerId,
    nowIso: businessClock.nowIso,
    businessDate: businessClock.businessDate,
    timezone: businessClock.timezone,
  });
}

export async function quoteSalePromotions(ctx: PromotionQuoteContext, input: PromotionQuoteInput) {
  return input.mode === 'fresh' ? quoteFresh(ctx, input) : quoteDraft(ctx, input);
}
