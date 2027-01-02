/**
 * Country-scoped suggested tip policy for restaurant prechecks and checkout chips.
 *
 * Colombian Law 1935 of 2018 (Art. 3, Par. 1) caps establishment-suggested tips
 * at 10% of the service value; customers remain free to enter a higher voluntary
 * amount at checkout. Keeping presets, ceiling, and statute citation in one
 * policy prevents emitting a Law 1935 disclosure above 10%.
 */

export const DEFAULT_PRECHECK_TIP_PERCENT = 10;
export const COLOMBIA_MAX_SUGGESTED_TIP_PERCENT = 10;
export const DEFAULT_MAX_SUGGESTED_TIP_PERCENT = 100;

export const COLOMBIA_TIP_PRESETS = [0, 10] as const;
export const DEFAULT_TIP_PRESETS = [0, 10, 15] as const;

export interface RestaurantTipPolicy {
  readonly presets: readonly number[];
  readonly defaultPrecheckTipPercent: number;
  readonly maxSuggestedTipPercent: number;
  readonly citesColombianLaw1935: boolean;
}

const COLOMBIA_TIP_POLICY: RestaurantTipPolicy = {
  presets: COLOMBIA_TIP_PRESETS,
  defaultPrecheckTipPercent: DEFAULT_PRECHECK_TIP_PERCENT,
  maxSuggestedTipPercent: COLOMBIA_MAX_SUGGESTED_TIP_PERCENT,
  citesColombianLaw1935: true,
};

const DEFAULT_TIP_POLICY: RestaurantTipPolicy = {
  presets: DEFAULT_TIP_PRESETS,
  defaultPrecheckTipPercent: DEFAULT_PRECHECK_TIP_PERCENT,
  maxSuggestedTipPercent: DEFAULT_MAX_SUGGESTED_TIP_PERCENT,
  citesColombianLaw1935: false,
};

export function getRestaurantTipPolicy(countryCode?: string | null): RestaurantTipPolicy {
  const normalized = countryCode?.trim().toUpperCase();
  if (normalized === 'CO') {
    return COLOMBIA_TIP_POLICY;
  }
  return DEFAULT_TIP_POLICY;
}
