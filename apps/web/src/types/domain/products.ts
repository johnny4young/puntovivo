// product / category domain shapes ( slice 28).

import type { UnitDimension } from '@puntovivo/shared/units';
import type { SyncStatus } from '../ui';

// Domain Models

// explicit `| undefined` on optional fields.
export interface Product {
  id: string;
  tenantId: string;
  name: string;
  sku: string;
  description?: string | null | undefined;
  categoryId?: string | null | undefined;
  price: number;
  price2: number;
  price3: number;
  /** Redacted to `null` by the server for roles without cost visibility. */
  cost: number | null;
  zeroCostConfirmed?: boolean | null | undefined;
  marginPercent1: number | null;
  marginPercent2: number | null;
  marginPercent3: number | null;
  marginAmount1: number | null;
  marginAmount2: number | null;
  marginAmount3: number | null;
  taxRate: number;
  // 'inc' = consumption tax line (denormalized from the vat rate).
  // Optional: rows cached before the column shipped lack it; absent = 'iva'.
  taxKind?: 'iva' | 'inc' | undefined;
  vatRateId?: string | null | undefined;
  taxComponents?: ProductTaxComponent[] | undefined;
  providerId?: string | null | undefined;
  locationId?: string | null | undefined;
  locationCode?: string | null | undefined;
  locationName?: string | null | undefined;
  initialCost: number | null;
  stock: number;
  minStock: number;
  sellByFraction: boolean;
  fractionStep?: number | null | undefined;
  fractionMinimum?: number | null | undefined;
  // false = service / non-inventory item. Optional: rows cached
  // before the column shipped lack it; readers treat absent as true.
  tracksStock?: boolean;
  /** On-hand balance at the requested site; `stock` is the tenant-wide total. */
  siteStock?: number | null;
  tracksLots: boolean;
  tracksSerials?: boolean | undefined;
  isReturnableContainer?: boolean | undefined;
  returnableDepositAmount?: number | undefined;
  catalogType?: 'standard' | 'variant_parent' | 'variant' | undefined;
  variantParentId?: string | null | undefined;
  variantAxes?: ProductVariantAxis[] | null | undefined;
  variantValues?: Record<string, string> | null | undefined;
  variantSignature?: string | null | undefined;
  isActive: boolean;
  barcode?: string | null | undefined;
  imageUrl?: string | null | undefined;
  categoryName?: string | null | undefined;
  providerName?: string | null | undefined;
  vatRateName?: string | null | undefined;
  unitAssignments?: ProductUnitAssignment[] | undefined;
  providerAssignments?: ProductProviderAssignment[] | undefined;
  /** Optional regulatory extension. Ordinary retail products keep this null. */
  pharmacy?: PharmacyProductProfile | null | undefined;
  /** Server-derived reasons that constrain regulated profile edits. */
  pharmacyProfileLocks?: PharmacyProfileLockReason[] | undefined;
  createdAt: string;
  updatedAt: string;
  syncStatus?: SyncStatus | null | undefined;
  syncVersion?: number | null | undefined;
  // optimistic-concurrency token (round-tripped on update).
  version: number;
}

export type PharmacyProfileLockReason =
  | 'stock'
  | 'open_draft'
  | 'lot_history'
  | 'evidence_history'
  | 'active_product_recall'
  | 'active_registration_recall';

export type PharmacyClassification = 'otc' | 'prescription' | 'controlled';

export interface PharmacyProductProfile {
  activeIngredient: string | null;
  genericName: string | null;
  concentration: string | null;
  dosageForm: string | null;
  administrationRoute: string | null;
  presentation: string | null;
  dosesPerPack?: number | null;
  cumCode?: string | null;
  manufacturer: string | null;
  authorizationHolder: string | null;
  sanitaryRegistration: string | null;
  registrationExpiresAt: string | null;
  classification: PharmacyClassification;
  storageConditions: string | null;
  requiresColdChain: boolean;
}

export interface ProductTaxComponent {
  componentKey: string;
  vatRateId: string | null;
  taxKind: 'iva' | 'inc';
  taxRate: number;
  position: number;
}

export interface ProductVariantAxis {
  name: string;
  values: string[];
}

export interface ProductUnitAssignment {
  id: string;
  productId?: string;
  unitId: string;
  unitName?: string | null;
  unitAbbreviation?: string | null;
  unitDimension?: UnitDimension | null;
  /** Grams in one unit for mass units (kilogram = 1000); null when unknown. */
  unitReferenceFactor?: number | null;
  equivalence: number;
  price: number;
  price2?: number;
  price3?: number;
  isBase: boolean;
  /** Packaging-level barcode (Auditoría 2026-07 — Tier B); null on base/none. */
  barcode?: string | null;
  createdAt?: string;
  updatedAt?: string;
}

export interface ProductProviderAssignment {
  id: string;
  productId?: string;
  providerId: string;
  providerName?: string | null;
  createdAt?: string;
  updatedAt?: string;
}

export interface ProductSearchItem extends Product {
  baseUnitId?: string | null;
  baseUnitName?: string | null;
  baseUnitAbbreviation?: string | null;
  baseUnitPrice?: number | null;
  /** The lot sold next at the searched site (FEFO); null without a site or lots. */
  nextLot?: ProductNextLot | null;
  /** Other active sites with stock, most first; null without a searched site. */
  otherSites?: ProductOtherSiteStock[] | null;
}

export interface ProductOtherSiteStock {
  siteId: string;
  siteName: string;
  onHand: number;
}

export interface ProductNextLot {
  lotNumber: string;
  expiresAt: string | null;
  daysToExpiry: number | null;
  /** Inside the tenant's widest expiry-discount window. */
  nearExpiry: boolean;
}

export interface ProductSearchSelection {
  product: ProductSearchItem;
  unit: ProductUnitAssignment;
  price: number;
}

export interface Category {
  id: string;
  tenantId: string;
  name: string;
  description?: string | null;
  parentId?: string | null;
  // optimistic-concurrency token (round-tripped on update).
  version: number;
  createdAt: string;
  updatedAt: string;
}
