import { beforeEach, describe, expect, it, vi } from 'vitest';
import { renderHook } from '@testing-library/react';

const mocks = vi.hoisted(() => ({
  debounced: null as string | null,
  items: [] as unknown[],
  isPlaceholderData: false,
  useQuery: vi.fn(),
}));
vi.mock('@/hooks/useDebouncedValue', () => ({
  useDebouncedValue: (value: string) => mocks.debounced ?? value,
}));
vi.mock('@/components/feedback/ToastProvider', () => ({ useToast: () => ({ error: vi.fn() }) }));
vi.mock('@/features/sales/siteQuickKeys', () => ({
  productTile: vi.fn(),
  useQuickTileSelection: () => vi.fn(),
}));
vi.mock('@/lib/trpc', () => ({
  trpc: { products: { search: { useQuery: mocks.useQuery } } },
}));

import { useCommandBarProducts } from './useCommandBarProducts';

const rice = {
  id: 'p1',
  name: 'Rice',
  sku: 'R-1',
  price: 3200,
  price2: 3000,
  price3: 0,
  baseUnitPrice: 3200,
  stock: 40,
  siteStock: 0,
};
const matches = (query: string, tier: 1 | 2 | 3 = 1) =>
  renderHook(() => useCommandBarProducts(query, 'site-1', true, tier, vi.fn())).result.current;

beforeEach(() => {
  mocks.debounced = null;
  mocks.items = [rice];
  mocks.isPlaceholderData = false;
  mocks.useQuery.mockImplementation((_input: unknown, options: { enabled: boolean }) => ({
    data: options.enabled ? { items: mocks.items } : undefined,
    isPlaceholderData: mocks.isPlaceholderData,
  }));
});

describe('useCommandBarProducts', () => {
  it('lists the stock of this site at the price of the ticket', () => {
    expect(matches('rice')[0]).toMatchObject({ stock: 0, price: 3200 });
    expect(matches('rice', 2)[0]).toMatchObject({ price: 3000 });
    // A tier without its own price sells at the base price.
    expect(matches('rice', 3)[0]).toMatchObject({ price: 3200 });
  });

  it('offers nothing while the typed text is still settling', () => {
    mocks.debounced = 'ri';
    expect(matches('rice')).toEqual([]);
    mocks.debounced = null;
    mocks.isPlaceholderData = true;
    expect(matches('rice')).toEqual([]);
  });

  it('waits for two characters', () => {
    expect(matches('r')).toEqual([]);
  });
});
