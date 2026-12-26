/**
 * Products Zod Schemas
 *
 * Input/output validation schemas for products tRPC procedures
 *
 * @module trpc/schemas/products
 */

import { z } from 'zod';
import { paginationInput } from './common.js';
import { isUrlSchemeBlocked } from '../../lib/urlSafety.js';

/**
 * product image: refine-only (no `.url()`) so existing
 * relative paths and `data:image/...` values keep validating, while
 * dangerous schemes (javascript:, data:text/html, …) are rejected at
 * the schema boundary. Nullable/optional pass through untouched.
 */
const productImageUrl = z
  .string()
  .refine(value => !isUrlSchemeBlocked(value), {
    message: 'URL scheme not permitted',
  })
  .nullable()
  .optional();

export const productUnitAssignmentInput = z.object({
  unitId: z.string().min(1, 'Unit is required'),
  equivalence: z.number().positive('Equivalence must be greater than zero'),
  price: z.number().min(0, 'Unit price must be non-negative'),
  price2: z.number().min(0, 'Unit price 2 must be non-negative').default(0),
  price3: z.number().min(0, 'Unit price 3 must be non-negative').default(0),
  isBase: z.boolean().default(false),
  // Auditoría 2026-07 — optional per-packaging barcode (a case/pack GTIN).
  barcode: z.string().trim().min(1).max(64).nullable().optional(),
});

export const productProviderAssignmentInput = z.object({
  providerId: z.string().min(1, 'Provider is required'),
});

export const productTaxComponentInput = z
  .object({
    vatRateId: z.string().min(1, 'Tax rate is required'),
  })
  .strict();

const productTaxComponentsInput = z
  .array(productTaxComponentInput)
  .min(1, 'At least one tax component is required')
  .max(4, 'At most four tax components are allowed')
  .superRefine((components, ctx) => {
    const ids = components.map(component => component.vatRateId);
    if (new Set(ids).size !== ids.length) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'Tax components must be unique',
      });
    }
  });

const optionalPharmacyText = (max: number) =>
  z.string().trim().min(1).max(max).nullable().optional();

export const pharmacyProductProfileInput = z
  .object({
    activeIngredient: optionalPharmacyText(255),
    genericName: optionalPharmacyText(255),
    concentration: optionalPharmacyText(120),
    dosageForm: optionalPharmacyText(120),
    administrationRoute: optionalPharmacyText(120),
    presentation: optionalPharmacyText(255),
    dosesPerPack: z.number().int().positive().max(10_000).nullable().optional(),
    cumCode: optionalPharmacyText(80),
    manufacturer: optionalPharmacyText(255),
    authorizationHolder: optionalPharmacyText(255),
    sanitaryRegistration: optionalPharmacyText(160),
    registrationExpiresAt: z.iso.date().nullable().optional(),
    classification: z.enum(['otc', 'prescription', 'controlled']).default('otc'),
    storageConditions: optionalPharmacyText(500),
    requiresColdChain: z.boolean().default(false),
  })
  .strict();

function hasDuplicateProviderAssignments(
  providerAssignments: Array<z.infer<typeof productProviderAssignmentInput>> | undefined
) {
  if (!providerAssignments) {
    return false;
  }

  const providerIds = providerAssignments.map(assignment => assignment.providerId);
  return new Set(providerIds).size !== providerIds.length;
}

// NOTE: Fraction policy business rules (step alignment, minimum >= step, etc.)
// live in `services/fraction-policy.ts` as the single source of truth. The
// Zod layer intentionally enforces only shape (numbers, nullability, >= 0) so
// the two layers never drift. The router calls `resolveFractionPolicy` which
// throws a coded TRPCError for any rule violation.

// ============================================================================
// Input Schemas
// ============================================================================

export const listProductsInput = paginationInput.extend({
  // This compatibility path still uses bounded LIKE predicates when the
  // catalog page is not on the dedicated FTS endpoint. Keep untrusted search
  // text within the same operator-input ceiling as products.search.
  search: z.string().trim().max(120).optional(),
  categoryId: z.string().optional(),
  isActive: z.boolean().optional(),
  pharmacyOnly: z.boolean().optional(),
  // operational consumers keep the safe default and never receive
  // catalog-only matrix parents. The catalog page opts in explicitly.
  includeVariantParents: z.boolean().default(false),
  // Adds the on-hand balance of this site; `stock` stays the tenant-wide total.
  siteId: z.string().min(1).optional(),
  lowStock: z.boolean().optional(),
  // Catalog margin from price and cost; ignored for roles that cannot see cost.
  maxMarginPercent: z.number().min(0).max(100).optional(),
  // Unconfirmed zero-cost products; ignored for roles that cannot see cost.
  missingCost: z.boolean().optional(),
});

export const topSellingProductsInput = z.object({
  siteId: z.string().min(1),
  days: z.number().int().min(1).max(30).default(7),
  limit: z.number().int().min(1).max(20).default(10),
});

// The optional siteId on product reads adds `siteStock` for that site.
export const getProductInput = z.object({
  id: z.string().min(1, 'ID is required'),
  siteId: z.string().min(1).optional(),
});

export const createProductInput = z
  .object({
    name: z.string().min(1, 'Name is required').max(255),
    sku: z.string().min(1, 'SKU is required').max(100),
    description: z.string().nullable().optional(),
    categoryId: z.string().nullable().optional(),
    price: z.number().min(0, 'Price must be non-negative').default(0),
    price2: z.number().min(0, 'Price 2 must be non-negative').default(0),
    price3: z.number().min(0, 'Price 3 must be non-negative').default(0),
    cost: z.number().min(0, 'Cost must be non-negative').default(0),
    zeroCostConfirmed: z.boolean().default(false),
    marginPercent1: z.number().min(0).default(0),
    marginPercent2: z.number().min(0).default(0),
    marginPercent3: z.number().min(0).default(0),
    marginAmount1: z.number().min(0).default(0),
    marginAmount2: z.number().min(0).default(0),
    marginAmount3: z.number().min(0).default(0),
    taxRate: z.number().min(0).max(100).default(0),
    vatRateId: z.string().nullable().optional(),
    taxComponents: productTaxComponentsInput.optional(),
    providerId: z.string().nullable().optional(),
    locationId: z.string().nullable().optional(),
    initialCost: z.number().min(0, 'Initial cost must be non-negative').default(0),
    // stock accepts real numbers so ferreterías (2.5 m cable)
    // and supermarkets (0.75 kg produce) can track fractional quantities.
    stock: z.number().min(0).default(0),
    /** Site that receives the opening stock; omitted means the primary site. */
    siteId: z.string().min(1).optional(),
    minStock: z.number().min(0).default(0),
    sellByFraction: z.boolean().default(false),
    fractionStep: z
      .number()
      .positive('Fraction step must be greater than zero')
      .nullable()
      .optional(),
    fractionMinimum: z
      .number()
      .positive('Fraction minimum must be greater than zero')
      .nullable()
      .optional(),
    // false = service / non-inventory item (sold without any
    // stock validation or movement). Mutually exclusive with lot and
    // serial tracking, and with an opening stock quantity.
    tracksStock: z.boolean().default(true),
    tracksLots: z.boolean().default(false),
    tracksSerials: z.boolean().default(false),
    isReturnableContainer: z.boolean().default(false),
    returnableDepositAmount: z
      .number()
      .min(0, 'Returnable deposit must be non-negative')
      .default(0),
    isActive: z.boolean().default(true),
    barcode: z.string().nullable().optional(),
    imageUrl: productImageUrl,
    unitAssignments: z
      .array(productUnitAssignmentInput)
      .min(1, 'At least one unit assignment is required')
      .optional(),
    providerAssignments: z.array(productProviderAssignmentInput).max(100).optional(),
    /** Regulatory extension. Null removes it; omitted means ordinary retail product. */
    pharmacy: pharmacyProductProfileInput.nullable().optional(),
  })
  .superRefine((input, ctx) => {
    if (hasDuplicateProviderAssignments(input.providerAssignments)) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'Each provider can only be assigned once per product',
        path: ['providerAssignments'],
      });
    }
    if (!input.tracksStock && (input.tracksLots || input.tracksSerials)) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'A service item cannot track lots or serial numbers',
        path: ['tracksStock'],
      });
    }
    if (!input.tracksStock && input.stock > 0) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'A service item cannot carry an opening stock quantity',
        path: ['stock'],
      });
    }
  });

export const updateProductInput = z
  .object({
    id: z.string().min(1, 'ID is required'),
    // optimistic-concurrency token (see updateCustomerInput).
    version: z.number().int().nonnegative(),
    name: z.string().min(1).max(255).optional(),
    sku: z.string().min(1).max(100).optional(),
    description: z.string().nullable().optional(),
    categoryId: z.string().nullable().optional(),
    price: z.number().min(0).optional(),
    price2: z.number().min(0).optional(),
    price3: z.number().min(0).optional(),
    cost: z.number().min(0).optional(),
    zeroCostConfirmed: z.boolean().optional(),
    marginPercent1: z.number().min(0).optional(),
    marginPercent2: z.number().min(0).optional(),
    marginPercent3: z.number().min(0).optional(),
    marginAmount1: z.number().min(0).optional(),
    marginAmount2: z.number().min(0).optional(),
    marginAmount3: z.number().min(0).optional(),
    taxRate: z.number().min(0).max(100).optional(),
    vatRateId: z.string().nullable().optional(),
    taxComponents: productTaxComponentsInput.optional(),
    providerId: z.string().nullable().optional(),
    locationId: z.string().nullable().optional(),
    initialCost: z.number().min(0).optional(),
    // see createProductInput above.
    stock: z.number().min(0).optional(),
    minStock: z.number().min(0).optional(),
    sellByFraction: z.boolean().optional(),
    fractionStep: z
      .number()
      .positive('Fraction step must be greater than zero')
      .nullable()
      .optional(),
    fractionMinimum: z
      .number()
      .positive('Fraction minimum must be greater than zero')
      .nullable()
      .optional(),
    // see createProductInput; cross-field compatibility with the
    // stored row is enforced in the update use-case.
    tracksStock: z.boolean().optional(),
    tracksLots: z.boolean().optional(),
    tracksSerials: z.boolean().optional(),
    isReturnableContainer: z.boolean().optional(),
    returnableDepositAmount: z
      .number()
      .min(0, 'Returnable deposit must be non-negative')
      .optional(),
    isActive: z.boolean().optional(),
    barcode: z.string().nullable().optional(),
    imageUrl: productImageUrl,
    unitAssignments: z
      .array(productUnitAssignmentInput)
      .min(1, 'At least one unit assignment is required')
      .optional(),
    providerAssignments: z.array(productProviderAssignmentInput).max(100).optional(),
    /** Omitted preserves the profile, null removes it, object replaces it. */
    pharmacy: pharmacyProductProfileInput.nullable().optional(),
  })
  .superRefine((input, ctx) => {
    if (hasDuplicateProviderAssignments(input.providerAssignments)) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'Each provider can only be assigned once per product',
        path: ['providerAssignments'],
      });
    }
  });

export const deleteProductInput = z.object({
  id: z.string().min(1, 'ID is required'),
});

export const productVariantAxisInput = z.object({
  name: z.string().trim().min(1, 'Axis name is required').max(40),
  values: z
    .array(z.string().trim().min(1, 'Option value is required').max(40))
    .min(1, 'Each axis needs at least one option')
    .max(20),
});

export const createProductVariantMatrixInput = z
  .object({
    parentProductId: z.string().min(1, 'Parent product is required'),
    axes: z.array(productVariantAxisInput).min(1).max(3),
  })
  .superRefine((input, ctx) => {
    const axisNames = input.axes.map(axis => axis.name.toLocaleLowerCase());
    if (new Set(axisNames).size !== axisNames.length) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'Variant axis names must be unique',
        path: ['axes'],
      });
    }

    for (const [axisIndex, axis] of input.axes.entries()) {
      const values = axis.values.map(value => value.toLocaleLowerCase());
      if (new Set(values).size !== values.length) {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          message: 'Variant option values must be unique within an axis',
          path: ['axes', axisIndex, 'values'],
        });
      }
    }

    const combinationCount = input.axes.reduce((total, axis) => total * axis.values.length, 1);
    if (combinationCount > 100) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: 'A variant matrix can contain at most 100 combinations',
        path: ['axes'],
      });
    }
  });

export const getProductVariantMatrixInput = z.object({
  parentProductId: z.string().min(1, 'Parent product is required'),
});

export const getBundleComponentsInput = z.object({
  productId: z.string().min(1, 'Product ID is required'),
});

export const setBundleComponentsInput = z.object({
  productId: z.string().min(1, 'Product ID is required'),
  components: z
    .array(
      z.object({
        componentProductId: z.string().min(1, 'Component product is required'),
        quantity: z.number().positive('Component quantity must be greater than zero'),
      })
    )
    .max(50, 'A bundle can contain at most 50 components'),
});

export const searchProductsInput = z.object({
  q: z.string().trim().min(1, 'Search query is required').max(120),
  limit: z.number().int().min(1).max(50).default(20),
  categoryId: z.string().optional(),
  providerId: z.string().optional(),
  isActive: z.boolean().optional(),
  tracksStock: z.boolean().optional(),
  pharmacyOnly: z.boolean().optional(),
  siteId: z.string().min(1).optional(),
  /** Register only: attach the FEFO lot each result sells next at siteId. */
  includeNextLot: z.boolean().optional(),
});

// exact-match scanner lookup. Distinct from `searchProductsInput`
// because the scanner pipeline needs deterministic resolution (no
// substring false positives) plus GS1-aware decoding.
export const lookupByBarcodeInput = z.object({
  barcode: z.string().min(1).max(64),
  /**
   * `strict` (default) rejects known digit-only symbologies whose
   * checksum fails. Unknown symbologies still attempt verbatim exact
   * lookup so basic Code128 / short internal barcodes keep working.
   */
  parsePolicy: z.enum(['strict', 'permissive']).default('strict'),
  siteId: z.string().min(1).optional(),
});

export type ListProductsInput = z.infer<typeof listProductsInput>;
export type CreateProductInput = z.infer<typeof createProductInput>;
export type UpdateProductInput = z.infer<typeof updateProductInput>;
export type CreateProductVariantMatrixInput = z.infer<typeof createProductVariantMatrixInput>;
export type SearchProductsInput = z.infer<typeof searchProductsInput>;
export type LookupByBarcodeInput = z.infer<typeof lookupByBarcodeInput>;
export type PharmacyProductProfileInput = z.infer<typeof pharmacyProductProfileInput>;
