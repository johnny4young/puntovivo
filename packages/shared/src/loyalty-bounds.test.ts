import assert from 'node:assert/strict';
import test from 'node:test';

import {
  calculateLoyaltyReturnPercent,
  HIGH_RETURN_CONFIRMATION_THRESHOLD_PERCENT,
  isHighLoyaltyReturn,
  isLegacyHundredPercentDefault,
  isValidCurrencyPerPoint,
  isValidPointsPerUnit,
  isValidValuePerPoint,
  LEGACY_DEFAULT_POINTS_PER_UNIT,
  LEGACY_DEFAULT_VALUE_PER_POINT,
  LOYALTY_MAX_POINTS_PER_UNIT,
  LOYALTY_MIN_POINTS_PER_UNIT,
  matchesConfirmedLoyaltyRates,
  MAX_CURRENCY_PER_POINT,
  MAX_VALUE_PER_POINT,
  MIN_CURRENCY_PER_POINT,
  MIN_VALUE_PER_POINT,
  requiresHighLoyaltyReturnConfirmation,
  requiresLegacyRedemptionValueConfirmation,
} from './loyalty-bounds.ts';

/**
 * The redemption-rate bounds are shared precisely so the settings form, the
 * tRPC input schema and the settings normalizer cannot disagree. These cases
 * pin the edges; each consumer's own suite pins that it calls this.
 */

test('accepts both inclusive edges and an ordinary value between them', () => {
  assert.equal(isValidValuePerPoint(MIN_VALUE_PER_POINT), true);
  assert.equal(isValidValuePerPoint(MAX_VALUE_PER_POINT), true);
  assert.equal(isValidValuePerPoint(1000), true);
});

test('rejects a sub-cent rate, which is the case the form used to allow', () => {
  // 0.001 rendered a preview and enabled Save, then the mutation refused it.
  assert.equal(isValidValuePerPoint(0.001), false);
  assert.equal(isValidValuePerPoint(0), false);
  assert.equal(isValidValuePerPoint(-1), false);
});

test('rejects an oversized rate and every non-finite input', () => {
  assert.equal(isValidValuePerPoint(MAX_VALUE_PER_POINT + 1), false);
  assert.equal(isValidValuePerPoint(Number.POSITIVE_INFINITY), false);
  assert.equal(isValidValuePerPoint(Number.NaN), false);
});

test('keeps the floor at a cent, because the value is money', () => {
  // Below a cent the stored amount rounds to zero and a point silently
  // becomes worth nothing. If this constant moves, that has to be a choice.
  assert.equal(MIN_VALUE_PER_POINT, 0.01);
});

test('calcula el porcentaje de retorno usando roundMoney sobre el valor por punto', () => {
  assert.equal(calculateLoyaltyReturnPercent(0.001, 10), 1);
  assert.equal(calculateLoyaltyReturnPercent(0.001, 100), 10);
  // 0.105 se redondea monetariamente a 0.11 → (1 / 1.05) * 0.11 * 100 ≈ 10.476...
  assert.ok(
    Math.abs((calculateLoyaltyReturnPercent(1 / 1.05, 0.105) ?? 0) - (0.11 / 1.05) * 100) < 1e-9
  );
  assert.equal(calculateLoyaltyReturnPercent(0.001, null), null);
  assert.equal(calculateLoyaltyReturnPercent(0.001, 0), null);
  assert.equal(calculateLoyaltyReturnPercent(0.001, 0.001), null);
  assert.equal(calculateLoyaltyReturnPercent(0, 10), null);
  assert.equal(calculateLoyaltyReturnPercent(Number.NaN, 10), null);
});

test('marca retorno alto solo por encima del 10 % con tolerancia IEEE 754', () => {
  assert.equal(HIGH_RETURN_CONFIRMATION_THRESHOLD_PERCENT, 10);
  assert.equal(isHighLoyaltyReturn(0.001, 100), false);
  // 1/300 * 30 * 100 = 10.000000000000002 en punto flotante; exacto 10 % no debe disparar alerta
  assert.equal(isHighLoyaltyReturn(1 / 300, 30), false);
  assert.equal(isHighLoyaltyReturn(0.001, 100.01), true);
  assert.equal(isHighLoyaltyReturn(1 / 1.05, 0.105), true);
  assert.equal(isHighLoyaltyReturn(0.001, null), false);
});

test('detecta la configuración heredada de retorno del 100 %', () => {
  assert.equal(
    isLegacyHundredPercentDefault({
      pointsPerUnit: LEGACY_DEFAULT_POINTS_PER_UNIT,
      valuePerPoint: LEGACY_DEFAULT_VALUE_PER_POINT,
    }),
    true
  );
  assert.equal(isLegacyHundredPercentDefault({ pointsPerUnit: 0.001, valuePerPoint: 10 }), false);
  assert.equal(isLegacyHundredPercentDefault({ pointsPerUnit: 0.001, valuePerPoint: null }), false);
  assert.equal(
    isLegacyHundredPercentDefault({ pointsPerUnit: 0.0005, valuePerPoint: 1000 }),
    false
  );
});

test('exige confirmación de retorno alto solo con redención activa y sin bloquear desactivaciones', () => {
  assert.equal(
    requiresHighLoyaltyReturnConfirmation(
      { pointsPerUnit: 0.001, valuePerPoint: 200, redemptionEnabled: true },
      { valuePerPoint: 200 }
    ),
    true
  );
  assert.equal(
    requiresHighLoyaltyReturnConfirmation(
      { pointsPerUnit: 0.001, valuePerPoint: 200, redemptionEnabled: true },
      { redemptionEnabled: true }
    ),
    true
  );
  assert.equal(
    requiresHighLoyaltyReturnConfirmation(
      { pointsPerUnit: 0.001, valuePerPoint: 200, redemptionEnabled: true },
      { enabled: true }
    ),
    true
  );
  // Con redención apagada, preparar tasa o valor no pide confirmación todavía
  assert.equal(
    requiresHighLoyaltyReturnConfirmation(
      { pointsPerUnit: 0.001, valuePerPoint: 1000, redemptionEnabled: false },
      { pointsPerUnit: 0.002 }
    ),
    false
  );
  // Apagar el programa o la redención nunca se bloquea
  assert.equal(
    requiresHighLoyaltyReturnConfirmation(
      { pointsPerUnit: 0.001, valuePerPoint: 1000, redemptionEnabled: true },
      { enabled: false }
    ),
    false
  );
  assert.equal(
    requiresHighLoyaltyReturnConfirmation(
      { pointsPerUnit: 0.001, valuePerPoint: 1000, redemptionEnabled: false },
      { redemptionEnabled: false }
    ),
    false
  );
});

test('exige confirmación al activar redención con valor heredado de 1000 no modificado en el parche', () => {
  assert.equal(
    requiresLegacyRedemptionValueConfirmation(
      { redemptionEnabled: false },
      { redemptionEnabled: true, valuePerPoint: 1000 },
      { redemptionEnabled: true }
    ),
    true
  );
  // Si el parche envía explícitamente valuePerPoint, no aplica este guard específico
  assert.equal(
    requiresLegacyRedemptionValueConfirmation(
      { redemptionEnabled: false },
      { redemptionEnabled: true, valuePerPoint: 1000 },
      { redemptionEnabled: true, valuePerPoint: 1000 }
    ),
    false
  );
  // Si ya estaba activa o tiene otro valor, no aplica
  assert.equal(
    requiresLegacyRedemptionValueConfirmation(
      { redemptionEnabled: true },
      { redemptionEnabled: true, valuePerPoint: 1000 },
      {}
    ),
    false
  );
  assert.equal(
    requiresLegacyRedemptionValueConfirmation(
      { redemptionEnabled: false },
      { redemptionEnabled: true, valuePerPoint: 50 },
      { redemptionEnabled: true }
    ),
    false
  );
});

test('alinea los límites compartidos de pointsPerUnit y compra por punto rechazando subnormales', () => {
  assert.equal(MIN_CURRENCY_PER_POINT, 0.01);
  assert.equal(MAX_CURRENCY_PER_POINT, 1_000_000_000);
  assert.equal(LOYALTY_MIN_POINTS_PER_UNIT, 1e-9);
  assert.equal(LOYALTY_MAX_POINTS_PER_UNIT, 100);

  assert.equal(isValidPointsPerUnit(LOYALTY_MIN_POINTS_PER_UNIT), true);
  assert.equal(isValidPointsPerUnit(2), true);
  assert.equal(isValidPointsPerUnit(LOYALTY_MAX_POINTS_PER_UNIT), true);
  assert.equal(isValidPointsPerUnit(5e-324), false);
  assert.equal(isValidPointsPerUnit(0), false);
  assert.equal(isValidPointsPerUnit(LOYALTY_MAX_POINTS_PER_UNIT + 1), false);

  assert.equal(isValidCurrencyPerPoint(MIN_CURRENCY_PER_POINT), true);
  assert.equal(isValidCurrencyPerPoint(0.5), true);
  assert.equal(isValidCurrencyPerPoint(MAX_CURRENCY_PER_POINT), true);
  assert.equal(isValidCurrencyPerPoint(0.005), false);
  assert.equal(isValidCurrencyPerPoint(MAX_CURRENCY_PER_POINT + 1), false);
  assert.equal(isValidCurrencyPerPoint(Number.POSITIVE_INFINITY), false);

  assert.equal(calculateLoyaltyReturnPercent(5e-324, 10), null);
});

test('valida que la confirmación de retorno alto coincida con el par efectivo exacto', () => {
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: 0.001, valuePerPoint: 101 },
      { pointsPerUnit: 0.001, valuePerPoint: 101 }
    ),
    true
  );
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: 1 / 1.05, valuePerPoint: 0.11 },
      { pointsPerUnit: 1 / 1.05, valuePerPoint: 0.105 }
    ),
    true
  );
  // Escalamiento concurrente en pointsPerUnit o valuePerPoint debe rechazarse
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: 1, valuePerPoint: 101 },
      { pointsPerUnit: 0.001, valuePerPoint: 101 }
    ),
    false
  );
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: 0.001, valuePerPoint: 10_000 },
      { pointsPerUnit: 0.001, valuePerPoint: 150 }
    ),
    false
  );
  assert.equal(
    matchesConfirmedLoyaltyRates({ pointsPerUnit: 0.001, valuePerPoint: 101 }, undefined),
    false
  );
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: 0.001, valuePerPoint: null },
      { pointsPerUnit: 0.001, valuePerPoint: 101 }
    ),
    false
  );
  // Valores fuera de rango o no finitos en next nunca deben coincidir
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: Number.POSITIVE_INFINITY, valuePerPoint: 10 },
      { pointsPerUnit: 1, valuePerPoint: 10 }
    ),
    false
  );
  assert.equal(
    matchesConfirmedLoyaltyRates(
      { pointsPerUnit: 0.001, valuePerPoint: MAX_VALUE_PER_POINT + 0.004 },
      { pointsPerUnit: 0.001, valuePerPoint: MAX_VALUE_PER_POINT }
    ),
    false
  );
});
