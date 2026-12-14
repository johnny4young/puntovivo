import assert from 'node:assert/strict';
import test from 'node:test';

import { exceedsProfitMarginRange } from './profit-report-range.ts';

test('allows a whole leap year and rejects one more day', () => {
  assert.equal(exceedsProfitMarginRange('2024-01-01', '2024-12-31'), false);
  assert.equal(exceedsProfitMarginRange('2024-01-01', '2025-01-01'), true);
});

test('leaves an incomplete day to the caller', () => {
  assert.equal(exceedsProfitMarginRange('', '2025-01-01'), false);
});
