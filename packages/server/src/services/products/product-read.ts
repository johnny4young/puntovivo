/**
 * Product catalog read/projection primitives.
 *
 * extracted verbatim from the former flat `trpc/routers/products.ts`
 * (1280 LOC) during the megafile decomposition. Holds the shared Drizzle
 * column projection (`productSelection`) and the relation-hydration reads used
 * by query/semantic adapters and product application use-cases. Import leaf:
 * depends only on the schema + drizzle, never on transport modules.
 *
 * @module services/products/product-read
 */
import { and, eq, inArray } from 'drizzle-orm';
import type { UnitDimension } from '@puntovivo/shared/units';

import {
  categories,
  locations,
  pharmacyProductProfiles,
  products,
  productXProvider,
  providers,
  unitXProduct,
  units,
  vatRates,
} from '../../db/schema.js';
import { productStockTotalSql } from '../inventory-balances/derive.js';
import type { DatabaseInstance } from '../../db/index.js';
import { getProductTaxComponents, legacyComponent } from '../tax-components.js';
import {
  getPharmacyProfileLockReasons,
  getPharmacyProfileTransitionState,
} from '../pharmacy/product-profile.js';

export const productSelection = {
  id: products.id,
  tenantId: products.tenantId,
  name: products.name,
  sku: products.sku,
  description: products.description,
  categoryId: products.categoryId,
  price: products.price,
  price2: products.price2,
  price3: products.price3,
  cost: products.cost,
  zeroCostConfirmed: products.zeroCostConfirmed,
  marginPercent1: products.marginPercent1,
  marginPercent2: products.marginPercent2,
  marginPercent3: products.marginPercent3,
  marginAmount1: products.marginAmount1,
  marginAmount2: products.marginAmount2,
  marginAmount3: products.marginAmount3,
  taxRate: products.taxRate,
  taxKind: products.taxKind,
  vatRateId: products.vatRateId,
  providerId: products.providerId,
  locationId: products.locationId,
  initialCost: products.initialCost,
  // Auditoría 2026-07 — `stock` is derived Σ(inventory_balances.on_hand);
  // there is no products.stock column any more.
  stock: productStockTotalSql,
  minStock: products.minStock,
  sellByFraction: products.sellByFraction,
  fractionStep: products.fractionStep,
  fractionMinimum: products.fractionMinimum,
  tracksStock: products.tracksStock,
  tracksLots: products.tracksLots,
  tracksSerials: products.tracksSerials,
  isReturnableContainer: products.isReturnableContainer,
  returnableDepositAmount: products.returnableDepositAmount,
  catalogType: products.catalogType,
  variantParentId: products.variantParentId,
  variantAxes: products.variantAxes,
  variantValues: products.variantValues,
  variantSignature: products.variantSignature,
  isActive: products.isActive,
  barcode: products.barcode,
  imageUrl: products.imageUrl,
  syncStatus: products.syncStatus,
  syncVersion: products.syncVersion,
  // optimistic-concurrency token surfaced so the edit form can
  // round-trip it on update.
  version: products.version,
  createdAt: products.createdAt,
  updatedAt: products.updatedAt,
  categoryName: categories.name,
  locationCode: locations.code,
  locationName: locations.name,
  providerName: providers.name,
  vatRateName: vatRates.name,
  pharmacy: {
    activeIngredient: pharmacyProductProfiles.activeIngredient,
    genericName: pharmacyProductProfiles.genericName,
    concentration: pharmacyProductProfiles.concentration,
    dosageForm: pharmacyProductProfiles.dosageForm,
    administrationRoute: pharmacyProductProfiles.administrationRoute,
    presentation: pharmacyProductProfiles.presentation,
    dosesPerPack: pharmacyProductProfiles.dosesPerPack,
    cumCode: pharmacyProductProfiles.cumCode,
    manufacturer: pharmacyProductProfiles.manufacturer,
    authorizationHolder: pharmacyProductProfiles.authorizationHolder,
    sanitaryRegistration: pharmacyProductProfiles.sanitaryRegistration,
    registrationExpiresAt: pharmacyProductProfiles.registrationExpiresAt,
    classification: pharmacyProductProfiles.classification,
    storageConditions: pharmacyProductProfiles.storageConditions,
    requiresColdChain: pharmacyProductProfiles.requiresColdChain,
  },
};

/**
 * Purchase-cost and margin columns exposed only to `admin` and `manager` roles.
 * Non-privileged callers (`cashier`, `viewer`) receive `null` for all eight fields.
 */
export interface ProductCostFields {
  cost: number | null;
  zeroCostConfirmed: boolean | null;
  initialCost: number | null;
  marginPercent1: number | null;
  marginPercent2: number | null;
  marginPercent3: number | null;
  marginAmount1: number | null;
  marginAmount2: number | null;
  marginAmount3: number | null;
}

/** Whether a tenant role may read purchase cost and margin figures on catalog rows. */
export function canViewProductCost(role: string | undefined): boolean {
  return role === 'admin' || role === 'manager';
}

/**
 * Redact catalog purchase-cost and margin fields to `null` when the caller lacks
 * cost-visibility privileges, preserving the shape for privileged roles.
 */
export function maskProductCostFields<T extends ProductCostFields>(
  product: T,
  role: string | undefined
): Omit<T, keyof ProductCostFields> & ProductCostFields {
  if (canViewProductCost(role)) {
    return product;
  }
  return {
    ...product,
    cost: null,
    zeroCostConfirmed: null,
    initialCost: null,
    marginPercent1: null,
    marginPercent2: null,
    marginPercent3: null,
    marginAmount1: null,
    marginAmount2: null,
    marginAmount3: null,
  };
}

/**
 * Denormalized unit-to-product assignment row as returned by the batch loader
 * (`getUnitAssignmentsByProductIds`) and the single-product hydration. Joins
 * `unitXProduct` with `units`, so `unitName` / `unitAbbreviation` are nullable
 * when the joined unit row is missing.
 */
export type ProductUnitAssignmentRecord = {
  id: string;
  productId: string;
  unitId: string;
  unitName: string | null;
  unitAbbreviation: string | null;
  unitDimension: UnitDimension | null;
  unitReferenceFactor: number | null;
  /** False when the unit has been deactivated; checkout refuses those. */
  unitIsActive: boolean | null;
  equivalence: number;
  price: number;
  price2: number;
  price3: number;
  isBase: boolean;
  barcode: string | null;
  createdAt: string;
  updatedAt: string;
};

export async function getProductWithRelations(
  db: DatabaseInstance,
  productId: string,
  tenantId: string
) {
  const product = await db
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
        eq(pharmacyProductProfiles.tenantId, tenantId)
      )
    )
    .where(and(eq(products.id, productId), eq(products.tenantId, tenantId)))
    .get();

  if (!product) {
    return null;
  }

  const unitAssignments = await db
    .select({
      id: unitXProduct.id,
      productId: unitXProduct.productId,
      unitId: unitXProduct.unitId,
      unitName: units.name,
      unitAbbreviation: units.abbreviation,
      unitDimension: units.dimension,
      unitReferenceFactor: units.referenceFactor,
      // Exposed so callers that build a sellable line can refuse a
      // deactivated unit here. The assignment list itself is NOT filtered:
      // the product editor has to keep showing a legacy assignment so an
      // operator can remove it.
      unitIsActive: units.isActive,
      equivalence: unitXProduct.equivalence,
      price: unitXProduct.price,
      price2: unitXProduct.price2,
      price3: unitXProduct.price3,
      isBase: unitXProduct.isBase,
      barcode: unitXProduct.barcode,
      createdAt: unitXProduct.createdAt,
      updatedAt: unitXProduct.updatedAt,
    })
    .from(unitXProduct)
    .innerJoin(units, eq(unitXProduct.unitId, units.id))
    .where(eq(unitXProduct.productId, productId))
    .all();

  const providerAssignments = await db
    .select({
      id: productXProvider.id,
      productId: productXProvider.productId,
      providerId: productXProvider.providerId,
      providerName: providers.name,
      createdAt: productXProvider.createdAt,
      updatedAt: productXProvider.updatedAt,
    })
    .from(productXProvider)
    .innerJoin(providers, eq(productXProvider.providerId, providers.id))
    .where(eq(productXProvider.productId, productId))
    .all();

  const taxComponents = (await getProductTaxComponents(db, tenantId, [productId])).get(
    productId
  ) ?? [
    legacyComponent({
      vatRateId: product.vatRateId,
      taxKind: product.taxKind,
      taxRate: product.taxRate,
    }),
  ];
  const pharmacyProfileLocks = product.pharmacy
    ? getPharmacyProfileLockReasons(
        product.stock,
        getPharmacyProfileTransitionState(db, {
          tenantId,
          productId,
          sanitaryRegistration: product.pharmacy.sanitaryRegistration,
        })
      )
    : [];

  return {
    ...product,
    unitAssignments,
    providerAssignments,
    taxComponents,
    pharmacyProfileLocks,
  };
}

export async function getUnitAssignmentsByProductIds(
  db: DatabaseInstance,
  productIds: string[]
): Promise<Map<string, ProductUnitAssignmentRecord[]>> {
  if (productIds.length === 0) {
    return new Map();
  }

  const assignments = await db
    .select({
      id: unitXProduct.id,
      productId: unitXProduct.productId,
      unitId: unitXProduct.unitId,
      unitName: units.name,
      unitAbbreviation: units.abbreviation,
      unitDimension: units.dimension,
      unitReferenceFactor: units.referenceFactor,
      // Exposed so callers that build a sellable line can refuse a
      // deactivated unit here. The assignment list itself is NOT filtered:
      // the product editor has to keep showing a legacy assignment so an
      // operator can remove it.
      unitIsActive: units.isActive,
      equivalence: unitXProduct.equivalence,
      price: unitXProduct.price,
      price2: unitXProduct.price2,
      price3: unitXProduct.price3,
      isBase: unitXProduct.isBase,
      barcode: unitXProduct.barcode,
      createdAt: unitXProduct.createdAt,
      updatedAt: unitXProduct.updatedAt,
    })
    .from(unitXProduct)
    .innerJoin(units, eq(unitXProduct.unitId, units.id))
    .where(inArray(unitXProduct.productId, productIds))
    .all();

  const assignmentsMap = new Map<string, typeof assignments>();
  for (const assignment of assignments) {
    const productAssignments = assignmentsMap.get(assignment.productId) ?? [];
    productAssignments.push(assignment);
    assignmentsMap.set(assignment.productId, productAssignments);
  }

  return assignmentsMap;
}
