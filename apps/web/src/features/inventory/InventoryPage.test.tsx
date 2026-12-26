import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import i18n from '@/i18n';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from '@/test/utils';
import { InventoryPage } from './InventoryPage';

const {
  authState,
  currentSiteState,
  listMovementsUseQuery,
  listStockUseQuery,
  pharmacyContextUseQuery,
  serialCatalogState,
  receiveSerialsMutationState,
  criticalMutationUse,
  productStockFetch,
} = vi.hoisted(() => ({
  authState: {
    value: {
      user: { role: 'admin' },
      tenant: { settings: { businessType: 'retail' } },
    },
  },
  currentSiteState: {
    value: { id: 'site-main', name: 'Main Store' } as { id: string; name: string } | null,
  },
  listMovementsUseQuery: vi.fn(),
  listStockUseQuery: vi.fn(),
  pharmacyContextUseQuery: vi.fn(),
  serialCatalogState: { hasTrackedProducts: false },
  receiveSerialsMutationState: { error: null as unknown },
  criticalMutationUse: vi.fn(),
  productStockFetch: vi.fn(),
}));

const emptyQuery = {
  data: { items: [], summary: undefined },
  error: null,
  isLoading: false,
  refetch: vi.fn(),
};

const mutation = {
  error: null,
  isPending: false,
  mutateAsync: vi.fn(),
  reset: vi.fn(),
};

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => authState.value,
}));

vi.mock('@/features/tenant/TenantProvider', () => ({
  useTenant: () => ({ currentSite: currentSiteState.value }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn() }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (path: string) => {
    criticalMutationUse(path);
    return mutation;
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      inventory: {
        listMovements: { invalidate: vi.fn() },
        listStock: { invalidate: vi.fn() },
        listEntries: { invalidate: vi.fn() },
        listBalancesBySite: { invalidate: vi.fn() },
        productStock: { fetch: productStockFetch },
      },
      products: { list: { invalidate: vi.fn() }, search: { invalidate: vi.fn() } },
      inventoryLots: {
        list: { invalidate: vi.fn() },
        expiring: { invalidate: vi.fn() },
      },
      productSerials: { list: { invalidate: vi.fn() }, lookup: { invalidate: vi.fn() } },
    }),
    categories: { tree: { useQuery: () => emptyQuery } },
    sites: { list: { useQuery: () => emptyQuery } },
    inventory: {
      listMovements: { useQuery: listMovementsUseQuery },
      listStock: { useQuery: listStockUseQuery },
      listEntries: { useQuery: () => emptyQuery },
      recordEntry: { useMutation: () => mutation },
    },
    inventoryLots: { receive: { useMutation: () => mutation } },
    productSerials: {
      receive: {
        useMutation: () => ({ ...mutation, error: receiveSerialsMutationState.error }),
      },
      hasTrackedProducts: { useQuery: () => ({ data: { ...serialCatalogState } }) },
    },
    pharmacy: { context: { useQuery: pharmacyContextUseQuery } },
  },
}));

vi.mock('@/features/inventory/InventoryHeader', () => ({
  InventoryHeader: ({
    showPharmacy,
    onViewChange,
    onNewEntry,
  }: {
    showPharmacy: boolean;
    onViewChange: (view: 'pharmacy') => void;
    onNewEntry?: () => void;
  }) => (
    <div>
      {showPharmacy ? (
        <button type="button" onClick={() => onViewChange('pharmacy')}>
          Pharmacy safety
        </button>
      ) : null}
      {onNewEntry ? (
        <button type="button" onClick={onNewEntry}>
          Open entry
        </button>
      ) : null}
    </div>
  ),
}));
vi.mock('@/features/inventory/InventorySummaryCards', () => ({
  InventorySummaryCards: ({ totalUnits }: { totalUnits: number }) => (
    <output aria-label="Stock total units">{totalUnits}</output>
  ),
}));
vi.mock('@/features/inventory/InventoryDataPanel', () => ({
  InventoryDataPanel: ({
    activeView,
    movementFilters,
    stockFilters,
    stockSearch,
    onStockSearchChange,
  }: {
    activeView: string;
    movementFilters: ReactNode;
    stockFilters: ReactNode;
    stockSearch?: string;
    onStockSearchChange?: (value: string) => void;
  }) => (
    <div>
      {activeView === 'stock' ? (
        <>
          {stockFilters}
          <input
            aria-label="Stock search"
            value={stockSearch ?? ''}
            onChange={event => onStockSearchChange?.(event.target.value)}
          />
        </>
      ) : (
        movementFilters
      )}
    </div>
  ),
}));
vi.mock('@/features/inventory/SerialWarrantyLookup', () => ({
  SerialWarrantyLookup: () => <div>Serial warranty lookup</div>,
}));
vi.mock('@/components/dialogs/ProductSearchDialog', () => ({
  ProductSearchDialog: ({ onSelect }: { onSelect: (selection: unknown) => void }) => (
    <div>
      <button
        type="button"
        onClick={() => onSelect({ product: { id: 'rice', name: 'Rice', sku: 'R', stock: 42 } })}
      >
        Pick product
      </button>
      <button
        type="button"
        onClick={() =>
          onSelect({
            product: { id: 'drill', name: 'Taladro', sku: 'TAL-1', stock: 1, tracksSerials: true },
          })
        }
      >
        Pick serialized product
      </button>
    </div>
  ),
}));
vi.mock('@/features/inventory/InventoryEntryModal', () => ({
  InventoryEntryModal: ({ error }: { error?: string | null }) =>
    error ? <output aria-label="Entry modal error">{error}</output> : null,
}));
vi.mock('@/features/inventory/InventoryAdjustmentModal', () => ({
  InventoryAdjustmentModal: ({ product }: { product: { stock: number } | null }) =>
    product ? <output aria-label="Adjusted from">{product.stock}</output> : null,
}));
vi.mock('@/features/inventory/InventoryStockDetailsDrawer', () => ({
  InventoryStockDetailsDrawer: () => null,
}));
vi.mock('@/features/inventory/InventoryMovementDetailsDrawer', () => ({
  InventoryMovementDetailsDrawer: () => null,
}));
vi.mock('@/features/inventory/InventoryEntryDetailsDrawer', () => ({
  InventoryEntryDetailsDrawer: () => null,
}));
vi.mock('@/features/inventory/PharmacyOperationsPanel', () => ({
  PharmacyOperationsPanel: () => <div>Pharmacy operations loaded</div>,
}));

describe('InventoryPage', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en');
    authState.value = {
      user: { role: 'admin' },
      tenant: { settings: { businessType: 'retail' } },
    };
    currentSiteState.value = { id: 'site-main', name: 'Main Store' };
    serialCatalogState.hasTrackedProducts = false;
    receiveSerialsMutationState.error = null;
    listStockUseQuery.mockReset();
    listStockUseQuery.mockReturnValue(emptyQuery);
    listMovementsUseQuery.mockReset();
    listMovementsUseQuery.mockReturnValue(emptyQuery);
    pharmacyContextUseQuery.mockReset();
    pharmacyContextUseQuery.mockReturnValue({
      data: { hasOperationalData: false },
      error: null,
    });
    criticalMutationUse.mockClear();
  });

  it('adjusts from the stock this terminal sees, not the catalog total', async () => {
    productStockFetch.mockResolvedValue({ stock: 40 });
    render(<InventoryPage />, { initialEntries: ['/inventory?view=stock'] });
    fireEvent.click(await screen.findByRole('button', { name: 'Pick product' }));
    expect(await screen.findByLabelText('Adjusted from')).toHaveTextContent(/^40$/);
    expect(productStockFetch).toHaveBeenCalledWith({ productId: 'rice' }, { staleTime: 0 });
  });

  it.each([
    [
      'en',
      "Stock totals include all products matching the current filters across all pages and sum each site's balances.",
    ],
    [
      'es',
      'Los totales de stock incluyen todos los productos que coinciden con los filtros actuales en todas las páginas y suman los saldos de cada sede.',
    ],
  ])('explains the filtered all-pages stock summary in %s', async (language, scopeNote) => {
    await i18n.changeLanguage(language);
    listStockUseQuery.mockImplementation(({ lowStockOnly }: { lowStockOnly: boolean }) => ({
      ...emptyQuery,
      data: {
        // A page may contain fewer units than the server's filtered all-pages summary.
        items: lowStockOnly ? [] : [{ id: 'stock-page-item', stock: 7 }],
        totalItems: lowStockOnly ? 0 : 2,
        summary: { totalUnits: lowStockOnly ? 0 : 20, totalValue: 0, lowStockCount: 0 },
      },
    }));
    await act(async () => {
      render(<InventoryPage />, { initialEntries: ['/inventory?view=stock'] });
      await Promise.resolve();
    });

    const totalUnits = screen.getByLabelText('Stock total units');
    const filter = screen.getByRole('switch');
    expect(totalUnits).toHaveTextContent(/^20$/);
    expect(screen.getByText(scopeNote, { exact: false })).toBeVisible();

    fireEvent.click(filter);
    expect(listStockUseQuery).toHaveBeenLastCalledWith(
      expect.objectContaining({ lowStockOnly: true }),
      expect.anything()
    );
    expect(totalUnits).toHaveTextContent(/^0$/);
    expect(screen.getByText(scopeNote, { exact: false })).toBeVisible();

    fireEvent.click(filter);
    expect(listStockUseQuery).toHaveBeenLastCalledWith(
      expect.objectContaining({ lowStockOnly: false }),
      expect.anything()
    );
    expect(totalUnits).toHaveTextContent(/^20$/);
  });

  it.each(['en', 'es'])(
    'keeps search and all-pages summary in the same query in %s',
    async language => {
      await i18n.changeLanguage(language);
      listStockUseQuery.mockImplementation(
        ({ search, lowStockOnly }: { search?: string; lowStockOnly: boolean }) => ({
          ...emptyQuery,
          data: {
            items: [],
            summary: {
              totalUnits: lowStockOnly ? 0 : search === 'Needle' ? 20 : 80,
              totalValue: 0,
              lowStockCount: 0,
            },
          },
        })
      );
      await act(async () => {
        render(<InventoryPage />, { initialEntries: ['/inventory?view=stock'] });
        await Promise.resolve();
      });
      const total = screen.getByLabelText('Stock total units');
      expect(total).toHaveTextContent(/^80$/);
      const search = screen.getByRole('textbox', { name: 'Stock search' });
      fireEvent.change(search, { target: { value: ' Needle ' } });
      expect(search).toHaveValue(' Needle ');
      await waitFor(() =>
        expect(listStockUseQuery.mock.lastCall?.[0]).toEqual(
          expect.objectContaining({ search: 'Needle' })
        )
      );
      expect(total).toHaveTextContent(/^20$/);
      fireEvent.click(screen.getByRole('switch'));
      expect(total).toHaveTextContent(/^0$/);
      fireEvent.click(screen.getByRole('switch'));
      expect(total).toHaveTextContent(/^20$/);
      fireEvent.change(search, { target: { value: '   ' } });
      await waitFor(() =>
        expect(listStockUseQuery.mock.lastCall?.[0]).toEqual(
          expect.objectContaining({ search: undefined })
        )
      );
      expect(total).toHaveTextContent(/^80$/);
    }
  );

  it('keeps pharmacy safety reachable after a tenant with durable records changes preset', async () => {
    pharmacyContextUseQuery.mockReturnValue({
      data: { hasOperationalData: true },
      error: null,
    });
    await act(async () => {
      render(<InventoryPage />);
      await Promise.resolve();
    });

    expect(pharmacyContextUseQuery).toHaveBeenCalledWith(
      undefined,
      expect.objectContaining({ enabled: true, staleTime: 0, refetchOnMount: 'always' })
    );
    fireEvent.click(screen.getByRole('button', { name: 'Pharmacy safety' }));

    expect(await screen.findByText('Pharmacy operations loaded')).toBeVisible();
  });

  it('hides the warranty lookup when the tenant has no serialized product', () => {
    render(<InventoryPage />);
    expect(screen.queryByText('Serial warranty lookup')).not.toBeInTheDocument();
  });

  it('keeps the warranty lookup when no serialized item is on the loaded stock page', async () => {
    serialCatalogState.hasTrackedProducts = true;
    render(<InventoryPage />);
    expect(await screen.findByText('Serial warranty lookup')).toBeInTheDocument();
  });

  it('opens an authorized inventory view from a readiness deep link', async () => {
    authState.value = {
      user: { role: 'admin' },
      tenant: { settings: { businessType: 'pharmacy' } },
    };
    await act(async () => {
      render(<InventoryPage />, { initialEntries: ['/inventory?view=pharmacy'] });
      await Promise.resolve();
    });

    expect(await screen.findByText('Pharmacy operations loaded')).toBeVisible();
  });

  it('does not treat a failed pharmacy relevance probe as proof that no recovery UI is needed', async () => {
    pharmacyContextUseQuery.mockReturnValue({
      data: undefined,
      error: new Error('context unavailable'),
    });
    await act(async () => {
      render(<InventoryPage />);
      await Promise.resolve();
    });

    expect(screen.getByRole('button', { name: 'Pharmacy safety' })).toBeVisible();
  });

  it('starts at the current site and can expose all sites plus unattributed history', async () => {
    await act(async () => {
      render(<InventoryPage />);
      await Promise.resolve();
    });

    expect(listMovementsUseQuery).toHaveBeenLastCalledWith(
      expect.objectContaining({ siteId: 'site-main' }),
      expect.objectContaining({ enabled: true })
    );
    expect(criticalMutationUse).toHaveBeenCalledWith('inventoryLots.receive');

    const selector = screen.getByRole('combobox', { name: /movement site/i });
    expect(selector).toHaveValue('current');
    expect(screen.getByRole('option', { name: /current site.*main store/i })).toBeInTheDocument();

    fireEvent.change(selector, { target: { value: 'all' } });

    expect(listMovementsUseQuery).toHaveBeenLastCalledWith(
      expect.objectContaining({ siteId: undefined }),
      expect.objectContaining({ enabled: true })
    );
    expect(selector).toHaveValue('all');
  });

  it('falls back to all-site history when no current site is configured', async () => {
    currentSiteState.value = null;
    await act(async () => {
      render(<InventoryPage />);
      await Promise.resolve();
    });

    expect(listMovementsUseQuery).toHaveBeenLastCalledWith(
      expect.objectContaining({ siteId: undefined }),
      expect.objectContaining({ enabled: true })
    );
    expect(screen.getByRole('combobox', { name: /movement site/i })).toHaveValue('all');
  });

  it('traduce el error PRODUCT_SERIAL_DUPLICATE con serie y estado localizado dentro de InventoryEntryModal', async () => {
    await i18n.changeLanguage('es');
    receiveSerialsMutationState.error = {
      data: {
        code: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_DUPLICATE',
        errorDetails: {
          serialNumbers: ['EQUIPO-STOCK-1'],
          conflicts: [{ serialNumber: 'EQUIPO-STOCK-1', status: 'in_stock' }],
        },
      },
      message: 'Serial numbers already exist for this product: EQUIPO-STOCK-1 (in_stock)',
    };

    render(<InventoryPage />);
    fireEvent.click(await screen.findByRole('button', { name: 'Open entry' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Pick serialized product' }));

    const modalError = await screen.findByLabelText('Entry modal error');
    expect(modalError).toHaveTextContent('EQUIPO-STOCK-1 (En stock)');
    expect(modalError).not.toHaveTextContent('Serial numbers already exist');
  });
});
