/** Shared product import profiles, header resolution, and fail-closed detection. */

export const MAX_IMPORT_COLUMNS = 50;
export const MAX_IMPORT_HEADER_LENGTH = 500;

export const IMPORT_DECIMAL_FORMATS = ['auto', 'dot', 'comma'] as const;
export type ImportDecimalFormat = (typeof IMPORT_DECIMAL_FORMATS)[number];

export const PRODUCT_IMPORT_FIELDS = [
  'name',
  'sku',
  'description',
  'barcode',
  'unit',
  'price',
  'price2',
  'price3',
  'cost',
  'stock',
  'minStock',
  'taxName',
  'taxRate',
  'tracksStock',
  'tracksLots',
] as const;

export type ProductImportField = (typeof PRODUCT_IMPORT_FIELDS)[number];
export type ProductImportMapping = Record<ProductImportField, string>;
export type PartialProductImportMapping = Partial<Record<ProductImportField, string>>;

export const PRODUCT_IMPORT_PROFILE_IDS = [
  'generic',
  'loyverse-items-en-v1',
  'alegra-inventory-es-v1',
  'siigo-products-es-v1',
  'world-office-inventory-es-v1',
  'monica-inventory-es-v1',
] as const;

export type ProductImportProfileId = (typeof PRODUCT_IMPORT_PROFILE_IDS)[number];
export type BuiltInProductImportProfileId = Exclude<ProductImportProfileId, 'generic'>;
export type SavedProductImportFormatSelection = `saved:${string}`;
export type ProductImportFormatSelection =
  ProductImportProfileId | SavedProductImportFormatSelection;

export interface ProductImportProfile {
  id: BuiltInProductImportProfileId;
  signature: readonly string[];
  mapping: PartialProductImportMapping;
}

export interface SavedProductImportFormat {
  id: string;
  name: string;
  mapping: PartialProductImportMapping;
  signature: string[];
  decimalFormat: ImportDecimalFormat;
  version: number;
  createdAt: string;
  updatedAt: string;
}

export interface ProductImportDetectionResult {
  selection: ProductImportFormatSelection;
  status: 'matched' | 'none' | 'ambiguous';
  matchedIds: Array<Exclude<ProductImportFormatSelection, 'generic'>>;
}

export type ProductImportSignatureConflict =
  | { kind: 'builtin'; id: BuiltInProductImportProfileId }
  | { kind: 'saved'; id: string; name: string };

export interface ProductImportFormatSaveValidationIssue {
  code: 'header_too_long' | 'symbol_only_mapped_header';
  headers: string[];
}

export const PRODUCT_IMPORT_PROFILES: readonly ProductImportProfile[] = [
  {
    id: 'loyverse-items-en-v1',
    signature: [
      'Handle',
      'SKU',
      'Name',
      'Price',
      'Cost',
      'Barcode',
      'Sold by weight',
      'Track stock',
      'In stock',
      'Low stock',
    ],
    mapping: {
      name: 'Name',
      sku: 'SKU',
      barcode: 'Barcode',
      price: 'Price',
      cost: 'Cost',
      stock: 'In stock',
      minStock: 'Low stock',
      tracksStock: 'Track stock',
    },
  },
  {
    id: 'alegra-inventory-es-v1',
    signature: [
      'Código',
      'Nombre',
      'Referencia',
      'Precio de venta',
      'Costo unitario',
      'Cantidad inicial',
      'Nombre impuesto',
      'Porcentaje impuesto',
    ],
    mapping: {
      name: 'Nombre',
      sku: 'Código',
      description: 'Descripción',
      barcode: 'Código de barras',
      unit: 'Unidad de medida',
      price: 'Precio de venta',
      cost: 'Costo unitario',
      stock: 'Cantidad inicial',
      minStock: 'Cantidad mínima',
      taxName: 'Nombre impuesto',
      taxRate: 'Porcentaje impuesto',
    },
  },
  {
    id: 'siigo-products-es-v1',
    signature: [
      'Código producto',
      'Nombre producto',
      'Precio de venta',
      'Costo',
      'Existencia',
      'Impuesto cargo',
      'Unidad de medida',
    ],
    mapping: {
      name: 'Nombre producto',
      sku: 'Código producto',
      description: 'Descripción',
      barcode: 'Código de barras',
      unit: 'Unidad de medida',
      price: 'Precio de venta',
      cost: 'Costo',
      stock: 'Existencia',
      minStock: 'Stock mínimo',
      taxName: 'Impuesto cargo',
      taxRate: 'Porcentaje impuesto',
    },
  },
  {
    id: 'world-office-inventory-es-v1',
    signature: [
      'Código artículo',
      'Descripción artículo',
      'Precio venta',
      'Costo promedio',
      'Existencia',
      'Porcentaje IVA',
      'Unidad',
    ],
    mapping: {
      name: 'Descripción artículo',
      sku: 'Código artículo',
      barcode: 'Código de barras',
      unit: 'Unidad',
      price: 'Precio venta',
      cost: 'Costo promedio',
      stock: 'Existencia',
      minStock: 'Stock mínimo',
      taxRate: 'Porcentaje IVA',
    },
  },
  {
    id: 'monica-inventory-es-v1',
    signature: ['Código', 'Nombre del producto', 'Costo', 'Precio 1', 'Precio 2', 'Precio 3'],
    mapping: {
      name: 'Nombre del producto',
      sku: 'Código',
      price: 'Precio 1',
      price2: 'Precio 2',
      price3: 'Precio 3',
      cost: 'Costo',
    },
  },
] as const;

const SAVED_FORMAT_PREFIX = 'saved:';

export function normalizeImportHeader(value: string): string {
  return value
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLocaleLowerCase('en-US')
    .replace(/[^a-z0-9]+/g, ' ')
    .trim();
}

export function foldImportHeaderKey(value: string): string {
  return value
    .trim()
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLocaleLowerCase('en-US');
}

export function normalizeProductImportFormatName(name: string): string {
  return name.normalize('NFC').trim().replace(/\s+/g, ' ').toLocaleLowerCase('en-US');
}

export function toSavedFormatSelection(id: string): SavedProductImportFormatSelection {
  return `${SAVED_FORMAT_PREFIX}${id}`;
}

export function parseSavedFormatSelection(selection: string): string | null {
  if (
    !selection.startsWith(SAVED_FORMAT_PREFIX) ||
    selection.length <= SAVED_FORMAT_PREFIX.length
  ) {
    return null;
  }
  return selection.slice(SAVED_FORMAT_PREFIX.length);
}

export function sanitizeProductImportMapping(
  raw: Partial<Record<ProductImportField, string | undefined>>
): PartialProductImportMapping {
  const sanitized: PartialProductImportMapping = {};
  for (const field of PRODUCT_IMPORT_FIELDS) {
    const value = raw[field];
    if (typeof value === 'string') {
      const trimmed = value.trim();
      if (trimmed.length > 0) {
        sanitized[field] = trimmed;
      }
    }
  }
  return sanitized;
}

function countNormalizedKeys(headers: readonly string[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const header of headers) {
    const key = normalizeImportHeader(header);
    if (key.length > 0) {
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
  }
  return counts;
}

/**
 * Resolves a format signature against a file's headers as a set.
 * Exact trimmed matches claim columns first; remaining headers match only
 * when their non-empty normalized key is unique on both sides.
 */
export function resolveSignatureHeaders(
  fileHeaders: readonly string[],
  signatureHeaders: readonly string[]
): Map<string, string> | null {
  if (signatureHeaders.length === 0) return null;

  const fileEntries = fileHeaders.map((raw, index) => ({
    index,
    raw,
    trimmed: raw.trim(),
    norm: normalizeImportHeader(raw),
  }));
  const sigNormCounts = countNormalizedKeys(signatureHeaders);
  const fileNormCounts = countNormalizedKeys(fileHeaders);

  const claimedFileIndexes = new Set<number>();
  const resolved = new Map<string, string>();
  const unmatched: string[] = [];

  for (const sigHeader of signatureHeaders) {
    const trimmedSig = sigHeader.trim();
    const exactMatch = fileEntries.find(
      entry => !claimedFileIndexes.has(entry.index) && entry.trimmed === trimmedSig
    );
    if (exactMatch) {
      claimedFileIndexes.add(exactMatch.index);
      resolved.set(sigHeader, exactMatch.raw);
    } else {
      unmatched.push(sigHeader);
    }
  }

  for (const sigHeader of unmatched) {
    const key = normalizeImportHeader(sigHeader);
    if (key.length === 0) return null;
    if ((sigNormCounts.get(key) ?? 0) !== 1 || (fileNormCounts.get(key) ?? 0) !== 1) {
      return null;
    }
    const candidate = fileEntries.find(entry => entry.norm === key);
    if (!candidate || claimedFileIndexes.has(candidate.index)) {
      return null;
    }
    claimedFileIndexes.add(candidate.index);
    resolved.set(sigHeader, candidate.raw);
  }

  return resolved;
}

export function detectProductImportProfileDetailed(
  headers: readonly string[],
  savedFormats: readonly SavedProductImportFormat[] = []
): ProductImportDetectionResult {
  const matchedIds: Array<Exclude<ProductImportFormatSelection, 'generic'>> = [];

  for (const profile of PRODUCT_IMPORT_PROFILES) {
    if (resolveSignatureHeaders(headers, profile.signature) !== null) {
      matchedIds.push(profile.id);
    }
  }
  for (const format of savedFormats) {
    if (resolveSignatureHeaders(headers, format.signature) !== null) {
      matchedIds.push(toSavedFormatSelection(format.id));
    }
  }

  if (matchedIds.length === 1) {
    return { selection: matchedIds[0]!, status: 'matched', matchedIds };
  }
  if (matchedIds.length > 1) {
    return { selection: 'generic', status: 'ambiguous', matchedIds };
  }
  return { selection: 'generic', status: 'none', matchedIds };
}

export function detectProductImportProfile(
  headers: readonly string[],
  savedFormats: readonly SavedProductImportFormat[] = []
): ProductImportFormatSelection {
  return detectProductImportProfileDetailed(headers, savedFormats).selection;
}

export function matchesProductImportProfileSignature(
  headers: readonly string[],
  selection: ProductImportFormatSelection,
  savedFormats: readonly SavedProductImportFormat[] = []
): boolean {
  if (selection === 'generic') return false;
  const savedId = parseSavedFormatSelection(selection);
  if (savedId !== null) {
    const format = savedFormats.find(candidate => candidate.id === savedId);
    return format ? resolveSignatureHeaders(headers, format.signature) !== null : false;
  }
  const profile = PRODUCT_IMPORT_PROFILES.find(candidate => candidate.id === selection);
  return profile ? resolveSignatureHeaders(headers, profile.signature) !== null : false;
}

function emptyProductImportMapping(): ProductImportMapping {
  return Object.fromEntries(
    PRODUCT_IMPORT_FIELDS.map(field => [field, ''])
  ) as ProductImportMapping;
}

export function buildProductImportMappingFromSelection(
  headers: readonly string[],
  selection: ProductImportFormatSelection,
  savedFormats: readonly SavedProductImportFormat[] = [],
  fallbackAutoMap?: (headers: readonly string[]) => ProductImportMapping
): ProductImportMapping {
  if (selection === 'generic') {
    return fallbackAutoMap ? fallbackAutoMap(headers) : emptyProductImportMapping();
  }

  const savedId = parseSavedFormatSelection(selection);
  const target =
    savedId !== null
      ? savedFormats.find(candidate => candidate.id === savedId)
      : PRODUCT_IMPORT_PROFILES.find(candidate => candidate.id === selection);

  if (!target) {
    return emptyProductImportMapping();
  }

  const resolvedSignature = resolveSignatureHeaders(headers, target.signature);
  const fileEntries = headers.map(raw => ({
    raw,
    trimmed: raw.trim(),
    norm: normalizeImportHeader(raw),
  }));
  const fileNormCounts = countNormalizedKeys(headers);

  // Deduplicate expected source headers so two fields sharing one column stay unique.
  const distinctExpected = Array.from(
    new Set([
      ...target.signature.map(header => header.trim()),
      ...Object.values(target.mapping)
        .filter((value): value is string => typeof value === 'string' && value.trim().length > 0)
        .map(header => header.trim()),
    ])
  );
  const expectedNormCounts = countNormalizedKeys(distinctExpected);

  return Object.fromEntries(
    PRODUCT_IMPORT_FIELDS.map(field => {
      const expected = target.mapping[field];
      if (!expected) return [field, ''];
      if (resolvedSignature?.has(expected)) {
        return [field, resolvedSignature.get(expected) ?? ''];
      }
      const trimmedExpected = expected.trim();
      const exact = fileEntries.find(entry => entry.trimmed === trimmedExpected);
      if (exact) return [field, exact.raw];

      const key = normalizeImportHeader(trimmedExpected);
      if (
        key.length > 0 &&
        (expectedNormCounts.get(key) ?? 0) === 1 &&
        (fileNormCounts.get(key) ?? 0) === 1
      ) {
        const normalized = fileEntries.find(entry => entry.norm === key);
        if (normalized) return [field, normalized.raw];
      }
      return [field, ''];
    })
  ) as ProductImportMapping;
}

export function findProductImportSignatureConflicts(
  signature: readonly string[],
  savedFormats: readonly SavedProductImportFormat[],
  excludeId?: string
): ProductImportSignatureConflict[] {
  const conflicts: ProductImportSignatureConflict[] = [];

  for (const profile of PRODUCT_IMPORT_PROFILES) {
    if (
      resolveSignatureHeaders(signature, profile.signature) !== null ||
      resolveSignatureHeaders(profile.signature, signature) !== null
    ) {
      conflicts.push({ kind: 'builtin', id: profile.id });
    }
  }

  for (const format of savedFormats) {
    if (format.id === excludeId) continue;
    if (
      resolveSignatureHeaders(signature, format.signature) !== null ||
      resolveSignatureHeaders(format.signature, signature) !== null
    ) {
      conflicts.push({ kind: 'saved', id: format.id, name: format.name });
    }
  }

  return conflicts;
}

export function validateProductImportFormatForSave(
  headers: readonly string[],
  mapping: Partial<Record<ProductImportField, string | undefined>>
): ProductImportFormatSaveValidationIssue[] {
  const issues: ProductImportFormatSaveValidationIssue[] = [];
  const tooLong = Array.from(
    new Set(headers.filter(header => header.trim().length > MAX_IMPORT_HEADER_LENGTH))
  );
  if (tooLong.length > 0) {
    issues.push({ code: 'header_too_long', headers: tooLong });
  }

  const symbolOnlyMapped = Array.from(
    new Set(
      PRODUCT_IMPORT_FIELDS.flatMap(field => {
        const value = mapping[field]?.trim();
        return value && normalizeImportHeader(value).length === 0 ? [value] : [];
      })
    )
  );
  if (symbolOnlyMapped.length > 0) {
    issues.push({ code: 'symbol_only_mapped_header', headers: symbolOnlyMapped });
  }

  return issues;
}
