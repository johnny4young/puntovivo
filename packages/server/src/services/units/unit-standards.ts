/**
 * Unit-of-measure standards catalog.
 *
 * Re-exported from `@puntovivo/shared/units` so server services, routers, and
 * web forms share one source of truth for country-aware pound defaults,
 * UN/ECE Rec 20 codes, and fiscal mass conversion.
 *
 * @module services/units/unit-standards
 */

export {
  AVOIRDUPOIS_POUND_GRAMS,
  AVOIRDUPOIS_POUND_TOLERANCE_GRAMS,
  DEFAULT_UNIT_STANDARD_CODE,
  METRIC_POUND_COUNTRIES,
  METRIC_POUND_GRAMS,
  REFERENCE_FACTOR_MAX,
  REFERENCE_FACTOR_MIN,
  UNIT_DIMENSIONS,
  dimensionsAreCoherent,
  inferUnitDimension,
  isAvoirdupoisPoundFactor,
  isLegacyAvoirdupoisPoundUnit,
  lookupUnitStandard,
  matchesStandardCodeFactor,
  normalizeUnitKey,
  resolveFiscalUnitForLine,
  resolveUnitStandardCode,
  usesMetricPound,
  type FiscalUnitResolution,
  type MetricPoundLocaleContext,
  type UnitDimension,
  type UnitStandard,
} from '@puntovivo/shared/units';
