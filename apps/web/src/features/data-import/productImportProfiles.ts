/** Versioned, fail-closed mappings for tested third-party POS and saved export shapes. */
import {
  buildProductImportMappingFromSelection,
  detectProductImportProfile as detectSharedProfile,
  detectProductImportProfileDetailed as detectSharedProfileDetailed,
  findProductImportSignatureConflicts,
  matchesProductImportProfileSignature as matchesSharedSignature,
  parseSavedFormatSelection,
  PRODUCT_IMPORT_PROFILE_IDS,
  PRODUCT_IMPORT_PROFILES,
  toSavedFormatSelection,
  type BuiltInProductImportProfileId,
  type ProductImportDetectionResult,
  type ProductImportFormatSelection,
  type ProductImportProfile,
  type ProductImportProfileId,
  type ProductImportSignatureConflict,
  type SavedProductImportFormat,
} from '@puntovivo/shared/product-import';

import { autoMapProductHeaders, type ProductImportMapping } from './productImportMapping';

export {
  findProductImportSignatureConflicts,
  parseSavedFormatSelection,
  PRODUCT_IMPORT_PROFILE_IDS,
  PRODUCT_IMPORT_PROFILES,
  toSavedFormatSelection,
  type BuiltInProductImportProfileId,
  type ProductImportDetectionResult,
  type ProductImportFormatSelection,
  type ProductImportProfile,
  type ProductImportProfileId,
  type ProductImportSignatureConflict,
  type SavedProductImportFormat,
};

export function detectProductImportProfileDetailed(
  headers: readonly string[],
  savedFormats: readonly SavedProductImportFormat[] = []
): ProductImportDetectionResult {
  return detectSharedProfileDetailed(headers, savedFormats);
}

export function detectProductImportProfile(
  headers: readonly string[],
  savedFormats: readonly SavedProductImportFormat[] = []
): ProductImportFormatSelection {
  return detectSharedProfile(headers, savedFormats);
}

export function buildProductImportProfileMapping(
  headers: readonly string[],
  selection: ProductImportFormatSelection,
  savedFormats: readonly SavedProductImportFormat[] = []
): ProductImportMapping {
  return buildProductImportMappingFromSelection(headers, selection, savedFormats, sourceHeaders =>
    autoMapProductHeaders([...sourceHeaders])
  );
}

export function matchesProductImportProfileSignature(
  headers: readonly string[],
  selection: ProductImportFormatSelection,
  savedFormats: readonly SavedProductImportFormat[] = []
): boolean {
  return matchesSharedSignature(headers, selection, savedFormats);
}
