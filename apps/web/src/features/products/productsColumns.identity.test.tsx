import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { DataTable } from '@/components/tables/DataTable';
import { createMockProduct } from '@/test/utils';
import { productsColumns, type DisplayProduct } from './productsColumns';

const product = createMockProduct({ id: 'p-1', name: 'Café Premium' }) as DisplayProduct;

function table(margin: Map<string, number> | null) {
  return (
    <DataTable
      columns={productsColumns(vi.fn(), vi.fn(), vi.fn(), true, true, false, margin)}
      data={[product]}
      getRowId={row => row.id}
    />
  );
}

describe('product row actions', () => {
  it('keep their DOM identity when the column array is rebuilt', () => {
    const { rerender } = render(table(null));
    const opener = screen.getByRole('button', { name: 'Delete' });

    rerender(table(new Map([['p-1', 31]])));

    expect(screen.getByRole('button', { name: 'Delete' })).toBe(opener);
    expect(opener.isConnected).toBe(true);
  });

  it('muestra la casilla de seleccionar página cuando hay onToggleAllPage y la oculta si no se provee', () => {
    const onToggleAllPage = vi.fn();
    const { rerender } = render(
      <DataTable
        columns={productsColumns(vi.fn(), vi.fn(), vi.fn(), true, true, false, null, {
          selectedIds: new Set(),
          onToggle: vi.fn(),
          allPageSelected: false,
          somePageSelected: false,
          selectAllDisabled: false,
          onToggleAllPage,
        })}
        data={[product]}
        getRowId={row => row.id}
      />
    );

    const selectAll = screen.getByTestId('products-select-all-page');
    expect(selectAll).toBeInTheDocument();
    selectAll.click();
    expect(onToggleAllPage).toHaveBeenCalledOnce();

    rerender(
      <DataTable
        columns={productsColumns(vi.fn(), vi.fn(), vi.fn(), true, true, false, null, {
          selectedIds: new Set(),
          onToggle: vi.fn(),
        })}
        data={[product]}
        getRowId={row => row.id}
      />
    );
    expect(screen.queryByTestId('products-select-all-page')).toBeNull();
  });
});
