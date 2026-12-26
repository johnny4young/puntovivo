import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  COLOMBIA_MAX_SUGGESTED_TIP_PERCENT,
  COLOMBIA_TIP_PRESETS,
  DEFAULT_MAX_SUGGESTED_TIP_PERCENT,
  DEFAULT_PRECHECK_TIP_PERCENT,
  DEFAULT_TIP_PRESETS,
  getRestaurantTipPolicy,
} from './restaurant-tip-policy.ts';

describe('getRestaurantTipPolicy', () => {
  it('limita los presets y el tope sugerido al 10 % en Colombia con Ley 1935', () => {
    for (const rawCountry of ['CO', 'co', '  co  ', 'Co']) {
      const policy = getRestaurantTipPolicy(rawCountry);
      assert.deepEqual(policy.presets, [0, 10]);
      assert.deepEqual(policy.presets, COLOMBIA_TIP_PRESETS);
      assert.equal(policy.defaultPrecheckTipPercent, 10);
      assert.equal(policy.maxSuggestedTipPercent, 10);
      assert.equal(policy.maxSuggestedTipPercent, COLOMBIA_MAX_SUGGESTED_TIP_PERCENT);
      assert.equal(policy.citesColombianLaw1935, true);
    }
  });

  it('mantiene 0 %, 10 % y 15 % con tope del 100 % fuera de Colombia', () => {
    for (const rawCountry of ['CL', 'MX', 'US', 'PE', '', '   ', null, undefined]) {
      const policy = getRestaurantTipPolicy(rawCountry);
      assert.deepEqual(policy.presets, [0, 10, 15]);
      assert.deepEqual(policy.presets, DEFAULT_TIP_PRESETS);
      assert.equal(policy.defaultPrecheckTipPercent, DEFAULT_PRECHECK_TIP_PERCENT);
      assert.equal(policy.maxSuggestedTipPercent, 100);
      assert.equal(policy.maxSuggestedTipPercent, DEFAULT_MAX_SUGGESTED_TIP_PERCENT);
      assert.equal(policy.citesColombianLaw1935, false);
    }
  });

  it('garantiza la invariante: todo preset cabe en el tope y la cita de Ley 1935 nunca supera el 10 %', () => {
    const sampleCountries = ['CO', 'co', 'CL', 'MX', 'US', 'AR', 'EC', 'PE', null, undefined, ''];
    for (const country of sampleCountries) {
      const policy = getRestaurantTipPolicy(country);
      assert.ok(
        policy.defaultPrecheckTipPercent >= 0 &&
          policy.defaultPrecheckTipPercent <= policy.maxSuggestedTipPercent,
        `default out of bounds for ${String(country)}`
      );
      for (const preset of policy.presets) {
        assert.ok(
          preset >= 0 && preset <= policy.maxSuggestedTipPercent,
          `preset ${preset} exceeds max ${policy.maxSuggestedTipPercent} for ${String(country)}`
        );
      }
      if (policy.citesColombianLaw1935) {
        assert.ok(policy.maxSuggestedTipPercent <= 10);
        for (const preset of policy.presets) {
          assert.ok(preset <= 10);
        }
      }
    }
  });
});
