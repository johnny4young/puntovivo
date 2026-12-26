/**
 * Server-authoritative product, price, and opening-stock import.
 *
 * The browser only maps source columns. Every value is reparsed, validated,
 * deduplicated, and tenant-scoped here before any catalog write runs.
 */
import { createHash } from 'node:crypto';
import { TRPCError } from '@trpc/server';
import { and, eq, inArray, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { MIN_OPERATIONAL_QUANTITY, isWholeQuantity } from '@puntovivo/shared/unit-math';
import type { UnitDimension } from '@puntovivo/shared/units';

import { createProductForImport, type ProductImportCache } from '../products/index.js';
import { recordInventoryEntryForImport } from '../inventory/index.js';
import { products, unitXProduct, units, vatRates } from '../../db/schema.js';
import { resolveTenantCurrency } from '../../lib/currency.js';
import { createModuleLogger } from '../../logging/logger.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { getDefaultUnitAssignments } from '../../services/products/mutation-helpers.js';
import { inferUnitDimension } from '../../services/units/unit-standards.js';
import type {
  CommitLaunchProductImportInput,
  ImportDecimalFormat,
  LaunchProductImportRow,
  PreviewLaunchProductImportInput,
} from '../../trpc/schemas/launchMigration.js';
import type {
  LaunchMigrationContext,
  NormalizedLaunchProduct,
  ProductImportIssue,
  ProductImportPreviewRow,
} from './types.js';
import {
  assertRealDataCommit,
  getImportSourceFormat,
  getSafeImportErrorMetadata,
} from './safety.js';
import { parseImportNumber } from './numbers.js';
import { hasInvalidGs1CheckDigit } from '../../services/products/barcode-check-digit.js';

const log = createModuleLogger('launch-migration');

const DUPLICATE_ISSUES = new Set<ProductImportIssue['code']>([
  'duplicate_file_sku',
  'duplicate_existing_sku',
  'duplicate_file_barcode',
  'duplicate_existing_barcode',
]);

const WARNING_ISSUES = new Set<ProductImportIssue['code']>([
  'decimal_stock_whole_unit',
  'fractional_without_unit',
]);

const FRACTIONAL_UNIT_DIMENSIONS = new Set<UnitDimension>(['mass', 'volume', 'length']);

function normalizeKey(value: string): string {
  return value.trim().toLocaleLowerCase('en-US');
}

function normalizeBarcode(value: string): string {
  return value.trim();
}

function normalizeCatalogKey(value: string): string {
  return value
    .trim()
    .normalize('NFD')
    .replace(/\p{Diacritic}/gu, '')
    .replace(/[^a-zA-Z0-9]+/g, ' ')
    .trim()
    .toLocaleLowerCase('en-US');
}

const UNIT_ALIASES: Readonly<Record<string, string>> = {
  each: 'und',
  piece: 'und',
  pieza: 'und',
  unit: 'und',
  unidad: 'und',
  unidades: 'und',
  un: 'und',
  kilogram: 'kg',
  kilogramo: 'kg',
  kilogramos: 'kg',
  kgs: 'kg',
  pound: 'lb',
  pounds: 'lb',
  libra: 'lb',
  libras: 'lb',
  box: 'cj',
  caja: 'cj',
  cajas: 'cj',
  dozen: 'doc',
  docena: 'doc',
};

const EXTENDED_UNIT_ALIASES: Readonly<Record<string, { key: string; dimension: UnitDimension }>> = {
  gr: { key: 'gr', dimension: 'mass' },
  g: { key: 'gr', dimension: 'mass' },
  gram: { key: 'gr', dimension: 'mass' },
  grams: { key: 'gr', dimension: 'mass' },
  gramo: { key: 'gr', dimension: 'mass' },
  gramos: { key: 'gr', dimension: 'mass' },
  grm: { key: 'gr', dimension: 'mass' },
  kg: { key: 'kg', dimension: 'mass' },
  kgs: { key: 'kg', dimension: 'mass' },
  kilo: { key: 'kg', dimension: 'mass' },
  kilos: { key: 'kg', dimension: 'mass' },
  kilogram: { key: 'kg', dimension: 'mass' },
  kilograms: { key: 'kg', dimension: 'mass' },
  kilogramo: { key: 'kg', dimension: 'mass' },
  kilogramos: { key: 'kg', dimension: 'mass' },
  kgm: { key: 'kg', dimension: 'mass' },
  lb: { key: 'lb', dimension: 'mass' },
  lbs: { key: 'lb', dimension: 'mass' },
  lbr: { key: 'lb', dimension: 'mass' },
  pound: { key: 'lb', dimension: 'mass' },
  pounds: { key: 'lb', dimension: 'mass' },
  libra: { key: 'lb', dimension: 'mass' },
  libras: { key: 'lb', dimension: 'mass' },
  lt: { key: 'lt', dimension: 'volume' },
  l: { key: 'lt', dimension: 'volume' },
  liter: { key: 'lt', dimension: 'volume' },
  liters: { key: 'lt', dimension: 'volume' },
  litre: { key: 'lt', dimension: 'volume' },
  litres: { key: 'lt', dimension: 'volume' },
  litro: { key: 'lt', dimension: 'volume' },
  litros: { key: 'lt', dimension: 'volume' },
  ltr: { key: 'lt', dimension: 'volume' },
  ml: { key: 'ml', dimension: 'volume' },
  mlt: { key: 'ml', dimension: 'volume' },
  milliliter: { key: 'ml', dimension: 'volume' },
  milliliters: { key: 'ml', dimension: 'volume' },
  millilitre: { key: 'ml', dimension: 'volume' },
  millilitres: { key: 'ml', dimension: 'volume' },
  mililitro: { key: 'ml', dimension: 'volume' },
  mililitros: { key: 'ml', dimension: 'volume' },
  mt: { key: 'mt', dimension: 'length' },
  m: { key: 'mt', dimension: 'length' },
  meter: { key: 'mt', dimension: 'length' },
  meters: { key: 'mt', dimension: 'length' },
  metre: { key: 'mt', dimension: 'length' },
  metres: { key: 'mt', dimension: 'length' },
  metro: { key: 'mt', dimension: 'length' },
  metros: { key: 'mt', dimension: 'length' },
  mtr: { key: 'mt', dimension: 'length' },
  cm: { key: 'cm', dimension: 'length' },
  cmt: { key: 'cm', dimension: 'length' },
  centimeter: { key: 'cm', dimension: 'length' },
  centimeters: { key: 'cm', dimension: 'length' },
  centimetre: { key: 'cm', dimension: 'length' },
  centimetres: { key: 'cm', dimension: 'length' },
  centimetro: { key: 'cm', dimension: 'length' },
  centimetros: { key: 'cm', dimension: 'length' },
};

const NO_TAX_NAMES = new Set(['none', 'ninguno', 'no tax', 'sin impuesto']);

interface ProductImportCatalogs {
  units: Array<{
    id: string;
    name: string;
    abbreviation: string;
    standardCode: string | null;
    dimension: UnitDimension | null;
  }>;
  vatRates: Array<{ id: string; name: string; rate: number }>;
}

function canonicalUnitKey(value: string): string {
  const key = normalizeCatalogKey(value);
  return UNIT_ALIASES[key] ?? key;
}

function resolveCatalogUnitDimension(
  unit: ProductImportCatalogs['units'][number]
): UnitDimension | null {
  if (unit.dimension) return unit.dimension;
  if (unit.standardCode) {
    const fromStandardCode = inferUnitDimension(unit.standardCode);
    if (fromStandardCode) return fromStandardCode;
  }
  // Fall back to name only so legacy abbreviations like LT=Lote or GR=Granel
  // without a persisted dimension are never misclassified as volume or mass.
  return inferUnitDimension(unit.name);
}

function resolveImportUnit(
  raw: string | undefined,
  catalogs: ProductImportCatalogs
): {
  unit: string | null;
  unitId: string | null;
  dimension: UnitDimension | null;
  issue?: ProductImportIssue;
} {
  const unit = raw?.trim() || null;
  if (!unit) return { unit: null, unitId: null, dimension: null };
  const sourceKey = canonicalUnitKey(unit);
  const pass1Matches = catalogs.units.filter(candidate =>
    [candidate.name, candidate.abbreviation, candidate.standardCode]
      .filter((value): value is string => Boolean(value))
      .some(value => canonicalUnitKey(value) === sourceKey)
  );
  if (pass1Matches.length === 1) {
    const match = pass1Matches[0]!;
    return { unit, unitId: match.id, dimension: resolveCatalogUnitDimension(match) };
  }
  if (pass1Matches.length > 1) {
    return {
      unit,
      unitId: null,
      dimension: null,
      issue: { code: 'ambiguous_unit', field: 'unit' },
    };
  }

  const extended = EXTENDED_UNIT_ALIASES[normalizeCatalogKey(unit)];
  if (extended) {
    const pass2Matches = catalogs.units.filter(candidate => {
      const candidateDimension = resolveCatalogUnitDimension(candidate);
      if (candidateDimension !== extended.dimension) return false;
      return [candidate.name, candidate.abbreviation, candidate.standardCode]
        .filter((value): value is string => Boolean(value))
        .some(value => EXTENDED_UNIT_ALIASES[normalizeCatalogKey(value)]?.key === extended.key);
    });
    if (pass2Matches.length === 1) {
      const match = pass2Matches[0]!;
      return { unit, unitId: match.id, dimension: resolveCatalogUnitDimension(match) };
    }
    if (pass2Matches.length > 1) {
      return {
        unit,
        unitId: null,
        dimension: null,
        issue: { code: 'ambiguous_unit', field: 'unit' },
      };
    }
  }

  return { unit, unitId: null, dimension: null, issue: { code: 'unit_not_found', field: 'unit' } };
}

function resolveImportTax(
  rawName: string | undefined,
  rawRate: string | undefined,
  parsedRate: number | null,
  catalogs: ProductImportCatalogs
): {
  taxName: string | null;
  taxRate: number;
  vatRateId: string | null;
  issue?: ProductImportIssue;
} {
  const taxName = rawName?.trim() || null;
  const hasExplicitRate = Boolean(rawRate?.trim());
  if (!taxName) {
    return { taxName: null, taxRate: parsedRate ?? 0, vatRateId: null };
  }
  const taxKey = normalizeCatalogKey(taxName);
  if (NO_TAX_NAMES.has(taxKey)) {
    if (hasExplicitRate && (parsedRate ?? 0) !== 0) {
      return {
        taxName,
        taxRate: parsedRate ?? 0,
        vatRateId: null,
        issue: { code: 'ambiguous_tax', field: 'taxName' },
      };
    }
    return { taxName, taxRate: 0, vatRateId: null };
  }
  const matches = catalogs.vatRates.filter(
    candidate => normalizeCatalogKey(candidate.name) === taxKey
  );
  if (matches.length === 0) {
    return {
      taxName,
      taxRate: parsedRate ?? 0,
      vatRateId: null,
      issue: { code: 'tax_not_found', field: 'taxName' },
    };
  }
  if (matches.length > 1) {
    return {
      taxName,
      taxRate: parsedRate ?? 0,
      vatRateId: null,
      issue: { code: 'ambiguous_tax', field: 'taxName' },
    };
  }
  const match = matches[0]!;
  if (hasExplicitRate && parsedRate !== null && Math.abs(match.rate - parsedRate) > 1e-9) {
    return {
      taxName,
      taxRate: parsedRate,
      vatRateId: null,
      issue: { code: 'ambiguous_tax', field: 'taxName' },
    };
  }
  return { taxName, taxRate: match.rate, vatRateId: match.id };
}

function parseImportBoolean(value: string | undefined, defaultValue = false): boolean | null {
  const normalized = (value ?? '')
    .trim()
    .normalize('NFD')
    .replace(/\p{Diacritic}/gu, '')
    .toLocaleLowerCase('en-US');
  if (!normalized) return defaultValue;
  if (['true', 'yes', 'y', 'si', 's', '1'].includes(normalized)) return true;
  if (['false', 'no', 'n', '0'].includes(normalized)) return false;
  return null;
}

function parseOptionalImportBoolean(
  value: string | undefined
): { provided: false; value: null } | { provided: true; value: boolean | null } {
  if (!(value ?? '').trim()) return { provided: false, value: null };
  return { provided: true, value: parseImportBoolean(value) };
}

function canonicalImportPayload(input: PreviewLaunchProductImportInput) {
  return {
    dataMode: input.dataMode,
    sourceName: input.sourceName,
    decimalFormat: input.decimalFormat,
    rows: input.rows.map(row => ({ rowNumber: row.rowNumber, values: row.values })),
  };
}

export function hashLaunchProductImport(input: PreviewLaunchProductImportInput): string {
  return createHash('sha256')
    .update(JSON.stringify(canonicalImportPayload(input)))
    .digest('hex');
}

function normalizeRow(
  row: LaunchProductImportRow,
  decimalFormat: ImportDecimalFormat,
  catalogs: ProductImportCatalogs
): { normalized: NormalizedLaunchProduct; issues: ProductImportIssue[] } {
  const name = row.values.name?.trim() ?? '';
  const sku = row.values.sku?.trim() ?? '';
  const description = row.values.description?.trim() || null;
  const barcode = row.values.barcode?.trim() || null;
  const issues: ProductImportIssue[] = [];
  const tracksStock = parseImportBoolean(row.values.tracksStock, true);
  const tracksLots = parseImportBoolean(row.values.tracksLots);
  const parsedSellByFraction = parseOptionalImportBoolean(row.values.sellByFraction);
  const resolvedUnit = resolveImportUnit(row.values.unit, catalogs);

  if (!name) issues.push({ code: 'required', field: 'name' });
  if (!sku) issues.push({ code: 'required', field: 'sku' });
  if (name.length > 255) issues.push({ code: 'too_long', field: 'name' });
  if (sku.length > 100) issues.push({ code: 'too_long', field: 'sku' });
  if (description && description.length > 2_000) {
    issues.push({ code: 'too_long', field: 'description' });
  }
  if (barcode && barcode.length > 64) issues.push({ code: 'too_long', field: 'barcode' });
  if (hasInvalidGs1CheckDigit(barcode))
    issues.push({ code: 'invalid_check_digit', field: 'barcode' });

  const numericFields = [
    'price',
    'price2',
    'price3',
    'cost',
    'stock',
    'minStock',
    'taxRate',
  ] as const;
  const values = Object.fromEntries(
    numericFields.map(field => [field, parseImportNumber(row.values[field], decimalFormat)])
  ) as Record<(typeof numericFields)[number], number | null>;

  for (const field of numericFields) {
    const value = values[field];
    if (value === null) {
      issues.push({ code: 'invalid_number', field });
    } else if (value < 0 || (field === 'taxRate' && value > 100)) {
      issues.push({ code: 'out_of_range', field });
    }
  }
  const resolvedTax = resolveImportTax(
    row.values.taxName,
    row.values.taxRate,
    values.taxRate,
    catalogs
  );
  if (resolvedUnit.issue) issues.push(resolvedUnit.issue);
  if (resolvedTax.issue) issues.push(resolvedTax.issue);
  if (tracksLots === null) {
    issues.push({ code: 'invalid_boolean', field: 'tracksLots' });
  }
  if (tracksStock === null) {
    issues.push({ code: 'invalid_boolean', field: 'tracksStock' });
  }
  if (tracksStock === false && (values.stock ?? 0) > 0) {
    issues.push({ code: 'service_requires_zero_stock', field: 'stock' });
  }
  if (tracksStock === false && tracksLots === true) {
    issues.push({ code: 'service_tracking_conflict', field: 'tracksLots' });
  }
  if (tracksLots === true && (values.stock ?? 0) > 0) {
    issues.push({ code: 'lot_tracking_requires_zero_stock', field: 'stock' });
  }

  let sellByFraction = false;
  let sellByFractionSource: 'explicit' | 'inferred' | 'default' = 'default';
  if (parsedSellByFraction.provided) {
    sellByFractionSource = 'explicit';
    if (parsedSellByFraction.value === null) {
      issues.push({ code: 'invalid_boolean', field: 'sellByFraction' });
    } else {
      sellByFraction = parsedSellByFraction.value;
    }
  } else if (
    tracksStock === true &&
    resolvedUnit.dimension !== null &&
    FRACTIONAL_UNIT_DIMENSIONS.has(resolvedUnit.dimension)
  ) {
    sellByFraction = true;
    sellByFractionSource = 'inferred';
  }

  const fractionStep = sellByFraction ? MIN_OPERATIONAL_QUANTITY : null;
  const fractionMinimum = sellByFraction ? MIN_OPERATIONAL_QUANTITY : null;
  const stockValue = values.stock ?? 0;

  if (
    tracksStock === true &&
    tracksLots === false &&
    !resolvedUnit.issue &&
    !sellByFraction &&
    !(parsedSellByFraction.provided && parsedSellByFraction.value === null) &&
    stockValue > 0 &&
    !isWholeQuantity(stockValue)
  ) {
    issues.push({ code: 'decimal_stock_whole_unit', field: 'stock' });
  }
  if (!resolvedUnit.issue && sellByFraction && !resolvedUnit.unitId) {
    issues.push({ code: 'fractional_without_unit', field: 'unit' });
  }

  return {
    normalized: {
      name,
      sku,
      description,
      barcode,
      unit: resolvedUnit.unit,
      unitId: resolvedUnit.unitId,
      price: values.price ?? 0,
      price2: values.price2 ?? 0,
      price3: values.price3 ?? 0,
      cost: values.cost ?? 0,
      stock: stockValue,
      minStock: values.minStock ?? 0,
      taxName: resolvedTax.taxName,
      taxRate: resolvedTax.taxRate,
      vatRateId: resolvedTax.vatRateId,
      tracksStock: tracksStock ?? true,
      tracksLots: tracksLots ?? false,
      sellByFraction,
      sellByFractionSource,
      fractionStep,
      fractionMinimum,
    },
    issues,
  };
}

async function loadImportCatalogs(ctx: LaunchMigrationContext): Promise<ProductImportCatalogs> {
  const [availableUnits, availableVatRates] = await Promise.all([
    ctx.db
      .select({
        id: units.id,
        name: units.name,
        abbreviation: units.abbreviation,
        standardCode: units.standardCode,
        dimension: units.dimension,
      })
      .from(units)
      .where(and(eq(units.tenantId, ctx.tenantId), eq(units.isActive, true)))
      .all(),
    ctx.db
      .select({ id: vatRates.id, name: vatRates.name, rate: vatRates.rate })
      .from(vatRates)
      .where(and(eq(vatRates.tenantId, ctx.tenantId), eq(vatRates.isActive, true)))
      .all(),
  ]);
  return { units: availableUnits, vatRates: availableVatRates };
}

async function loadExistingKeys(
  ctx: LaunchMigrationContext,
  normalizedRows: NormalizedLaunchProduct[]
) {
  const skuKeys = [...new Set(normalizedRows.map(row => normalizeKey(row.sku)).filter(Boolean))];
  const barcodeKeys = [
    ...new Set(
      normalizedRows
        .map(row => (row.barcode ? normalizeBarcode(row.barcode) : null))
        .filter((value): value is string => Boolean(value))
    ),
  ];

  const existingSkuRows =
    skuKeys.length > 0
      ? await ctx.db
          .select({ sku: products.sku })
          .from(products)
          .where(
            and(
              eq(products.tenantId, ctx.tenantId),
              inArray(sql<string>`lower(trim(${products.sku}))`, skuKeys)
            )
          )
          .all()
      : [];
  const existingBarcodeRows =
    barcodeKeys.length > 0
      ? await ctx.db
          .select({ barcode: products.barcode })
          .from(products)
          .where(
            and(
              eq(products.tenantId, ctx.tenantId),
              eq(products.isActive, true),
              inArray(products.barcode, barcodeKeys)
            )
          )
          .all()
      : [];
  const existingPackagingBarcodeRows =
    barcodeKeys.length > 0
      ? await ctx.db
          .select({ barcode: unitXProduct.barcode })
          .from(unitXProduct)
          .innerJoin(products, eq(unitXProduct.productId, products.id))
          .where(
            and(
              eq(products.tenantId, ctx.tenantId),
              eq(products.isActive, true),
              inArray(unitXProduct.barcode, barcodeKeys)
            )
          )
          .all()
      : [];

  return {
    skus: new Set(existingSkuRows.map(row => normalizeKey(row.sku))),
    barcodes: new Set(
      [...existingBarcodeRows, ...existingPackagingBarcodeRows]
        .map(row => (row.barcode ? normalizeBarcode(row.barcode) : null))
        .filter((value): value is string => Boolean(value))
    ),
  };
}

export async function previewLaunchProductImport(
  ctx: LaunchMigrationContext,
  input: PreviewLaunchProductImportInput
) {
  const catalogs = await loadImportCatalogs(ctx);
  const normalizedRows = input.rows.map(row => ({
    rowNumber: row.rowNumber,
    ...normalizeRow(row, input.decimalFormat, catalogs),
  }));
  const existing = await loadExistingKeys(
    ctx,
    normalizedRows.map(row => row.normalized)
  );
  const seenSkus = new Set<string>();
  const seenBarcodes = new Set<string>();

  const rows: ProductImportPreviewRow[] = normalizedRows.map(row => {
    const issues = [...row.issues];
    const skuKey = normalizeKey(row.normalized.sku);
    const barcodeKey = row.normalized.barcode ? normalizeBarcode(row.normalized.barcode) : null;

    if (skuKey) {
      if (seenSkus.has(skuKey)) {
        issues.push({ code: 'duplicate_file_sku', field: 'sku' });
      } else if (existing.skus.has(skuKey)) {
        issues.push({ code: 'duplicate_existing_sku', field: 'sku' });
      }
      seenSkus.add(skuKey);
    }
    if (barcodeKey) {
      if (seenBarcodes.has(barcodeKey)) {
        issues.push({ code: 'duplicate_file_barcode', field: 'barcode' });
      } else if (existing.barcodes.has(barcodeKey)) {
        issues.push({ code: 'duplicate_existing_barcode', field: 'barcode' });
      }
      seenBarcodes.add(barcodeKey);
    }

    const hasValidationIssue = issues.some(
      issue => !DUPLICATE_ISSUES.has(issue.code) && !WARNING_ISSUES.has(issue.code)
    );
    const hasDuplicateIssue = issues.some(issue => DUPLICATE_ISSUES.has(issue.code));
    const status = hasValidationIssue ? 'invalid' : hasDuplicateIssue ? 'duplicate' : 'ready';
    return { rowNumber: row.rowNumber, status, normalized: row.normalized, issues };
  });

  return {
    dataMode: input.dataMode,
    previewHash: hashLaunchProductImport(input),
    summary: {
      total: rows.length,
      ready: rows.filter(row => row.status === 'ready').length,
      duplicates: rows.filter(row => row.status === 'duplicate').length,
      invalid: rows.filter(row => row.status === 'invalid').length,
    },
    rows,
  };
}

function isConflictError(error: unknown): boolean {
  return (
    (error instanceof TRPCError && error.code === 'CONFLICT') ||
    (error instanceof Error && /UNIQUE constraint failed.*products/i.test(error.message))
  );
}

function conflictField(error: unknown): 'sku' | 'barcode' {
  const message = error instanceof Error ? error.message : '';
  return /barcode/i.test(message) ? 'barcode' : 'sku';
}

export async function commitLaunchProductImport(
  ctx: LaunchMigrationContext,
  input: CommitLaunchProductImportInput
) {
  assertRealDataCommit(input);
  const preview = await previewLaunchProductImport(ctx, input);
  if (preview.previewHash !== input.previewHash) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'The import changed after preview. Preview it again before importing.',
    });
  }

  const importId = nanoid();
  const hasReadyRows = preview.rows.some(row => row.status === 'ready');
  let importCache: ProductImportCache | undefined;
  if (hasReadyRows) {
    const defaultAssignments = await getDefaultUnitAssignments(ctx.db, ctx.tenantId, 0);
    const [activeUnits, activeVatRates] = await Promise.all([
      ctx.db
        .select({ id: units.id })
        .from(units)
        .where(and(eq(units.tenantId, ctx.tenantId), eq(units.isActive, true)))
        .all(),
      ctx.db
        .select({ id: vatRates.id, rate: vatRates.rate, kind: vatRates.kind })
        .from(vatRates)
        .where(and(eq(vatRates.tenantId, ctx.tenantId), eq(vatRates.isActive, true)))
        .all(),
    ]);
    importCache = {
      defaultUnitId: defaultAssignments[0]!.unitId,
      activeUnitIds: new Set(activeUnits.map(unit => unit.id)),
      vatRatesById: new Map(activeVatRates.map(rate => [rate.id, rate])),
      currencyCode: resolveTenantCurrency(ctx.db, ctx.tenantId),
    };
  }
  const importedRows: Array<{
    rowNumber: number;
    productId: string;
    stockInitialized: boolean;
    issues: ProductImportIssue[];
  }> = [];
  const failedRows: Array<{ rowNumber: number; issues: ProductImportIssue[] }> = [];
  const skippedRows: Array<{ rowNumber: number; issues: ProductImportIssue[] }> = preview.rows
    .filter(row => row.status === 'duplicate')
    .map(row => ({ rowNumber: row.rowNumber, issues: row.issues }));

  for (const row of preview.rows) {
    if (row.status !== 'ready') continue;
    try {
      const created = await createProductForImport(
        ctx,
        {
          name: row.normalized.name,
          sku: row.normalized.sku,
          description: row.normalized.description,
          price: row.normalized.price,
          price2: row.normalized.price2,
          price3: row.normalized.price3,
          cost: row.normalized.cost,
          marginPercent1: 0,
          marginPercent2: 0,
          marginPercent3: 0,
          marginAmount1: 0,
          marginAmount2: 0,
          marginAmount3: 0,
          taxRate: row.normalized.taxRate,
          vatRateId: row.normalized.vatRateId,
          initialCost: row.normalized.cost,
          stock: 0,
          minStock: row.normalized.minStock,
          sellByFraction: row.normalized.sellByFraction,
          fractionStep: row.normalized.fractionStep,
          fractionMinimum: row.normalized.fractionMinimum,
          tracksStock: row.normalized.tracksStock,
          tracksLots: row.normalized.tracksLots,
          tracksSerials: false,
          isReturnableContainer: false,
          returnableDepositAmount: 0,
          isActive: true,
          barcode: row.normalized.barcode,
          unitAssignments: row.normalized.unitId
            ? [
                {
                  unitId: row.normalized.unitId,
                  equivalence: 1,
                  price: row.normalized.price,
                  price2: row.normalized.price2,
                  price3: row.normalized.price3,
                  isBase: true,
                },
              ]
            : undefined,
        },
        importCache
      );

      const issues: ProductImportIssue[] = [...row.issues];
      // Count only durable opening-ledger entries. A product with zero (or
      // unmapped) opening stock needs no inventory mutation and must not make
      // the completion report claim that stock was recorded.
      let stockInitialized = false;
      if (row.normalized.tracksStock && row.normalized.stock > 0) {
        const baseUnit = created.unitAssignments.find(assignment => assignment.isBase);
        if (!baseUnit) {
          issues.push({ code: 'stock_failed', field: 'stock' });
        } else {
          try {
            await recordInventoryEntryForImport(ctx, {
              productId: created.id,
              unitId: baseUnit.unitId,
              mode: 'initial',
              quantity: row.normalized.stock,
              cost: row.normalized.cost,
              notes: `Launch import ${importId}`,
            });
            stockInitialized = true;
          } catch (error) {
            log.warn(
              {
                ...getSafeImportErrorMetadata(error),
                tenantId: ctx.tenantId,
                importId,
                rowNumber: row.rowNumber,
                productId: created.id,
              },
              'opening stock import failed'
            );
            issues.push({ code: 'stock_failed', field: 'stock' });
          }
        }
      }
      importedRows.push({
        rowNumber: row.rowNumber,
        productId: created.id,
        stockInitialized,
        issues,
      });
    } catch (error) {
      if (isConflictError(error)) {
        skippedRows.push({
          rowNumber: row.rowNumber,
          issues: [{ code: 'concurrent_duplicate', field: conflictField(error) }],
        });
        continue;
      }
      log.error(
        {
          ...getSafeImportErrorMetadata(error),
          tenantId: ctx.tenantId,
          importId,
          rowNumber: row.rowNumber,
        },
        'product import row failed'
      );
      failedRows.push({
        rowNumber: row.rowNumber,
        issues: [{ code: 'import_failed', field: 'sku' }],
      });
    }
  }

  const completedAt = new Date().toISOString();
  const skipped = skippedRows.length;
  const warnings = importedRows.reduce((count, row) => count + row.issues.length, 0);
  // Audit-chain writes read the current head before appending. Reserve the
  // SQLite writer up front so another import cannot make that read transaction
  // fail while upgrading to a write under normal multi-register contention.
  ctx.db.transaction(
    tx => {
      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'data_import.products',
        resourceType: 'data_import',
        resourceId: importId,
        after: {
          imported: importedRows.length,
          stockInitialized: importedRows.filter(row => row.stockInitialized).length,
          skipped,
          invalid: preview.summary.invalid,
          failed: failedRows.length,
        },
        metadata: {
          dataMode: input.dataMode,
          sourceFormat: getImportSourceFormat(input.sourceName),
          previewHash: input.previewHash,
          totalRows: preview.summary.total,
          warnings,
        },
      });
    },
    { behavior: 'immediate' }
  );

  return {
    dataMode: input.dataMode,
    importId,
    completedAt,
    summary: {
      total: preview.summary.total,
      imported: importedRows.length,
      stockInitialized: importedRows.filter(row => row.stockInitialized).length,
      skipped,
      invalid: preview.summary.invalid,
      failed: failedRows.length,
      warnings,
    },
    importedRows,
    skippedRows,
    failedRows,
  };
}
