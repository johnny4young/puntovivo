/**
 * Product catalog mutation primitives and validators.
 *
 * extracted verbatim from the former flat `trpc/routers/products.ts`
 * (1280 LOC) during the megafile decomposition. Holds the unit / provider /
 * tax / location resolution + validation helpers shared by `create` and
 * `update`. Import leaf: depends only on the schema + drizzle + input-schema
 * types, never on the sibling procedure modules or `product-read`.
 *
 * @module services/products/mutation-helpers
 */
import { TRPCError } from '@trpc/server';
import { and, eq, inArray, ne } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import {
  categories,
  locations,
  products,
  productXProvider,
  providers,
  unitXProduct,
  units,
  vatRates,
  type TaxKind,
} from '../../db/schema.js';
import type { DatabaseInstance } from '../../db/index.js';
import { assertGs1CheckDigit } from './barcode-check-digit.js';
import { roundMoney } from '../../lib/money.js';
import type { CreateProductInput, UpdateProductInput } from '../../trpc/schemas/products.js';

/**
 * Provider-assignment array as accepted by the create/update inputs — the
 * non-null element shape of `CreateProductInput['providerAssignments']`.
 */
export type ProductProviderAssignmentInput = NonNullable<CreateProductInput['providerAssignments']>;

export function validateUnitAssignments(
  input:
    | NonNullable<CreateProductInput['unitAssignments']>
    | NonNullable<UpdateProductInput['unitAssignments']>,
  productBarcode?: string | null,
  // Already-stored codes are grandfathered so an unrelated edit never fails on them.
  previousBarcodes?: ReadonlySet<string>
) {
  const baseAssignments = input.filter(assignment => assignment.isBase);

  if (baseAssignments.length !== 1) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Exactly one product unit must be marked as base',
    });
  }

  // The `length !== 1` guard above asserts exactly one base assignment,
  // so `[0]` is guaranteed; `!` narrows for `noUncheckedIndexedAccess`.
  // reason: post-length-check invariant.
  if (baseAssignments[0]!.equivalence !== 1) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'The base unit must use an equivalence of 1',
    });
  }

  const unitIds = new Set<string>();
  for (const assignment of input) {
    if (unitIds.has(assignment.unitId)) {
      throw new TRPCError({
        code: 'CONFLICT',
        message: 'Each unit can only be assigned once per product',
      });
    }

    unitIds.add(assignment.unitId);
  }

  // A duplicate packaging barcode makes the scanner resolve an arbitrary row,
  // so reject it at write time instead of relying on the read tie-break.
  const assignedBarcodes = new Set<string>();
  for (const assignment of input) {
    const barcode = 'barcode' in assignment ? assignment.barcode?.trim() : undefined;
    if (!barcode) continue;
    if (!previousBarcodes?.has(barcode)) assertGs1CheckDigit(barcode);
    if (assignedBarcodes.has(barcode)) {
      throw new TRPCError({
        code: 'CONFLICT',
        message: 'Each packaging barcode must be unique within a product',
      });
    }
    // The product barcode wins the scan lookup, so a non-base presentation
    // sharing it would never resolve to its own unit. The base may reuse it.
    if (!assignment.isBase && productBarcode?.trim() === barcode) {
      throw new TRPCError({
        code: 'CONFLICT',
        message: 'A packaging barcode cannot equal the product barcode',
      });
    }
    assignedBarcodes.add(barcode);
  }
}

export async function resolveUnitAssignments(
  db: DatabaseInstance,
  tenantId: string,
  input:
    | NonNullable<CreateProductInput['unitAssignments']>
    | NonNullable<UpdateProductInput['unitAssignments']>,
  productBarcode?: string | null,
  previousBarcodes?: ReadonlySet<string>
) {
  validateUnitAssignments(input, productBarcode, previousBarcodes);

  const availableUnits = await db
    .select({
      id: units.id,
      tenantId: units.tenantId,
      isActive: units.isActive,
    })
    .from(units)
    .where(eq(units.tenantId, tenantId))
    .all();

  const unitMap = new Map(availableUnits.map(unit => [unit.id, unit]));
  for (const assignment of input) {
    const unit = unitMap.get(assignment.unitId);
    if (!unit || unit.isActive === false) {
      throw new TRPCError({
        code: 'BAD_REQUEST',
        message: 'One of the selected units was not found or is inactive',
      });
    }
  }

  // unit_x_product prices share the same two-decimal storage invariant as
  // product and sale prices. Normalize at the application boundary so a
  // valid non-negative API input cannot fall through as a raw SQLite CHECK
  // failure, and so Node/Electron persist the same half-away-from-zero value.
  return input.map(assignment => ({
    ...assignment,
    price: roundMoney(assignment.price),
    price2: roundMoney(assignment.price2),
    price3: roundMoney(assignment.price3),
  }));
}

export function getUniqueProviderIds(providerIds: string[]) {
  return [...new Set(providerIds)];
}

export async function resolveProviderAssignments(
  db: DatabaseInstance,
  tenantId: string,
  input: ProductProviderAssignmentInput
) {
  const providerIds = input.map(assignment => assignment.providerId);
  if (getUniqueProviderIds(providerIds).length !== providerIds.length) {
    throw new TRPCError({
      code: 'CONFLICT',
      message: 'Each provider can only be assigned once per product',
    });
  }

  const availableProviders = await db
    .select({
      id: providers.id,
      isActive: providers.isActive,
    })
    .from(providers)
    .where(eq(providers.tenantId, tenantId))
    .all();

  const providerMap = new Map(availableProviders.map(provider => [provider.id, provider]));
  for (const assignment of input) {
    const provider = providerMap.get(assignment.providerId);
    if (!provider || provider.isActive === false) {
      throw new TRPCError({
        code: 'BAD_REQUEST',
        message: 'One of the selected providers was not found or is inactive',
      });
    }
  }

  return input;
}

export async function getDefaultUnitAssignments(
  db: DatabaseInstance,
  tenantId: string,
  price: number
): Promise<NonNullable<CreateProductInput['unitAssignments']>> {
  const now = new Date().toISOString();
  const availableUnits = await db
    .select({
      id: units.id,
      abbreviation: units.abbreviation,
      isActive: units.isActive,
    })
    .from(units)
    .where(eq(units.tenantId, tenantId))
    .all();

  const defaultUnit =
    availableUnits.find(unit => unit.abbreviation === 'UND' && unit.isActive !== false) ??
    availableUnits.find(unit => unit.isActive !== false);

  if (!defaultUnit || defaultUnit.isActive === false) {
    const createdUnitId = nanoid();
    await db.insert(units).values({
      id: createdUnitId,
      tenantId,
      name: 'Unidad',
      abbreviation: 'UND',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });

    return [
      {
        unitId: createdUnitId,
        equivalence: 1,
        price,
        price2: 0,
        price3: 0,
        isBase: true,
      },
    ];
  }

  return [
    {
      unitId: defaultUnit.id,
      equivalence: 1,
      price,
      price2: 0,
      price3: 0,
      isBase: true,
    },
  ];
}

/** Normalize a product or packaging barcode: trim whitespace and collapse blank strings to null. */
export function normalizeBarcode(raw: string | null | undefined): string | null {
  const trimmed = raw?.trim();
  return trimmed && trimmed.length > 0 ? trimmed : null;
}

/**
 * Reject duplicate product or packaging barcodes within the same tenant before
 * SQLite's partial unique indexes fail with a raw constraint error, and also
 * block cross-table shadowing between products.barcode and unit_x_product.barcode.
 */
export function assertUniqueProductBarcodes(
  db: DatabaseInstance,
  tenantId: string,
  params: {
    excludeProductId?: string;
    productBarcode: string | null;
    unitAssignments: ReadonlyArray<{ barcode?: string | null | undefined }>;
  }
): void {
  const normalizedProductBarcode = normalizeBarcode(params.productBarcode);
  const packagingBarcodes = [
    ...new Set(
      params.unitAssignments
        .map(assignment => normalizeBarcode(assignment.barcode))
        .filter((code): code is string => code !== null)
    ),
  ];
  const allBarcodes = [
    ...new Set([
      ...(normalizedProductBarcode ? [normalizedProductBarcode] : []),
      ...packagingBarcodes,
    ]),
  ];
  if (allBarcodes.length === 0) return;

  const productConditions = [
    eq(products.tenantId, tenantId),
    inArray(products.barcode, allBarcodes),
  ];
  if (params.excludeProductId) {
    productConditions.push(ne(products.id, params.excludeProductId));
  }
  const productConflict = db
    .select({ id: products.id, barcode: products.barcode })
    .from(products)
    .where(and(...productConditions))
    .get();
  if (productConflict) {
    throw new TRPCError({
      code: 'CONFLICT',
      message:
        productConflict.barcode === normalizedProductBarcode
          ? 'A product with this barcode already exists'
          : 'A packaging barcode is already assigned to another product',
    });
  }

  const unitConditions = [
    eq(unitXProduct.tenantId, tenantId),
    inArray(unitXProduct.barcode, allBarcodes),
  ];
  if (params.excludeProductId) {
    unitConditions.push(ne(unitXProduct.productId, params.excludeProductId));
  }
  const packagingConflict = db
    .select({ productId: unitXProduct.productId, barcode: unitXProduct.barcode })
    .from(unitXProduct)
    .where(and(...unitConditions))
    .get();
  if (packagingConflict) {
    throw new TRPCError({
      code: 'CONFLICT',
      message:
        packagingConflict.barcode === normalizedProductBarcode
          ? 'A product barcode cannot duplicate an existing packaging barcode'
          : 'A packaging barcode is already assigned to another product',
    });
  }
}

export function replaceUnitAssignments(
  db: DatabaseInstance,
  tenantId: string,
  productId: string,
  unitAssignmentsInput:
    | NonNullable<CreateProductInput['unitAssignments']>
    | NonNullable<UpdateProductInput['unitAssignments']>,
  now: string,
  options?: { skipDelete?: boolean }
) {
  if (!options?.skipDelete) {
    db.delete(unitXProduct).where(eq(unitXProduct.productId, productId)).run();
  }

  for (const assignment of unitAssignmentsInput) {
    db.insert(unitXProduct)
      .values({
        id: nanoid(),
        tenantId,
        productId,
        unitId: assignment.unitId,
        equivalence: assignment.equivalence,
        price: assignment.price,
        price2: assignment.price2,
        price3: assignment.price3,
        isBase: assignment.isBase,
        // Per-packaging barcode; blank strings collapse to null so the partial unique index ignores unset codes.
        barcode: 'barcode' in assignment ? normalizeBarcode(assignment.barcode) : null,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  }
}

export async function getExistingUnitAssignments(db: DatabaseInstance, productId: string) {
  const existingAssignments = await db
    .select({
      unitId: unitXProduct.unitId,
      equivalence: unitXProduct.equivalence,
      price: unitXProduct.price,
      price2: unitXProduct.price2,
      price3: unitXProduct.price3,
      isBase: unitXProduct.isBase,
      barcode: unitXProduct.barcode,
    })
    .from(unitXProduct)
    .where(eq(unitXProduct.productId, productId))
    .all();

  return existingAssignments.map(assignment => ({
    ...assignment,
    isBase: assignment.isBase,
  }));
}

export async function getExistingProviderAssignments(db: DatabaseInstance, productId: string) {
  const existingAssignments = await db
    .select({
      providerId: productXProvider.providerId,
    })
    .from(productXProvider)
    .where(eq(productXProvider.productId, productId))
    .all();

  return existingAssignments.map(assignment => assignment.providerId);
}

export function replaceProviderAssignments(
  db: DatabaseInstance,
  productId: string,
  providerAssignmentsInput: ProductProviderAssignmentInput,
  now: string
) {
  db.delete(productXProvider).where(eq(productXProvider.productId, productId)).run();

  for (const assignment of providerAssignmentsInput) {
    db.insert(productXProvider)
      .values({
        id: nanoid(),
        productId,
        providerId: assignment.providerId,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  }
}

export function normalizeProviderState({
  providerId,
  providerAssignments,
  existingProviderIds = [],
}: {
  providerId: string | null | undefined;
  providerAssignments: ProductProviderAssignmentInput | undefined;
  existingProviderIds?: string[];
}) {
  if (providerAssignments === undefined && providerId === undefined) {
    return null;
  }

  if (providerAssignments !== undefined) {
    const submittedProviderIds = providerAssignments.map(assignment => assignment.providerId);
    const normalizedProviderIds = providerId
      ? [providerId, ...submittedProviderIds.filter(candidateId => candidateId !== providerId)]
      : submittedProviderIds;
    const uniqueProviderIds = getUniqueProviderIds(normalizedProviderIds);

    return {
      providerId: uniqueProviderIds[0] ?? null,
      providerAssignments: uniqueProviderIds.map(candidateId => ({ providerId: candidateId })),
    };
  }

  if (!providerId) {
    return {
      providerId: null,
      providerAssignments: [],
    };
  }

  const uniqueProviderIds = getUniqueProviderIds([
    providerId,
    ...existingProviderIds.filter(candidateId => candidateId !== providerId),
  ]);
  return {
    providerId: uniqueProviderIds[0] ?? null,
    providerAssignments: uniqueProviderIds.map(candidateId => ({ providerId: candidateId })),
  };
}

export async function resolveTaxRate(
  db: DatabaseInstance,
  tenantId: string,
  vatRateId: string | null | undefined,
  fallbackTaxRate: number | undefined,
  fallbackTaxKind?: TaxKind
) {
  if (!vatRateId) {
    // A manual rate has no catalog row to carry a kind. The caller picks
    // the fallback: creates default to IVA, an untouched manual product
    // keeps its stored kind, and updateProduct passes 'iva' when the
    // vat-rate link is explicitly cleared - so a stale INC kind can never
    // ride along with a fresh manual number.
    return {
      vatRateId: vatRateId ?? null,
      taxRate: fallbackTaxRate ?? 0,
      taxKind: fallbackTaxKind ?? ('iva' as TaxKind),
    };
  }

  const vatRate = await db
    .select({ id: vatRates.id, rate: vatRates.rate, kind: vatRates.kind })
    .from(vatRates)
    .where(and(eq(vatRates.id, vatRateId), eq(vatRates.tenantId, tenantId)))
    .get();

  if (!vatRate) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Selected VAT rate was not found',
    });
  }

  return {
    vatRateId: vatRate.id,
    taxRate: vatRate.rate,
    taxKind: vatRate.kind,
  };
}

/**
 * Resolve a category FK against the caller's own tenant.
 *
 * Mirrors `resolveLocationId`. Without it the id travels from client input
 * straight into `products.category_id`, so a caller could point one of their
 * own products at another tenant's category -- and because the product read
 * joins `categories` on id alone, that tenant's category name would then be
 * rendered back on every product list, detail, search, and stock screen.
 *
 * `categories` carries no `is_active` flag, so existence within the tenant is
 * the whole check.
 */
export async function resolveCategoryId(
  db: DatabaseInstance,
  tenantId: string,
  categoryId: string | null | undefined
) {
  if (!categoryId) {
    return null;
  }

  const category = await db
    .select({ id: categories.id })
    .from(categories)
    .where(and(eq(categories.id, categoryId), eq(categories.tenantId, tenantId)))
    .get();

  if (!category) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Selected category was not found',
    });
  }

  return category.id;
}

export async function resolveLocationId(
  db: DatabaseInstance,
  tenantId: string,
  locationId: string | null | undefined
) {
  if (!locationId) {
    return null;
  }

  const location = await db
    .select({
      id: locations.id,
      isActive: locations.isActive,
    })
    .from(locations)
    .where(and(eq(locations.id, locationId), eq(locations.tenantId, tenantId)))
    .get();

  if (!location || location.isActive === false) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Selected location was not found or is inactive',
    });
  }

  return location.id;
}
