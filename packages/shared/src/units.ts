/** Physical dimensions shared by DB schema, services, and renderer forms. */
export const UNIT_DIMENSIONS = [
  'count',
  'mass',
  'volume',
  'length',
  'area',
  'time',
  'other',
] as const;

export type UnitDimension = (typeof UNIT_DIMENSIONS)[number];

/** Minimum allowed unit reference factor (e.g. 1e-6 g = 1 microgram). */
export const REFERENCE_FACTOR_MIN = 1e-6;

/** Maximum allowed unit reference factor (e.g. 1e9 g = 1,000 tonnes). */
export const REFERENCE_FACTOR_MAX = 1e9;

/** Commercial metric pound in Colombia (500 g). */
export const METRIC_POUND_GRAMS = 500;

/** UN/ECE Rec 20 international avoirdupois pound (`LBR`) in grams. */
export const AVOIRDUPOIS_POUND_GRAMS = 453.59237;

/** Tolerance for matching legacy avoirdupois pound factors (453.592 vs 453.59237 g). */
export const AVOIRDUPOIS_POUND_TOLERANCE_GRAMS = 0.5;

/** Countries where the commercial pound (`LB` / `Libra`) defaults to 500 g. */
export const METRIC_POUND_COUNTRIES: ReadonlySet<string> = new Set(['CO']);

/**
 * UN/ECE Rec 20 fallback code for un-mapped units ("one" / piece).
 */
export const DEFAULT_UNIT_STANDARD_CODE = 'C62';

export interface UnitStandard {
  dimension: UnitDimension;
  /** UN/ECE Rec 20 code, or null when the unit has no direct standard code (e.g., 500 g pound). */
  standardCode: string | null;
  /** Multiplier from this unit into its dimension's canonical reference unit. */
  referenceFactor: number;
}

export interface MetricPoundLocaleContext {
  countryCode?: string | null | undefined;
  currency?: string | null | undefined;
  isFallback?: boolean | undefined;
}

export interface FiscalUnitResolution {
  standardCode: string | null;
  fiscalFactor: number;
}

/**
 * True when the locale uses the 500 g commercial pound (Colombia, or an
 * unconfigured fallback COP tenant before country onboarding).
 */
export function usesMetricPound(localeContext?: MetricPoundLocaleContext | null): boolean {
  if (!localeContext) return false;
  const countryCode = localeContext.countryCode?.trim().toUpperCase() ?? '';
  if (METRIC_POUND_COUNTRIES.has(countryCode)) return true;
  const currency = localeContext.currency?.trim().toUpperCase() ?? '';
  return localeContext.isFallback === true && currency === 'COP';
}

/**
 * Normalize an abbreviation for catalog lookup: upper-case, strip accents
 * and any non-alphanumeric noise. `Ltº` -> `LT`, `m³` -> `M3`.
 */
export function normalizeUnitKey(abbreviation: string): string {
  return abbreviation
    .normalize('NFKD')
    .replace(/[\u0300-\u036f]/g, '')
    .toUpperCase()
    .replace(/[^A-Z0-9]/g, '');
}

const AVOIRDUPOIS_POUND_STANDARD: UnitStandard = {
  dimension: 'mass',
  standardCode: 'LBR',
  referenceFactor: AVOIRDUPOIS_POUND_GRAMS,
};

const METRIC_POUND_STANDARD: UnitStandard = {
  dimension: 'mass',
  standardCode: null,
  referenceFactor: METRIC_POUND_GRAMS,
};

const POUND_KEYS = new Set(['LB', 'LIBRA']);

const UNIT_CATALOG: Record<string, UnitStandard> = {
  // ---- count (reference: unit) ----
  UND: { dimension: 'count', standardCode: 'C62', referenceFactor: 1 },
  UN: { dimension: 'count', standardCode: 'C62', referenceFactor: 1 },
  UNID: { dimension: 'count', standardCode: 'C62', referenceFactor: 1 },
  UNIDAD: { dimension: 'count', standardCode: 'C62', referenceFactor: 1 },
  EA: { dimension: 'count', standardCode: 'H87', referenceFactor: 1 },
  PZA: { dimension: 'count', standardCode: 'H87', referenceFactor: 1 },
  PIEZA: { dimension: 'count', standardCode: 'H87', referenceFactor: 1 },
  DOC: { dimension: 'count', standardCode: 'DZN', referenceFactor: 12 },
  DOCENA: { dimension: 'count', standardCode: 'DZN', referenceFactor: 12 },
  PAR: { dimension: 'count', standardCode: 'PR', referenceFactor: 2 },
  PQTE: { dimension: 'count', standardCode: 'XPK', referenceFactor: 1 },
  PAQ: { dimension: 'count', standardCode: 'XPK', referenceFactor: 1 },
  PAQUETE: { dimension: 'count', standardCode: 'XPK', referenceFactor: 1 },
  CAJA: { dimension: 'count', standardCode: 'XBX', referenceFactor: 1 },
  BOX: { dimension: 'count', standardCode: 'XBX', referenceFactor: 1 },
  BULTO: { dimension: 'count', standardCode: 'XBG', referenceFactor: 1 },
  // ---- mass (reference: gram) ----
  GR: { dimension: 'mass', standardCode: 'GRM', referenceFactor: 1 },
  G: { dimension: 'mass', standardCode: 'GRM', referenceFactor: 1 },
  GRAMO: { dimension: 'mass', standardCode: 'GRM', referenceFactor: 1 },
  KG: { dimension: 'mass', standardCode: 'KGM', referenceFactor: 1000 },
  KGS: { dimension: 'mass', standardCode: 'KGM', referenceFactor: 1000 },
  KILO: { dimension: 'mass', standardCode: 'KGM', referenceFactor: 1000 },
  KILOGRAMO: { dimension: 'mass', standardCode: 'KGM', referenceFactor: 1000 },
  LB: AVOIRDUPOIS_POUND_STANDARD,
  LIBRA: AVOIRDUPOIS_POUND_STANDARD,
  LBI: AVOIRDUPOIS_POUND_STANDARD,
  LBINGLESA: AVOIRDUPOIS_POUND_STANDARD,
  LIBRAINGLESA: AVOIRDUPOIS_POUND_STANDARD,
  LBINT: AVOIRDUPOIS_POUND_STANDARD,
  LBINTERNACIONAL: AVOIRDUPOIS_POUND_STANDARD,
  LIBRAINTERNACIONAL: AVOIRDUPOIS_POUND_STANDARD,
  TON: { dimension: 'mass', standardCode: 'TNE', referenceFactor: 1_000_000 },
  // ---- volume (reference: millilitre) ----
  ML: { dimension: 'volume', standardCode: 'MLT', referenceFactor: 1 },
  MLL: { dimension: 'volume', standardCode: 'MLT', referenceFactor: 1 },
  LT: { dimension: 'volume', standardCode: 'LTR', referenceFactor: 1000 },
  L: { dimension: 'volume', standardCode: 'LTR', referenceFactor: 1000 },
  LITRO: { dimension: 'volume', standardCode: 'LTR', referenceFactor: 1000 },
  GAL: { dimension: 'volume', standardCode: 'GLL', referenceFactor: 3785.41 },
  GALON: { dimension: 'volume', standardCode: 'GLL', referenceFactor: 3785.41 },
  // ---- length (reference: metre) ----
  MTR: { dimension: 'length', standardCode: 'MTR', referenceFactor: 1 },
  M: { dimension: 'length', standardCode: 'MTR', referenceFactor: 1 },
  METRO: { dimension: 'length', standardCode: 'MTR', referenceFactor: 1 },
  CM: { dimension: 'length', standardCode: 'CMT', referenceFactor: 0.01 },
  MM: { dimension: 'length', standardCode: 'MMT', referenceFactor: 0.001 },
  // ---- area (reference: square metre) ----
  M2: { dimension: 'area', standardCode: 'MTK', referenceFactor: 1 },
};

/** Look up the full standard for an abbreviation, or null when unknown. */
export function lookupUnitStandard(
  abbreviation: string,
  localeContext?: MetricPoundLocaleContext | null
): UnitStandard | null {
  const key = normalizeUnitKey(abbreviation);
  if (POUND_KEYS.has(key) && usesMetricPound(localeContext)) {
    return METRIC_POUND_STANDARD;
  }
  return UNIT_CATALOG[key] ?? null;
}

/** Infer just the physical dimension for an abbreviation (null when unknown). */
export function inferUnitDimension(
  abbreviation: string,
  localeContext?: MetricPoundLocaleContext | null
): UnitDimension | null {
  return lookupUnitStandard(abbreviation, localeContext)?.dimension ?? null;
}

/**
 * Resolve the country-neutral fiscal `unitCode` for a unit row.
 * Prefers the explicit `standardCode` stored on the row, then the catalog by
 * abbreviation, then the piece fallback.
 */
export function resolveUnitStandardCode(unit: {
  standardCode?: string | null | undefined;
  abbreviation: string;
}): string {
  if (unit.standardCode && unit.standardCode.trim().length > 0) {
    return unit.standardCode.trim();
  }
  return lookupUnitStandard(unit.abbreviation)?.standardCode ?? DEFAULT_UNIT_STANDARD_CODE;
}

/**
 * True when every dimension in the set is compatible (ignoring null and count).
 */
export function dimensionsAreCoherent(
  dimensions: ReadonlyArray<UnitDimension | null | undefined>
): boolean {
  const meaningful = dimensions.filter((d): d is UnitDimension => d != null && d !== 'count');
  if (meaningful.length <= 1) {
    return true;
  }
  return meaningful.every(d => d === meaningful[0]);
}

const CATALOG_MASS_STANDARD_CODES: ReadonlySet<string> = new Set(['GRM', 'KGM', 'LBR', 'TNE']);

const STANDARD_CODE_CANONICAL_FACTORS: Readonly<
  Record<string, { factor: number; tolerance?: number }>
> = {
  // Exact count standards (packaging codes XPK/XBX/XBG have variable counts).
  C62: { factor: 1 },
  H87: { factor: 1 },
  DZN: { factor: 12 },
  PR: { factor: 2 },
  // Mass (reference: gram)
  GRM: { factor: 1 },
  KGM: { factor: 1000 },
  LBR: { factor: AVOIRDUPOIS_POUND_GRAMS, tolerance: AVOIRDUPOIS_POUND_TOLERANCE_GRAMS },
  TNE: { factor: 1_000_000 },
  // Volume (reference: millilitre)
  MLT: { factor: 1 },
  LTR: { factor: 1000 },
  GLL: { factor: 3785.41, tolerance: 0.05 },
  // Length (reference: metre)
  MTR: { factor: 1 },
  CMT: { factor: 0.01 },
  MMT: { factor: 0.001 },
  // Area (reference: square metre)
  MTK: { factor: 1 },
};

/**
 * True when `referenceFactor` matches the canonical factor of a catalog
 * UN/ECE Rec 20 standard code. Unknown or variable-pack codes return true.
 */
export function matchesStandardCodeFactor(standardCode: string, referenceFactor: number): boolean {
  if (!Number.isFinite(referenceFactor) || referenceFactor <= 0) return false;
  const entry = STANDARD_CODE_CANONICAL_FACTORS[standardCode.trim().toUpperCase()];
  if (!entry) return true;
  const tolerance = entry.tolerance ?? Math.max(1e-9, entry.factor * 1e-6);
  return Math.abs(referenceFactor - entry.factor) <= tolerance;
}

/** True when a gram factor matches the international avoirdupois pound within tolerance. */
export function isAvoirdupoisPoundFactor(referenceFactor: number): boolean {
  return matchesStandardCodeFactor('LBR', referenceFactor);
}

/**
 * True when a unit row is an active legacy LB/LIBRA unit in a metric-pound
 * locale that still uses the 453.592 g avoirdupois factor or has no factor yet.
 */
export function isLegacyAvoirdupoisPoundUnit(
  unit: {
    name: string;
    abbreviation: string;
    dimension?: UnitDimension | null | undefined;
    referenceFactor?: number | null | undefined;
    isActive?: boolean | null | undefined;
  },
  localeContext?: MetricPoundLocaleContext | null
): boolean {
  if (!usesMetricPound(localeContext)) return false;
  if (unit.isActive === false) return false;
  if (!POUND_KEYS.has(normalizeUnitKey(unit.abbreviation))) return false;
  if (/inglesa|internacional|avoirdupois|english/i.test(unit.name)) return false;
  if (unit.dimension != null && unit.dimension !== 'mass') return false;
  if (unit.referenceFactor == null) return true;
  return typeof unit.referenceFactor === 'number' && isAvoirdupoisPoundFactor(unit.referenceFactor);
}

/**
 * Resolve the UN/ECE Rec 20 fiscal unit code and scaling factor frozen at sale
 * creation time. Mass units with no direct standard code (such as the 500 g
 * Colombian pound) or a stale `LBR` code whose gram factor diverges from
 * 453.59237 g emit `KGM` (>= 100 g) or `GRM` (< 100 g) with scaled quantities.
 */
export function resolveFiscalUnitForLine(input: {
  dimension?: UnitDimension | null | undefined;
  standardCode?: string | null | undefined;
  referenceFactor?: number | null | undefined;
}): FiscalUnitResolution {
  const trimmedCode = input.standardCode?.trim() || null;
  const upperCode = trimmedCode?.toUpperCase() ?? null;
  const factor =
    typeof input.referenceFactor === 'number' &&
    Number.isFinite(input.referenceFactor) &&
    input.referenceFactor > 0
      ? input.referenceFactor
      : null;

  const isMismatchedMassCode =
    upperCode !== null &&
    factor !== null &&
    CATALOG_MASS_STANDARD_CODES.has(upperCode) &&
    !matchesStandardCodeFactor(upperCode, factor);
  const isUncodedCustomMass = input.dimension === 'mass' && upperCode === null && factor !== null;

  if (isMismatchedMassCode || isUncodedCustomMass) {
    if (factor >= 100) {
      return { standardCode: 'KGM', fiscalFactor: factor / 1000 };
    }
    return { standardCode: 'GRM', fiscalFactor: factor };
  }

  return { standardCode: trimmedCode, fiscalFactor: 1 };
}
