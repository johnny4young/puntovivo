import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  AVOIRDUPOIS_POUND_GRAMS,
  DEFAULT_UNIT_STANDARD_CODE,
  METRIC_POUND_GRAMS,
  isLegacyAvoirdupoisPoundUnit,
  lookupUnitStandard,
  resolveFiscalUnitForLine,
  resolveUnitStandardCode,
  usesMetricPound,
} from './units.ts';

describe('usesMetricPound', () => {
  it('activa la libra métrica de 500 g en Colombia y en el respaldo COP sin configurar', () => {
    assert.equal(usesMetricPound({ countryCode: 'CO', currency: 'COP', isFallback: false }), true);
    assert.equal(usesMetricPound({ countryCode: 'co', currency: 'USD', isFallback: false }), true);
    assert.equal(usesMetricPound({ countryCode: 'US', currency: 'COP', isFallback: true }), true);
  });

  it('mantiene la libra internacional en otros países y en US con COP configurado explícitamente', () => {
    assert.equal(usesMetricPound({ countryCode: 'US', currency: 'COP', isFallback: false }), false);
    assert.equal(usesMetricPound({ countryCode: 'MX', currency: 'MXN', isFallback: false }), false);
    assert.equal(usesMetricPound({ countryCode: 'CL', currency: 'CLP', isFallback: false }), false);
    assert.equal(usesMetricPound({ countryCode: 'US', currency: 'USD', isFallback: true }), false);
    assert.equal(usesMetricPound(undefined), false);
  });
});

describe('lookupUnitStandard', () => {
  it('resuelve LB y LIBRA a 500 g sin código LBR en Colombia y en respaldo COP', () => {
    for (const abbr of ['LB', 'lb', 'LIBRA', 'Libra']) {
      assert.deepEqual(lookupUnitStandard(abbr, { countryCode: 'CO' }), {
        dimension: 'mass',
        standardCode: null,
        referenceFactor: METRIC_POUND_GRAMS,
      });
      assert.deepEqual(
        lookupUnitStandard(abbr, { countryCode: 'US', currency: 'COP', isFallback: true }),
        {
          dimension: 'mass',
          standardCode: null,
          referenceFactor: METRIC_POUND_GRAMS,
        }
      );
    }
  });

  it('resuelve LB y LIBRA a 453.59237 g y LBR fuera de Colombia o sin contexto', () => {
    for (const ctx of [
      undefined,
      { countryCode: 'MX', currency: 'MXN', isFallback: false },
      { countryCode: 'CL', currency: 'CLP', isFallback: false },
      { countryCode: 'US', currency: 'COP', isFallback: false },
    ]) {
      assert.deepEqual(lookupUnitStandard('LB', ctx), {
        dimension: 'mass',
        standardCode: 'LBR',
        referenceFactor: AVOIRDUPOIS_POUND_GRAMS,
      });
    }
  });

  it('resuelve alias de libra inglesa siempre a 453.59237 g y LBR incluso en Colombia', () => {
    for (const alias of [
      'LBI',
      'LBINGLESA',
      'LIBRAINGLESA',
      'LBINT',
      'LBINTERNACIONAL',
      'LIBRAINTERNACIONAL',
    ]) {
      assert.deepEqual(lookupUnitStandard(alias, { countryCode: 'CO', currency: 'COP' }), {
        dimension: 'mass',
        standardCode: 'LBR',
        referenceFactor: AVOIRDUPOIS_POUND_GRAMS,
      });
    }
  });

  it('mantiene resolveUnitStandardCode neutral por país con respaldo C62', () => {
    assert.equal(resolveUnitStandardCode({ abbreviation: 'LB', standardCode: null }), 'LBR');
    assert.equal(
      resolveUnitStandardCode({ abbreviation: 'CUSTOM', standardCode: null }),
      DEFAULT_UNIT_STANDARD_CODE
    );
  });
});

describe('resolveFiscalUnitForLine', () => {
  it('convierte una libra de 500 g con código nulo o LBR obsoleto a 0.5 KGM', () => {
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: null, referenceFactor: 500 }),
      { standardCode: 'KGM', fiscalFactor: 0.5 }
    );
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: 'LBR', referenceFactor: 500 }),
      { standardCode: 'KGM', fiscalFactor: 0.5 }
    );
  });

  it('usa KGM para masas personalizadas >= 100 g y GRM para masas < 100 g', () => {
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: null, referenceFactor: 250 }),
      { standardCode: 'KGM', fiscalFactor: 0.25 }
    );
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: null, referenceFactor: 0.25 }),
      { standardCode: 'GRM', fiscalFactor: 0.25 }
    );
  });

  it('conserva LBR sin escalar cuando el factor corresponde a la libra avoirdupois', () => {
    assert.deepEqual(
      resolveFiscalUnitForLine({
        dimension: 'mass',
        standardCode: 'LBR',
        referenceFactor: AVOIRDUPOIS_POUND_GRAMS,
      }),
      { standardCode: 'LBR', fiscalFactor: 1 }
    );
    assert.deepEqual(
      resolveFiscalUnitForLine({
        dimension: 'mass',
        standardCode: 'LBR',
        referenceFactor: 453.592,
      }),
      { standardCode: 'LBR', fiscalFactor: 1 }
    );
  });

  it('convierte códigos de masa estándar inconsistentes (KGM/GRM/TNE) cuyo factor diverge', () => {
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: 'KGM', referenceFactor: 500 }),
      { standardCode: 'KGM', fiscalFactor: 0.5 }
    );
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: 'GRM', referenceFactor: 250 }),
      { standardCode: 'KGM', fiscalFactor: 0.25 }
    );
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: 'TNE', referenceFactor: 50 }),
      { standardCode: 'GRM', fiscalFactor: 50 }
    );
    assert.deepEqual(
      resolveFiscalUnitForLine({ dimension: 'mass', standardCode: 'KGM', referenceFactor: 1000 }),
      { standardCode: 'KGM', fiscalFactor: 1 }
    );
  });
});

describe('isLegacyAvoirdupoisPoundUnit', () => {
  const coLocale = { countryCode: 'CO', currency: 'COP', isFallback: false };
  const fallbackCopLocale = { countryCode: 'US', currency: 'COP', isFallback: true };

  it('detecta LB/LIBRA heredadas en 453.592 g o sin factor en Colombia y respaldo COP', () => {
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LB',
          dimension: 'mass',
          referenceFactor: 453.59237,
          isActive: true,
        },
        coLocale
      ),
      true
    );
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LIBRA',
          dimension: null,
          referenceFactor: null,
          isActive: true,
        },
        fallbackCopLocale
      ),
      true
    );
  });

  it('no marca libras en 500 g, inactivas, libras inglesas ni otros países', () => {
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LB',
          dimension: 'mass',
          referenceFactor: 500,
          isActive: true,
        },
        coLocale
      ),
      false
    );
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra inglesa',
          abbreviation: 'LB',
          dimension: 'mass',
          referenceFactor: 453.59237,
          isActive: true,
        },
        coLocale
      ),
      false
    );
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LBI',
          dimension: 'mass',
          referenceFactor: 453.59237,
          isActive: true,
        },
        coLocale
      ),
      false
    );
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LB',
          dimension: 'mass',
          referenceFactor: 453.59237,
          isActive: false,
        },
        coLocale
      ),
      false
    );
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LB',
          dimension: 'mass',
          referenceFactor: 453.59237,
          isActive: true,
        },
        { countryCode: 'MX', currency: 'MXN', isFallback: false }
      ),
      false
    );
    assert.equal(
      isLegacyAvoirdupoisPoundUnit(
        {
          name: 'Libra',
          abbreviation: 'LB',
          dimension: 'mass',
          referenceFactor: 453.59237,
          isActive: true,
        },
        { countryCode: 'US', currency: 'COP', isFallback: false }
      ),
      false
    );
  });
});
