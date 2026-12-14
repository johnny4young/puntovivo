import { describe, expect, it } from 'vitest';
import type { ProductSearchSelection } from '@/types';
import { mergeCartItem } from './saleCart';
import { applyWeighedQuantity } from './weighedItem';

const selection = {
  product: { id: 'p', name: 'Cheese', sku: 'Q', price: 24000, stock: 9, sellByFraction: true },
  unit: { id: 'ua', unitId: 'kg', equivalence: 1, price: 24000, isBase: true },
  price: 24000,
} as unknown as ProductSearchSelection;

describe('weight source', () => {
  it('follows a corrected weight and drops once two sources share the line', () => {
    const scale = applyWeighedQuantity([], selection, 0, 0.5, 'scale');
    expect(scale[0]).toMatchObject({ quantity: 0.5, weightSource: 'scale' });

    const corrected = applyWeighedQuantity(scale, selection, 0.5, 0.75, 'manual');
    expect(corrected[0]).toMatchObject({ quantity: 0.75, weightSource: 'manual' });

    const mixed = applyWeighedQuantity(corrected, selection, 0, 0.25, 'scale');
    expect(mixed[0]).toMatchObject({ quantity: 1, weightSource: undefined });
  });

  it('drops when the same product is added without a weight', () => {
    const label = applyWeighedQuantity([], selection, 0, 0.5, 'label');
    expect(mergeCartItem(label, selection)[0]?.weightSource).toBeUndefined();
  });
});
