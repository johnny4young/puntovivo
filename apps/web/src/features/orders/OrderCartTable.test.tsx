import { fireEvent, screen } from '@testing-library/react';
import i18next from 'i18next';
import { beforeAll, describe, expect, it, vi } from 'vitest';

import { render } from '@/test/utils';
import type { OrderCartItem } from './orderCart';
import { OrderCartTable } from './OrderCartTable';

beforeAll(async () => {
  await i18next.changeLanguage('en');
});

const ITEM: OrderCartItem = {
  key: 'product-1:unit-kg',
  productId: 'product-1',
  productName: 'Weighted cut',
  productSku: 'CUT-001',
  unitId: 'unit-kg',
  unitName: 'Kilogram',
  unitEquivalence: 1,
  quantity: 1,
  costPerUnit: 20_000,
  currentStock: 5,
};

describe('OrderCartTable', () => {
  it('accepts the 0.001 operational quantity from the order composer', () => {
    const onQuantityChange = vi.fn();
    render(
      <OrderCartTable
        items={[ITEM]}
        onQuantityChange={onQuantityChange}
        onCostChange={vi.fn()}
        onRemove={vi.fn()}
      />
    );

    const input = screen.getByLabelText('Quantity for Weighted cut');
    expect(input).toHaveAttribute('min', '0.001');
    fireEvent.change(input, { target: { value: '0.001' } });

    expect(onQuantityChange).toHaveBeenCalledWith(ITEM.key, 0.001);
  });
  it('lets the quantity be cleared and retyped without snapping to the minimum', () => {
    const onQuantityChange = vi.fn();
    render(
      <OrderCartTable
        items={[ITEM]}
        onQuantityChange={onQuantityChange}
        onCostChange={vi.fn()}
        onRemove={vi.fn()}
      />
    );

    const input = screen.getByLabelText('Quantity for Weighted cut');
    fireEvent.change(input, { target: { value: '' } });
    expect(input).toHaveValue(null);
    expect(onQuantityChange).not.toHaveBeenCalled();

    fireEvent.change(input, { target: { value: '12' } });
    expect(onQuantityChange).toHaveBeenLastCalledWith(ITEM.key, 12);

    // Leaving the field empty keeps the committed quantity.
    fireEvent.change(input, { target: { value: '' } });
    fireEvent.blur(input);
    expect(input).toHaveValue(1);
    expect(onQuantityChange).toHaveBeenCalledTimes(1);
  });

  it('labels the cost input for assistive technology', () => {
    const onCostChange = vi.fn();
    render(
      <OrderCartTable
        items={[ITEM]}
        onQuantityChange={vi.fn()}
        onCostChange={onCostChange}
        onRemove={vi.fn()}
      />
    );

    fireEvent.change(screen.getByLabelText('Unit cost for Weighted cut'), {
      target: { value: '18000' },
    });
    expect(onCostChange).toHaveBeenCalledWith(ITEM.key, 18_000);
  });
});
