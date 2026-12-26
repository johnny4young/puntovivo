import type { Unit, UnitDimension } from '@/types';

export interface UnitFormValues {
  name: string;
  abbreviation: string;
  dimension: UnitDimension | '';
  standardCode: string;
  referenceFactor: string;
  isActive: boolean;
}

const defaultValues: UnitFormValues = {
  name: '',
  abbreviation: '',
  dimension: '',
  standardCode: '',
  referenceFactor: '',
  isActive: true,
};

/** Canonical reference symbol per physical dimension (mass -> g, volume -> ml, etc.). */
export const REFERENCE_SYMBOL_BY_DIMENSION: Readonly<Partial<Record<UnitDimension, string>>> = {
  mass: 'g',
  volume: 'ml',
  length: 'm',
  area: 'm²',
  count: 'und',
};

/** Dimensions that display a physical reference equivalence in the Units table and form. */
export const PHYSICAL_EQUIVALENCE_DIMENSIONS: ReadonlySet<UnitDimension> = new Set([
  'mass',
  'volume',
  'length',
  'area',
]);

export function formatReferenceFactor(value: number, locale: string): string {
  return new Intl.NumberFormat(locale, {
    minimumFractionDigits: 0,
    maximumFractionDigits: 3,
  }).format(value);
}

export function formatReferenceEquivalence(
  dimension: UnitDimension | null | undefined,
  referenceFactor: number | null | undefined,
  locale: string
): string | null {
  if (!dimension || !PHYSICAL_EQUIVALENCE_DIMENSIONS.has(dimension)) return null;
  if (
    typeof referenceFactor !== 'number' ||
    !Number.isFinite(referenceFactor) ||
    referenceFactor <= 0
  ) {
    return null;
  }
  const symbol = REFERENCE_SYMBOL_BY_DIMENSION[dimension];
  if (!symbol) return null;
  return `${formatReferenceFactor(referenceFactor, locale)} ${symbol}`;
}

export function createUnitFormValues(unit: Unit | null): UnitFormValues {
  if (!unit) return defaultValues;

  return {
    name: unit.name,
    abbreviation: unit.abbreviation,
    dimension: unit.dimension ?? '',
    standardCode: unit.standardCode ?? '',
    referenceFactor: unit.referenceFactor != null ? String(unit.referenceFactor) : '',
    isActive: unit.isActive,
  };
}

export function hasAdvancedUnitData(unit: Unit | null): boolean {
  if (!unit) return false;
  const values = createUnitFormValues(unit);
  return Boolean(
    values.dimension || values.standardCode || values.referenceFactor || !values.isActive
  );
}
