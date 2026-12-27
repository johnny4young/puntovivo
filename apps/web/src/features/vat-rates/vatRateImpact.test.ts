import { describe, expect, it } from 'vitest';

import { vatRateImpact } from './vatRateImpact';

const phone = { price: 1_190_000, taxRate: 0, componentRate: 0 };

describe('vatRateImpact', () => {
  it('keeps what the customer pays and lowers what the shop keeps when prices include tax', () => {
    expect(vatRateImpact(phone, 19, true)).toEqual({
      taxBefore: 0,
      taxAfter: 19,
      customerBefore: 1_190_000,
      customerAfter: 1_190_000,
      netBefore: 1_190_000,
      netAfter: 1_000_000,
      priceToKeepNet: 1_416_100,
    });
  });

  it('raises what the customer pays when prices do not include tax', () => {
    expect(vatRateImpact(phone, 19, false)).toMatchObject({
      customerBefore: 1_190_000,
      customerAfter: 1_416_100,
      netBefore: 1_190_000,
      netAfter: 1_190_000,
      priceToKeepNet: 1_190_000,
    });
  });

  it('changes only the part of the tax that belongs to the rate', () => {
    expect(vatRateImpact({ price: 100, taxRate: 13, componentRate: 5 }, 19, true)).toMatchObject({
      taxBefore: 13,
      taxAfter: 27,
    });
  });
});
