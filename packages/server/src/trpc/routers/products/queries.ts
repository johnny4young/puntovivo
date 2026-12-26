/**
 * Products router read-side procedures (list, getById, search, barcode lookup).
 *
 * extracted verbatim from the former flat `trpc/routers/products.ts`
 * during the megafile decomposition. Exported as a procedure record that
 * `index.ts` spreads into the assembled `productsRouter` (paths unchanged).
 *
 * @module trpc/routers/products/queries
 */
import { TRPCError } from '@trpc/server';
import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, desc, eq, gte, isNotNull, isNull, ne, notExists, or, sql } from 'drizzle-orm';
import type { AnySQLiteColumn } from 'drizzle-orm/sqlite-core';

import { tenantProcedure } from '../../middleware/tenant.js';
import { ensureTenantSite } from '../../middleware/tenantSite.js';
import {
  categories,
  inventoryBalances,
  locations,
  pharmacyProductProfiles,
  productBundleComponents,
  products,
  providers,
  unitXProduct,
  vatRates,
  cashSessions,
  saleItems,
  sales,
} from '../../../db/schema.js';
import {
  listProductsInput,
  getProductInput,
  getProductVariantMatrixInput,
  getBundleComponentsInput,
  searchProductsInput,
  lookupByBarcodeInput,
  topSellingProductsInput,
} from '../../schemas/products.js';
import { getBundleComponents } from '../../../services/product-bundles.js';
import { resolveSiteGs1ParseOptions } from '../../../services/peripherals/barcode/config.js';
import { parseScan } from '../../../services/peripherals/barcode/parser.js';
import { assertSaleQuantityAllowed } from '../../../services/fraction-policy.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import {
  canViewProductCost,
  getProductWithRelations,
  getUnitAssignmentsByProductIds,
  maskProductCostFields,
  productSelection,
} from '../../../services/products/product-read.js';
import { hasPharmacyProductProfiles } from '../../../services/pharmacy/operational-state.js';
import { findExactProductMatches } from '../../../services/products/exact-search.js';
import { findFtsProductMatches } from '../../../services/products/fts-search.js';
import { hydrateSearchProducts } from '../../../services/products/search-hydration.js';
import { resolveNextLotHints } from '../../../services/inventory-lots/next-lot.js';
import { SALES_ROLES } from '@puntovivo/shared/roles';
import {
  productStockTotalSql,
  withSiteStock,
} from '../../../services/inventory-balances/derive.js';
import { withSiteStockBreakdown } from '../../../services/inventory-balances/site-stock.js';

const isSalesRole = (role: string | undefined) =>
  (SALES_ROLES as readonly string[]).includes(role ?? '');

function literalContains(column: AnySQLiteColumn, value: string) {
  // The compatibility fallback is a literal substring search, not an SQL
  // pattern language. Escaping %, _ and the escape marker prevents a
  // punctuation-only query from degenerating into an unbounded match-all.
  const escaped = value.replaceAll('!', '!!').replaceAll('%', '!%').replaceAll('_', '!_');
  return sql`${column} LIKE ${`%${escaped}%`} ESCAPE '!'`;
}

export const productQueryProcedures = {
  /**
   * List products for the current tenant with pagination and filtering
   */
  list: tenantProcedure.input(listProductsInput).query(async ({ ctx, input }) => {
    const {
      page,
      perPage,
      search,
      categoryId,
      isActive,
      includeVariantParents,
      pharmacyOnly,
      siteId,
      lowStock,
      maxMarginPercent,
      missingCost,
    } = input;
    const offset = (page - 1) * perPage;
    if (siteId) {
      await ensureTenantSite(ctx.db, ctx.tenantId, siteId);
    }
    const siteStock = siteId
      ? sql<number>`coalesce((select ${inventoryBalances.onHand} from ${inventoryBalances}
          where ${inventoryBalances.tenantId} = ${ctx.tenantId}
            and ${inventoryBalances.siteId} = ${siteId}
            and ${inventoryBalances.productId} = ${products.id}), 0)`
      : sql<number | null>`null`;
    // Regulated metadata can only match a tenant that owns pharmacy profiles.
    // Everyone else skips the per-row join probe and four extra LIKE scans,
    // with identical results.
    const searchesPharmacyMetadata =
      Boolean(search) && hasPharmacyProductProfiles(ctx.db, ctx.tenantId);
    const pharmacyProfileJoin = and(
      eq(pharmacyProductProfiles.productId, products.id),
      eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
    );

    const conditions = [eq(products.tenantId, ctx.tenantId)];
    if (!includeVariantParents) {
      conditions.push(ne(products.catalogType, 'variant_parent'));
    }
    if (search) {
      conditions.push(
        or(
          literalContains(products.name, search),
          literalContains(products.sku, search),
          ...(searchesPharmacyMetadata
            ? [
                literalContains(pharmacyProductProfiles.activeIngredient, search),
                literalContains(pharmacyProductProfiles.genericName, search),
                literalContains(pharmacyProductProfiles.sanitaryRegistration, search),
                literalContains(pharmacyProductProfiles.manufacturer, search),
              ]
            : [])
        )!
      );
    }
    if (categoryId !== undefined) {
      conditions.push(eq(products.categoryId, categoryId));
    }
    if (isActive !== undefined) {
      conditions.push(eq(products.isActive, isActive));
    }
    if (pharmacyOnly) {
      conditions.push(isNotNull(pharmacyProductProfiles.productId));
    }
    if (lowStock) {
      conditions.push(
        eq(products.tracksStock, true),
        sql`${productStockTotalSql} <= ${products.minStock}`
      );
    }
    if (maxMarginPercent !== undefined && canViewProductCost(ctx.user?.role)) {
      conditions.push(
        sql`${products.price} > 0 and (${products.price} - ${products.cost}) * 100.0 / ${products.price} < ${maxMarginPercent}`
      );
    }
    if (missingCost === true && canViewProductCost(ctx.user?.role)) {
      conditions.push(
        eq(products.cost, 0),
        eq(products.zeroCostConfirmed, false),
        ne(products.catalogType, 'variant_parent'),
        notExists(
          ctx.db
            .select({ id: productBundleComponents.id })
            .from(productBundleComponents)
            .where(
              and(
                eq(productBundleComponents.tenantId, ctx.tenantId),
                eq(productBundleComponents.bundleProductId, products.id)
              )
            )
        )
      );
    }

    const where = and(...conditions);
    const countsThroughPharmacyProfile = pharmacyOnly === true || searchesPharmacyMetadata;

    const [items, countResult] = await Promise.all([
      ctx.db
        .select({ ...productSelection, siteStock })
        .from(products)
        .leftJoin(categories, eq(products.categoryId, categories.id))
        .leftJoin(locations, eq(products.locationId, locations.id))
        .leftJoin(providers, eq(products.providerId, providers.id))
        .leftJoin(vatRates, eq(products.vatRateId, vatRates.id))
        // The page projection carries the profile fields, so this join stays;
        // it probes only rows that already passed the product filters.
        .leftJoin(pharmacyProductProfiles, pharmacyProfileJoin)
        .where(where)
        // Stable page boundaries in the existing insertion order; without an
        // ORDER BY, SQLite may return a row on two pages or on none.
        .orderBy(sql`${products}.rowid`)
        .limit(perPage)
        .offset(offset)
        .all(),
      // The count reads no profile column unless a predicate needs one.
      countsThroughPharmacyProfile
        ? ctx.db
            .select({ count: sql<number>`count(*)` })
            .from(products)
            .leftJoin(pharmacyProductProfiles, pharmacyProfileJoin)
            .where(where)
            .get()
        : ctx.db
            .select({ count: sql<number>`count(*)` })
            .from(products)
            .where(where)
            .get(),
    ]);

    const totalItems = countResult?.count ?? 0;

    return {
      items: items.map(item => maskProductCostFields(item, ctx.user?.role)),
      page,
      perPage,
      totalItems,
      totalPages: Math.ceil(totalItems / perPage),
    };
  }),

  /** Products this site sold most lately, priced for a one-touch key. */
  topSelling: tenantProcedure.input(topSellingProductsInput).query(async ({ ctx, input }) => {
    await ensureTenantSite(ctx.db, ctx.tenantId, input.siteId);
    const since = new Date(Date.now() - input.days * 24 * 60 * 60 * 1000).toISOString();
    const quantity = sql<number>`sum(${saleItems.quantity} * coalesce(${saleItems.unitEquivalence}, 1))`;
    return ctx.db
      .select({
        productId: products.id,
        name: products.name,
        sku: products.sku,
        price: products.price,
        categoryId: products.categoryId,
        quantity,
      })
      .from(saleItems)
      .innerJoin(sales, eq(saleItems.saleId, sales.id))
      .innerJoin(cashSessions, eq(sales.cashSessionId, cashSessions.id))
      .innerJoin(
        products,
        and(eq(saleItems.productId, products.id), eq(products.tenantId, ctx.tenantId))
      )
      .where(
        and(
          eq(sales.tenantId, ctx.tenantId),
          eq(cashSessions.tenantId, ctx.tenantId),
          eq(cashSessions.siteId, input.siteId),
          eq(sales.status, 'completed'),
          // A refunded ticket is not demand. Partial refunds still count.
          or(isNull(sales.returnState), ne(sales.returnState, 'refunded')),
          gte(sales.createdAt, since),
          eq(products.isActive, true)
        )
      )
      .groupBy(products.id)
      .having(sql`${quantity} >= 1`)
      .orderBy(desc(quantity))
      .limit(input.limit)
      .all();
  }),

  /**
   * Active sellable products per category, so a catalog page can label its
   * filters without downloading every product.
   */
  categoryCounts: tenantProcedure.query(({ ctx }) => {
    const rows = ctx.db
      .select({ categoryId: products.categoryId, count: sql<number>`count(*)` })
      .from(products)
      .where(
        and(
          eq(products.tenantId, ctx.tenantId),
          eq(products.isActive, true),
          ne(products.catalogType, 'variant_parent')
        )
      )
      .groupBy(products.categoryId)
      .all();

    return {
      total: rows.reduce((sum, row) => sum + row.count, 0),
      categories: rows.flatMap(row =>
        row.categoryId ? [{ categoryId: row.categoryId, count: row.count }] : []
      ),
    };
  }),

  /**
   * Get a single product by ID
   */
  getById: tenantProcedure.input(getProductInput).query(async ({ ctx, input }) => {
    if (input.siteId) {
      await ensureTenantSite(ctx.db, ctx.tenantId, input.siteId);
    }
    const product = await getProductWithRelations(ctx.db, input.id, ctx.tenantId);

    if (!product) {
      throw new TRPCError({ code: 'NOT_FOUND', message: 'Product not found' });
    }

    return maskProductCostFields(
      withSiteStock(ctx.db, ctx.tenantId, input.siteId, [product])[0]!,
      ctx.user?.role
    );
  }),

  /** Read a catalog-only parent and its tenant-scoped sellable children. */
  getVariantMatrix: tenantProcedure
    .input(getProductVariantMatrixInput)
    .query(async ({ ctx, input }) => {
      const parent = await getProductWithRelations(ctx.db, input.parentProductId, ctx.tenantId);
      if (!parent || parent.catalogType !== 'variant_parent') {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Variant matrix was not found' });
      }

      const variants = await ctx.db
        .select(productSelection)
        .from(products)
        .leftJoin(categories, eq(products.categoryId, categories.id))
        .leftJoin(locations, eq(products.locationId, locations.id))
        .leftJoin(providers, eq(products.providerId, providers.id))
        .leftJoin(vatRates, eq(products.vatRateId, vatRates.id))
        .leftJoin(
          pharmacyProductProfiles,
          and(
            eq(pharmacyProductProfiles.productId, products.id),
            eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
          )
        )
        .where(
          and(
            eq(products.tenantId, ctx.tenantId),
            eq(products.variantParentId, input.parentProductId),
            eq(products.catalogType, 'variant')
          )
        )
        .all();

      const axes = parent.variantAxes ?? [];
      variants.sort((left, right) => {
        for (const axis of axes) {
          const leftIndex = axis.values.indexOf(left.variantValues?.[axis.name] ?? '');
          const rightIndex = axis.values.indexOf(right.variantValues?.[axis.name] ?? '');
          if (leftIndex !== rightIndex) return leftIndex - rightIndex;
        }
        return left.sku.localeCompare(right.sku);
      });

      return {
        parent: maskProductCostFields(parent, ctx.user?.role),
        axes,
        variants: variants.map(variant => maskProductCostFields(variant, ctx.user?.role)),
      };
    }),

  /** Read the physical stock components attached to a combo/kit product. */
  getBundleComponents: tenantProcedure.input(getBundleComponentsInput).query(({ ctx, input }) => {
    const components = getBundleComponents(ctx.db, ctx.tenantId, input.productId);
    if (canViewProductCost(ctx.user?.role)) return components;
    return components.map(component => ({
      ...component,
      unitCost: null as number | null,
      zeroCostConfirmed: null as boolean | null,
    }));
  }),

  /**
   * Search products by name, SKU or barcode
   */
  search: tenantProcedure.input(searchProductsInput).query(async ({ ctx, input }) => {
    if (input.siteId) {
      await ensureTenantSite(ctx.db, ctx.tenantId, input.siteId);
    }
    const productConditions = [
      eq(products.tenantId, ctx.tenantId),
      ne(products.catalogType, 'variant_parent'),
    ];
    if (input.categoryId) {
      productConditions.push(eq(products.categoryId, input.categoryId));
    }
    if (input.providerId) {
      productConditions.push(eq(products.providerId, input.providerId));
    }
    if (input.isActive !== undefined) {
      productConditions.push(eq(products.isActive, input.isActive));
    }
    if (input.tracksStock !== undefined) {
      productConditions.push(eq(products.tracksStock, input.tracksStock));
    }

    const searchFilters = {
      ...(input.categoryId ? { categoryId: input.categoryId } : {}),
      ...(input.providerId ? { providerId: input.providerId } : {}),
      ...(input.isActive !== undefined ? { isActive: input.isActive } : {}),
      ...(input.tracksStock !== undefined ? { tracksStock: input.tracksStock } : {}),
      ...(input.pharmacyOnly !== undefined ? { pharmacyOnly: input.pharmacyOnly } : {}),
    };
    const hydrateRankedProducts = async (matches: ReadonlyArray<{ productId: string }>) => {
      const rows = hydrateSearchProducts(
        ctx.db,
        ctx.tenantId,
        matches.map(match => match.productId),
        searchFilters
      );
      const byId = new Map(rows.map(item => [item.id, item]));
      return matches.flatMap(match => {
        const item = byId.get(match.productId);
        return item ? [item] : [];
      });
    };

    // Exact codes keep deterministic operator priority. Natural-language text
    // then uses bounded FTS5/BM25 candidates; LIKE remains a compatibility
    // fallback only for punctuation-only or within-token substring queries.
    const exactMatches = await findExactProductMatches(
      ctx.db,
      ctx.tenantId,
      input.q,
      searchFilters,
      input.limit
    );

    let items;
    if (exactMatches.length > 0) {
      items = await hydrateRankedProducts(exactMatches);
    } else {
      const ftsMatches = findFtsProductMatches(
        ctx.db,
        ctx.tenantId,
        input.q,
        searchFilters,
        input.limit
      );
      if (ftsMatches.length > 0) {
        items = await hydrateRankedProducts(ftsMatches);
      } else {
        // The literal lane exists only for punctuation and within-token
        // compatibility. Keep its scans narrow instead of evaluating every
        // catalog and pharmacy column for all rows. Generic search gives the
        // core catalog lane priority; pharmacy-scoped search gives the
        // regulated metadata lane priority. The alternate lane is consulted
        // only when the preferred lane has no match, and a generic search
        // skips the metadata lane entirely for a tenant without profiles: it
        // could match nothing and would cost a second full catalog scan.
        const catalogLiteralMatch = or(
          literalContains(products.name, input.q),
          literalContains(products.sku, input.q),
          literalContains(products.barcode, input.q)
        )!;
        const pharmacyLiteralMatch = or(
          literalContains(pharmacyProductProfiles.activeIngredient, input.q),
          literalContains(pharmacyProductProfiles.genericName, input.q),
          literalContains(pharmacyProductProfiles.sanitaryRegistration, input.q),
          literalContains(pharmacyProductProfiles.manufacturer, input.q)
        )!;
        const findCatalogLiteralMatches = () =>
          input.pharmacyOnly
            ? ctx.db
                .select({ productId: products.id })
                .from(products)
                .innerJoin(
                  pharmacyProductProfiles,
                  and(
                    eq(pharmacyProductProfiles.productId, products.id),
                    eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
                  )
                )
                .where(and(...productConditions, catalogLiteralMatch))
                .limit(input.limit)
                .all()
            : ctx.db
                .select({ productId: products.id })
                .from(products)
                .where(and(...productConditions, catalogLiteralMatch))
                .limit(input.limit)
                .all();
        const findPharmacyLiteralMatches = () =>
          ctx.db
            .select({ productId: products.id })
            .from(products)
            .innerJoin(
              pharmacyProductProfiles,
              and(
                eq(pharmacyProductProfiles.productId, products.id),
                eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
              )
            )
            .where(and(...productConditions, pharmacyLiteralMatch))
            .limit(input.limit)
            .all();

        const preferredMatches = input.pharmacyOnly
          ? await findPharmacyLiteralMatches()
          : await findCatalogLiteralMatches();
        const fallbackMatches =
          preferredMatches.length > 0
            ? preferredMatches
            : input.pharmacyOnly
              ? await findCatalogLiteralMatches()
              : hasPharmacyProductProfiles(ctx.db, ctx.tenantId)
                ? await findPharmacyLiteralMatches()
                : [];
        items = await hydrateRankedProducts(fallbackMatches);
      }
    }

    const assignmentsMap = await getUnitAssignmentsByProductIds(
      ctx.db,
      items.map(item => item.id)
    );
    // Only the register asks for the lot it sells next, for one site and a selling role.
    const nextLots =
      input.includeNextLot && input.siteId && isSalesRole(ctx.user?.role)
        ? await resolveNextLotHints(ctx.db, {
            tenantId: ctx.tenantId,
            siteId: input.siteId,
            productIds: items.filter(item => item.tracksLots).map(item => item.id),
          })
        : null;

    // Other sites' stock stays with the roles that can already see it while selling.
    const stockedItems = isSalesRole(ctx.user?.role)
      ? withSiteStockBreakdown(ctx.db, ctx.tenantId, input.siteId, items)
      : withSiteStock(ctx.db, ctx.tenantId, input.siteId, items).map(item => ({
          ...item,
          otherSites: null,
        }));

    return {
      items: stockedItems.map(item => {
        const unitAssignments = assignmentsMap.get(item.id) ?? [];
        const baseUnit =
          unitAssignments.find(assignment => assignment.isBase) ?? unitAssignments[0];

        return maskProductCostFields(
          {
            ...item,
            unitAssignments: unitAssignments.map(assignment => ({
              ...assignment,
              isBase: assignment.isBase ?? false,
            })),
            baseUnitId: baseUnit?.unitId ?? null,
            baseUnitName: baseUnit?.unitName ?? null,
            baseUnitAbbreviation: baseUnit?.unitAbbreviation ?? null,
            baseUnitPrice: baseUnit?.price ?? item.price,
            nextLot: nextLots?.get(item.id) ?? null,
          },
          ctx.user?.role
        );
      }),
    };
  }),

  // ==========================================================================
  // exact-match scanner lookup
  // --------------------------------------------------------------------------
  // The renderer's `useBarcodeWedgeListener` accumulates raw HID
  // keystrokes; on emit it calls this procedure with the raw code.
  // We parse server-side (`parseScan`) to validate checksum and decode
  // GS1 prefix-2x weight/price labels, then look up the product by
  // exact barcode match. Available to any tenant-authenticated user
  // (cashiers must be able to scan); tenant-scoped via the explicit
  // `eq(products.tenantId, ctx.tenantId)` filter.
  //
  // Returns null when the scan does not resolve so the SalesPage can
  // surface a translated "not found" toast without an error envelope.
  // ==========================================================================

  /**
   * Exact-match barcode lookup with GS1 weight/price awareness.
   *
   * Strict mode rejects checksum failures for known digit-only
   * symbologies. Unknown symbologies fall through to exact lookup
   * so basic Code128 / internal SKU labels still resolve.
   */
  lookupByBarcode: tenantProcedure.input(lookupByBarcodeInput).query(async ({ ctx, input }) => {
    if (input.siteId) {
      await ensureTenantSite(ctx.db, ctx.tenantId, input.siteId);
    }
    const normalizedBarcode = input.barcode.trim();
    const scannerOptions = /^2\d{12}$/.test(normalizedBarcode)
      ? await resolveSiteGs1ParseOptions({
          db: ctx.db,
          tenantId: ctx.tenantId,
          siteId: input.siteId ?? ctx.siteId,
        })
      : undefined;
    const parsed = parseScan(input.barcode, scannerOptions);

    // Strict policy: checksum failure on a known digit-only
    // symbology is a hard reject. `kind: unknown` still falls
    // through to exact-match lookup so basic Code128 / short
    // internal barcodes work without forcing the scanner pipeline
    // into fully permissive mode.
    const failedKnownChecksum =
      !parsed.checksumValid &&
      /^\d+$/.test(parsed.code) &&
      (parsed.code.length === 8 || parsed.code.length === 12 || parsed.code.length === 13);
    if (input.parsePolicy === 'strict' && failedKnownChecksum) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'GS1_CHECK_DIGIT_INVALID',
        message: 'The scanned code failed its check digit; scan it again',
      });
    }

    // GS1 layouts carry the SKU in the first 5 digits after the role
    // prefix; non-GS1 codes look up the verbatim string.
    const lookupCode = parsed.lookupCode;

    let item = await ctx.db
      .select(productSelection)
      .from(products)
      .leftJoin(categories, eq(products.categoryId, categories.id))
      .leftJoin(locations, eq(products.locationId, locations.id))
      .leftJoin(providers, eq(products.providerId, providers.id))
      .leftJoin(vatRates, eq(products.vatRateId, vatRates.id))
      .leftJoin(
        pharmacyProductProfiles,
        and(
          eq(pharmacyProductProfiles.productId, products.id),
          eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
        )
      )
      .where(
        and(
          eq(products.tenantId, ctx.tenantId),
          eq(products.isActive, true),
          ne(products.catalogType, 'variant_parent'),
          eq(products.barcode, lookupCode)
        )
      )
      .get();

    // Auditoría 2026-07 — packaging-level fallback. When no product carries
    // this code as its base barcode, try a per-packaging barcode on
    // `unit_x_product` (a scanned case/pack). A hit resolves the owning
    // product AND the specific unit, so the renderer selects that unit and
    // the cart line multiplies by its `equivalence`.
    let resolvedUnitId: string | null = null;
    if (!item && parsed.kind !== 'gs1-weight' && parsed.kind !== 'gs1-price') {
      const packaging = await ctx.db
        .select({ productId: unitXProduct.productId, unitId: unitXProduct.unitId })
        .from(unitXProduct)
        .innerJoin(products, eq(unitXProduct.productId, products.id))
        .where(
          and(
            eq(products.tenantId, ctx.tenantId),
            eq(products.isActive, true),
            ne(products.catalogType, 'variant_parent'),
            eq(unitXProduct.barcode, lookupCode)
          )
        )
        // Deterministic tie-break when legacy data holds duplicate codes: the
        // base presentation wins, then the lowest unit id, then product id.
        .orderBy(desc(unitXProduct.isBase), unitXProduct.unitId, unitXProduct.productId)
        .get();

      if (packaging) {
        resolvedUnitId = packaging.unitId;
        item = await ctx.db
          .select(productSelection)
          .from(products)
          .leftJoin(categories, eq(products.categoryId, categories.id))
          .leftJoin(locations, eq(products.locationId, locations.id))
          .leftJoin(providers, eq(products.providerId, providers.id))
          .leftJoin(vatRates, eq(products.vatRateId, vatRates.id))
          .leftJoin(
            pharmacyProductProfiles,
            and(
              eq(pharmacyProductProfiles.productId, products.id),
              eq(pharmacyProductProfiles.tenantId, ctx.tenantId)
            )
          )
          .where(and(eq(products.tenantId, ctx.tenantId), eq(products.id, packaging.productId)))
          .get();
      }
    }

    if (!item) {
      return null;
    }

    if (parsed.kind === 'gs1-price' && item.sellByFraction) {
      // This layout carries one package-price payload but no stock quantity.
      // Treating it as a per-kilogram unit price would undercharge the line
      // and leave inventory without a defensible decrement.
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'GS1_PRICE_FRACTIONAL_PRODUCT_UNSUPPORTED',
        message: 'Price-encoded labels require a whole-package product',
        details: { product: item.name },
      });
    }

    const assignmentsMap = await getUnitAssignmentsByProductIds(ctx.db, [item.id]);
    const unitAssignments = assignmentsMap.get(item.id) ?? [];
    // The display fields below tolerate a legacy product with no explicit base
    // by falling back to its first assignment. Converting a scale payload must
    // NOT: a non-base assignment carries an equivalence that checkout applies
    // again, so a 10x KG assignment would be counted twice and over-decrement
    // stock by an order of magnitude. Conversion therefore reads a separate
    // binding that only ever holds an explicitly marked base.
    const baseUnit = unitAssignments.find(a => a.isBase) ?? unitAssignments[0];
    const explicitBaseUnit = unitAssignments.find(a => a.isBase) ?? null;
    let suggestedQuantity: number | null = null;
    if (parsed.kind === 'gs1-weight' && parsed.weightKg !== undefined) {
      if (
        explicitBaseUnit?.unitDimension !== 'mass' ||
        // A deactivated unit still resolves here, but resolveSaleItems refuses
        // it at checkout. Without this the scan happily adds a weighted line
        // that can never be sold, and the cashier only finds out at payment.
        explicitBaseUnit.unitIsActive === false ||
        explicitBaseUnit.unitReferenceFactor === null ||
        !Number.isFinite(explicitBaseUnit.unitReferenceFactor) ||
        explicitBaseUnit.unitReferenceFactor <= 0
      ) {
        // A scale payload is kilograms. Applying it directly to metres,
        // pieces, or an unclassified legacy unit corrupts both the charged
        // quantity and the stock decrement. New GS1 support therefore fails
        // closed until the product has an explicit physical mass unit.
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'GS1_WEIGHT_UNIT_UNSUPPORTED',
          message: 'Weight-encoded labels require a base mass unit',
          details: { product: item.name },
        });
      }

      // Unit reference factors use grams as the canonical mass unit. Convert
      // the scale's kilograms into the product's actual base unit before
      // applying its minimum/step policy (for example 1.234 kg = 1234 g).
      suggestedQuantity = roundQuantity(
        (parsed.weightKg * 1000) / explicitBaseUnit.unitReferenceFactor,
        12
      );
      // Do not put a quantity in the cart that checkout is guaranteed to
      // reject. This preserves the translated whole/minimum/step error code.
      assertSaleQuantityAllowed(suggestedQuantity, item);
    }
    // The scanned unit for a packaging hit; base-barcode hits leave this null
    // so the renderer keeps its base-unit default.
    const resolvedUnit = resolvedUnitId
      ? (unitAssignments.find(a => a.unitId === resolvedUnitId) ?? null)
      : null;

    const product = maskProductCostFields(
      {
        ...withSiteStock(ctx.db, ctx.tenantId, input.siteId, [item])[0]!,
        unitAssignments: unitAssignments.map(a => ({
          ...a,
          isBase: a.isBase ?? false,
        })),
        baseUnitId: baseUnit?.unitId ?? null,
        baseUnitName: baseUnit?.unitName ?? null,
        baseUnitAbbreviation: baseUnit?.unitAbbreviation ?? null,
        baseUnitPrice: baseUnit?.price ?? item.price,
      },
      ctx.user?.role
    );

    return {
      product,
      parsed,
      // The packaging unit the scan resolved to, or null for a base-unit
      // barcode. When set, the renderer selects this unit (price +
      // equivalence come from its assignment).
      resolvedUnitId,
      resolvedUnitPrice: resolvedUnit?.price ?? null,
      // GS1 weight/price overrides for the cart line. Renderer uses
      // these verbatim when present; otherwise it falls back to
      // `quantity = 1` and the product's base unit price.
      suggestedQuantity,
      suggestedPrice: parsed.priceMajor ?? null,
    };
  }),
};
