/**
 * Unit standards catalog (Auditoría 2026-07 — units foundation).
 */
import { describe, it, expect } from 'vitest';
import {
  DEFAULT_UNIT_STANDARD_CODE,
  dimensionsAreCoherent,
  inferUnitDimension,
  lookupUnitStandard,
  normalizeUnitKey,
  resolveUnitStandardCode,
} from '../services/units/unit-standards.js';

describe('normalizeUnitKey', () => {
  it('upper-cases, folds superscripts/accents, strips non-alphanumerics', () => {
    expect(normalizeUnitKey('kg')).toBe('KG');
    expect(normalizeUnitKey('Kg.')).toBe('KG');
    expect(normalizeUnitKey('m²')).toBe('M2');
    expect(normalizeUnitKey('m³')).toBe('M3');
    expect(normalizeUnitKey(' Und. ')).toBe('UND');
  });
});

describe('lookupUnitStandard / inferUnitDimension', () => {
  it('maps common LatAm units to the right dimension + Rec 20 code', () => {
    expect(lookupUnitStandard('KG')).toEqual({
      dimension: 'mass',
      standardCode: 'KGM',
      referenceFactor: 1000,
    });
    expect(lookupUnitStandard('gr')).toEqual({
      dimension: 'mass',
      standardCode: 'GRM',
      referenceFactor: 1,
    });
    expect(lookupUnitStandard('LT')?.standardCode).toBe('LTR');
    expect(lookupUnitStandard('und')?.standardCode).toBe('C62');
    expect(inferUnitDimension('metro')).toBe('length');
  });

  it('folds aliases onto the same entry (Kilo == KG)', () => {
    expect(lookupUnitStandard('Kilo')).toEqual(lookupUnitStandard('KG'));
  });

  it('returns null for unknown units (best-effort, never throws)', () => {
    expect(lookupUnitStandard('ZZZ')).toBeNull();
    expect(inferUnitDimension('ZZZ')).toBeNull();
  });

  it('reference factors convert within a dimension (1 kg = 1000 g)', () => {
    const kg = lookupUnitStandard('KG')!;
    const gr = lookupUnitStandard('GR')!;
    // 2 kg expressed in grams via reference factors.
    expect((2 * kg.referenceFactor) / gr.referenceFactor).toBe(2000);
  });

  it('reconoce MT, plurales en español y códigos UN/ECE Rec 20', () => {
    expect(lookupUnitStandard('MT')).toEqual({
      dimension: 'length',
      standardCode: 'MTR',
      referenceFactor: 1,
    });
    expect(inferUnitDimension('GRAMOS')).toBe('mass');
    expect(inferUnitDimension('KILOGRAMOS')).toBe('mass');
    expect(inferUnitDimension('LIBRAS')).toBe('mass');
    expect(inferUnitDimension('LITROS')).toBe('volume');
    expect(inferUnitDimension('METROS')).toBe('length');
    expect(inferUnitDimension('MILILITROS')).toBe('volume');
    expect(inferUnitDimension('CENTÍMETROS')).toBe('length');

    expect(lookupUnitStandard('GRM')).toEqual(lookupUnitStandard('GR'));
    expect(lookupUnitStandard('KGM')).toEqual(lookupUnitStandard('KG'));
    expect(lookupUnitStandard('LBR')).toEqual(lookupUnitStandard('LB'));
    expect(lookupUnitStandard('LTR')).toEqual(lookupUnitStandard('LT'));
    expect(lookupUnitStandard('MLT')).toEqual(lookupUnitStandard('ML'));
    expect(lookupUnitStandard('CMT')).toEqual(lookupUnitStandard('CM'));
  });

  it('reconoce nombres y plurales en inglés de unidades de masa, volumen y longitud', () => {
    expect(inferUnitDimension('Kilogram')).toBe('mass');
    expect(inferUnitDimension('Kilograms')).toBe('mass');
    expect(inferUnitDimension('Kilos')).toBe('mass');
    expect(inferUnitDimension('Gram')).toBe('mass');
    expect(inferUnitDimension('Grams')).toBe('mass');
    expect(inferUnitDimension('Pound')).toBe('mass');
    expect(inferUnitDimension('Pounds')).toBe('mass');
    expect(inferUnitDimension('Liter')).toBe('volume');
    expect(inferUnitDimension('Liters')).toBe('volume');
    expect(inferUnitDimension('Litre')).toBe('volume');
    expect(inferUnitDimension('Milliliter')).toBe('volume');
    expect(inferUnitDimension('Milliliters')).toBe('volume');
    expect(inferUnitDimension('Meter')).toBe('length');
    expect(inferUnitDimension('Meters')).toBe('length');
    expect(inferUnitDimension('Metre')).toBe('length');
    expect(inferUnitDimension('Centimeter')).toBe('length');
    expect(inferUnitDimension('Centimeters')).toBe('length');
    expect(inferUnitDimension('LBS')).toBe('mass');
    expect(inferUnitDimension('TNE')).toBe('mass');
    expect(inferUnitDimension('TONS')).toBe('mass');
    expect(inferUnitDimension('TONNE')).toBe('mass');
    expect(inferUnitDimension('TONELADA')).toBe('mass');
    expect(inferUnitDimension('GLL')).toBe('volume');
    expect(inferUnitDimension('GALLON')).toBe('volume');
    expect(inferUnitDimension('GALLONS')).toBe('volume');
    expect(inferUnitDimension('GALONES')).toBe('volume');
    expect(inferUnitDimension('MMT')).toBe('length');
    expect(inferUnitDimension('MILLIMETER')).toBe('length');
    expect(inferUnitDimension('MILLIMETERS')).toBe('length');
    expect(inferUnitDimension('MILIMETRO')).toBe('length');
    expect(inferUnitDimension('MILIMETROS')).toBe('length');
  });
});

describe('resolveUnitStandardCode (fiscal hook)', () => {
  it('prefers the explicit stored code', () => {
    expect(resolveUnitStandardCode({ standardCode: 'KGM', abbreviation: 'anything' })).toBe('KGM');
  });

  it('falls back to the catalog by abbreviation', () => {
    expect(resolveUnitStandardCode({ standardCode: null, abbreviation: 'LT' })).toBe('LTR');
  });

  it('falls back to the piece code when everything is unknown (never empty)', () => {
    expect(resolveUnitStandardCode({ standardCode: null, abbreviation: 'ZZZ' })).toBe(
      DEFAULT_UNIT_STANDARD_CODE
    );
    expect(resolveUnitStandardCode({ abbreviation: '' })).toBe(DEFAULT_UNIT_STANDARD_CODE);
  });

  it('ignores a blank stored code', () => {
    expect(resolveUnitStandardCode({ standardCode: '   ', abbreviation: 'KG' })).toBe('KGM');
  });
});

describe('dimensionsAreCoherent', () => {
  it('accepts a single dimension, nulls, and count mixed in', () => {
    expect(dimensionsAreCoherent(['mass'])).toBe(true);
    expect(dimensionsAreCoherent(['mass', 'mass'])).toBe(true);
    expect(dimensionsAreCoherent(['mass', null, 'count'])).toBe(true);
    expect(dimensionsAreCoherent([])).toBe(true);
  });

  it('rejects mixing incompatible physical dimensions (mass + length)', () => {
    expect(dimensionsAreCoherent(['mass', 'length'])).toBe(false);
    expect(dimensionsAreCoherent(['volume', 'mass'])).toBe(false);
  });
});
