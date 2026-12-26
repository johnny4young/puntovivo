import { roundMoney } from './money.ts';

/**
 * Bounds and return-rate predicates for the loyalty program, shared by the
 * server persistence layer and the settings form so both evaluate the same
 * monetary rounding and confirmation thresholds.
 */

/** Smallest purchase amount per earned point accepted by the form and API. */
export const MIN_CURRENCY_PER_POINT = 0.01;

/** Largest purchase amount per earned point accepted by the form and API. */
export const MAX_CURRENCY_PER_POINT = 1_000_000_000;

/** Smallest earning multiplier (`1 / MAX_CURRENCY_PER_POINT`), rejecting subnormals that invert to Infinity. */
export const LOYALTY_MIN_POINTS_PER_UNIT = 1 / MAX_CURRENCY_PER_POINT;

/** Largest earning multiplier (`1 / MIN_CURRENCY_PER_POINT`). */
export const LOYALTY_MAX_POINTS_PER_UNIT = 1 / MIN_CURRENCY_PER_POINT;

/** Smallest redemption value a point may carry, in tenant currency. */
export const MIN_VALUE_PER_POINT = 0.01;

/** Largest redemption value a point may carry, in tenant currency. */
export const MAX_VALUE_PER_POINT = 1_000_000_000;

/** Return percentage above which enabling or editing active redemption requires explicit confirmation. */
export const HIGH_RETURN_CONFIRMATION_THRESHOLD_PERCENT = 10;

/** Historical default earning multiplier (1 point per 1,000 currency units). */
export const LEGACY_DEFAULT_POINTS_PER_UNIT = 0.001;

/** Historical default redemption value that produced 100% cashback with the default earning rate. */
export const LEGACY_DEFAULT_VALUE_PER_POINT = 1_000;

const RETURN_EPSILON = 1e-9;
const RATE_EPSILON = 1e-12;

/** Exact earning/redemption pair confirmed by the administrator for a high-return write. */
export interface ConfirmedLoyaltyRates {
  pointsPerUnit: number;
  valuePerPoint: number;
}

/** True when `value` is an earning multiplier both the form and the API accept. */
export function isValidPointsPerUnit(value: number): boolean {
  return (
    Number.isFinite(value) &&
    value >= LOYALTY_MIN_POINTS_PER_UNIT &&
    value <= LOYALTY_MAX_POINTS_PER_UNIT
  );
}

/** True when `value` is a currency-per-point earning threshold accepted by the form and API. */
export function isValidCurrencyPerPoint(value: number): boolean {
  return (
    Number.isFinite(value) && value >= MIN_CURRENCY_PER_POINT && value <= MAX_CURRENCY_PER_POINT
  );
}

/** True when `value` is a redemption rate both the form and the API accept. */
export function isValidValuePerPoint(value: number): boolean {
  return Number.isFinite(value) && value >= MIN_VALUE_PER_POINT && value <= MAX_VALUE_PER_POINT;
}

/**
 * Effective cashback percentage (`pointsPerUnit * roundMoney(valuePerPoint) * 100`).
 * Returns `null` when either rate is missing or outside valid bounds.
 */
export function calculateLoyaltyReturnPercent(
  pointsPerUnit: number,
  valuePerPoint: number | null
): number | null {
  if (
    valuePerPoint === null ||
    !isValidValuePerPoint(valuePerPoint) ||
    !isValidPointsPerUnit(pointsPerUnit)
  ) {
    return null;
  }
  return pointsPerUnit * roundMoney(valuePerPoint) * 100;
}

/**
 * True when `confirmed` matches the effective `(pointsPerUnit, valuePerPoint)` pair
 * being persisted, preventing a concurrent edit from escalating cashback past what was confirmed.
 */
export function matchesConfirmedLoyaltyRates(
  next: { pointsPerUnit: number; valuePerPoint: number | null },
  confirmed: ConfirmedLoyaltyRates | undefined
): boolean {
  if (
    !confirmed ||
    next.valuePerPoint === null ||
    !isValidPointsPerUnit(next.pointsPerUnit) ||
    !isValidValuePerPoint(next.valuePerPoint) ||
    !isValidPointsPerUnit(confirmed.pointsPerUnit) ||
    !isValidValuePerPoint(confirmed.valuePerPoint)
  ) {
    return false;
  }
  const rateTolerance = Math.max(1e-15, Math.abs(next.pointsPerUnit) * 1e-9);
  return (
    Math.abs(confirmed.pointsPerUnit - next.pointsPerUnit) <= rateTolerance &&
    roundMoney(confirmed.valuePerPoint) === roundMoney(next.valuePerPoint)
  );
}

/** True when the effective return exceeds the confirmation threshold (with IEEE 754 tolerance). */
export function isHighLoyaltyReturn(pointsPerUnit: number, valuePerPoint: number | null): boolean {
  const pct = calculateLoyaltyReturnPercent(pointsPerUnit, valuePerPoint);
  return pct !== null && pct > HIGH_RETURN_CONFIRMATION_THRESHOLD_PERCENT + RETURN_EPSILON;
}

/** True when a tenant still carries the historical 100% cashback default pair. */
export function isLegacyHundredPercentDefault(settings: {
  pointsPerUnit: number;
  valuePerPoint: number | null;
}): boolean {
  return (
    Math.abs(settings.pointsPerUnit - LEGACY_DEFAULT_POINTS_PER_UNIT) < RATE_EPSILON &&
    settings.valuePerPoint === LEGACY_DEFAULT_VALUE_PER_POINT
  );
}

/**
 * True when persisting `next` from `patch` requires explicit high-return confirmation.
 * Only gates writes while redemption will be active, and never blocks disabling writes.
 */
export function requiresHighLoyaltyReturnConfirmation(
  next: {
    pointsPerUnit: number;
    valuePerPoint: number | null;
    redemptionEnabled: boolean;
  },
  patch: {
    enabled?: boolean;
    pointsPerUnit?: number;
    redemptionEnabled?: boolean;
    valuePerPoint?: number | null;
  }
): boolean {
  if (!next.redemptionEnabled || !isHighLoyaltyReturn(next.pointsPerUnit, next.valuePerPoint)) {
    return false;
  }
  return (
    patch.pointsPerUnit !== undefined ||
    patch.valuePerPoint !== undefined ||
    patch.redemptionEnabled === true ||
    patch.enabled === true
  );
}

/**
 * True when flipping redemption on while inheriting a stored 1,000 value per point
 * without explicitly setting `valuePerPoint` in the same write.
 */
export function requiresLegacyRedemptionValueConfirmation(
  current: { redemptionEnabled: boolean },
  next: { redemptionEnabled: boolean; valuePerPoint: number | null },
  patch: { valuePerPoint?: number | null }
): boolean {
  return (
    !current.redemptionEnabled &&
    next.redemptionEnabled &&
    patch.valuePerPoint === undefined &&
    next.valuePerPoint === LEGACY_DEFAULT_VALUE_PER_POINT
  );
}
