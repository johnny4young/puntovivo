/**
 * Products semantic-search module gate.
 *
 * The server now rejects `products.semanticSearch` when the
 * `semantic-search` module is inactive. ProductsPage must hide the
 * semantic toolbar and keep the query disabled in that state.
 */

import { fireEvent, render as renderWithoutRouter, screen, waitFor } from '@testing-library/react';
import type { ReactElement } from 'react';
import { MemoryRouter } from 'react-router';

const render = (ui: ReactElement) => renderWithoutRouter(ui, { wrapper: MemoryRouter });
import { beforeEach, describe, expect, it, vi } from 'vitest';

const {
  useAuthMock,
  useIsModuleActiveMock,
  useModulesSnapshotMock,
  semanticSearchUseQueryMock,
  embeddingHealthUseQueryMock,
  regenerateMutateMock,
  semanticSearchInvalidateMock,
  embeddingHealthInvalidateMock,
  regenerateResultMock,
  marginUseQueryMock,
  productsListUseQueryMock,
  toastWarningMock,
} = vi.hoisted(() => ({
  useAuthMock: vi.fn(),
  useIsModuleActiveMock: vi.fn(),
  useModulesSnapshotMock: vi.fn(),
  semanticSearchUseQueryMock: vi.fn(),
  embeddingHealthUseQueryMock: vi.fn(),
  regenerateMutateMock: vi.fn(),
  semanticSearchInvalidateMock: vi.fn(),
  embeddingHealthInvalidateMock: vi.fn(),
  regenerateResultMock: vi.fn(),
  marginUseQueryMock: vi.fn(),
  productsListUseQueryMock: vi.fn(),
  toastWarningMock: vi.fn(),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: useAuthMock,
}));

vi.mock('@/features/modules', () => ({
  useIsModuleActive: useIsModuleActiveMock,
  useModulesSnapshot: useModulesSnapshotMock,
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: toastWarningMock,
  }),
}));

vi.mock('@/components/tables/DataTable', () => ({
  DataTable: ({
    searchPlaceholder,
    searchValue,
    onSearchChange,
  }: {
    searchPlaceholder?: string;
    searchValue?: string;
    onSearchChange?: (value: string) => void;
  }) =>
    searchValue !== undefined ? (
      <input
        data-testid="products-table-search"
        aria-label={searchPlaceholder}
        value={searchValue}
        onChange={event => onSearchChange?.(event.target.value)}
      />
    ) : null,
}));

vi.mock('@/components/tables/TableExportActions', () => ({
  TableExportActions: () => <div data-testid="export-actions" />,
}));

vi.mock('@/features/products/ProductFormModal', () => ({
  ProductFormModal: () => null,
}));

vi.mock('@/components/form-controls/Modal', () => ({
  Modal: () => null,
  ConfirmModal: () => null,
}));

vi.mock('@/lib/trpc', async () => ({
  ...(await vi.importActual<typeof import('@/lib/trpc')>('@/lib/trpc')),
  trpc: {
    useUtils: () => ({
      setupReadiness: { get: { invalidate: vi.fn() } },
      products: {
        list: { invalidate: vi.fn() },
        semanticSearch: { invalidate: semanticSearchInvalidateMock },
        embeddingHealth: { invalidate: embeddingHealthInvalidateMock },
        getById: { invalidate: vi.fn() },
        getVariantMatrix: { invalidate: vi.fn() },
      },
    }),
    products: {
      list: {
        useQuery: (input: unknown) => productsListUseQueryMock(input),
      },
      semanticSearch: {
        useQuery: semanticSearchUseQueryMock,
      },
      embeddingHealth: {
        useQuery: embeddingHealthUseQueryMock,
      },
      regenerateEmbeddings: {
        useMutation: (options?: {
          onSuccess?: (data: { ok: boolean; embedded: number }) => void;
        }) => ({
          mutate: () => {
            regenerateMutateMock();
            options?.onSuccess?.(regenerateResultMock());
          },
          isPending: false,
        }),
      },
      getById: {
        useQuery: () => ({ data: null }),
      },
      getVariantMatrix: {
        useQuery: () => ({ data: null, isLoading: false, error: null }),
      },
      create: {
        useMutation: () => ({ mutateAsync: vi.fn() }),
      },
      update: {
        useMutation: () => ({ mutateAsync: vi.fn() }),
      },
      delete: {
        useMutation: () => ({ mutateAsync: vi.fn() }),
      },
      createVariantMatrix: {
        useMutation: () => ({ mutateAsync: vi.fn(), reset: vi.fn(), isPending: false }),
      },
    },
    // the margin query is admin-only; the page keeps a stable
    // empty column while an enabled query loads.
    reports: {
      profit: { margin: { useQuery: marginUseQueryMock } },
    },
    categories: {
      tree: {
        useQuery: () => ({ data: { items: [] } }),
      },
    },
    providers: {
      list: {
        useQuery: () => ({ data: { items: [] } }),
      },
    },
    locations: {
      list: {
        useQuery: () => ({ data: { items: [] } }),
      },
    },
    units: {
      list: {
        useQuery: () => ({ data: { items: [] } }),
      },
    },
    vatRates: {
      list: {
        useQuery: () => ({ data: { items: [] } }),
      },
    },
  },
}));

import { ProductsPage } from './ProductsPage';
import { ProductSearchIndexAction } from '@/features/company/ProductSearchIndexAction';

describe('ProductsPage semantic-search module gate', () => {
  beforeEach(() => {
    useAuthMock.mockReset();
    useIsModuleActiveMock.mockReset();
    semanticSearchUseQueryMock.mockReset();
    embeddingHealthUseQueryMock.mockReset();
    useModulesSnapshotMock.mockReset();
    regenerateMutateMock.mockReset();
    semanticSearchInvalidateMock.mockReset();
    embeddingHealthInvalidateMock.mockReset();
    regenerateResultMock.mockReset();
    marginUseQueryMock.mockReset();
    productsListUseQueryMock.mockReset();
    toastWarningMock.mockReset();
    useAuthMock.mockReturnValue({
      user: { id: 'u-1', role: 'manager' },
    });
    semanticSearchUseQueryMock.mockReturnValue({
      data: null,
      isFetching: false,
    });
    embeddingHealthUseQueryMock.mockReturnValue({ data: null, isLoading: false });
    marginUseQueryMock.mockReturnValue({ data: null, isLoading: false, error: null });
    productsListUseQueryMock.mockReturnValue({
      data: { items: [] },
      isLoading: false,
      error: null,
    });
    regenerateResultMock.mockReturnValue({ ok: true, embedded: 3 });
    useModulesSnapshotMock.mockReturnValue({
      modules: { 'semantic-search': true },
      isLoading: false,
      isPlaceholder: false,
    });
  });

  it('only enables the realized-margin query for admins when toggled on demand', () => {
    useIsModuleActiveMock.mockReturnValue(false);
    const { unmount } = render(<ProductsPage />);
    expect(screen.queryByTestId('toggle-product-margin-column')).not.toBeInTheDocument();
    expect(marginUseQueryMock).toHaveBeenLastCalledWith(
      expect.objectContaining({ limit: 500 }),
      expect.objectContaining({ enabled: false })
    );
    unmount();

    marginUseQueryMock.mockClear();
    useAuthMock.mockReturnValue({ user: { id: 'u-admin', role: 'admin' } });
    render(<ProductsPage />);
    expect(marginUseQueryMock).toHaveBeenLastCalledWith(
      expect.objectContaining({ limit: 500 }),
      expect.objectContaining({ enabled: false, staleTime: 5 * 60_000 })
    );

    fireEvent.click(screen.getByTestId('toggle-product-margin-column'));
    expect(marginUseQueryMock).toHaveBeenLastCalledWith(
      expect.objectContaining({ limit: 500 }),
      expect.objectContaining({ enabled: true, staleTime: 5 * 60_000 })
    );
  });

  it('links admins, and only admins, to the product import', () => {
    useIsModuleActiveMock.mockReturnValue(false);
    const { unmount } = render(<ProductsPage />);
    expect(screen.queryByRole('link', { name: /import products|importar productos/i })).toBeNull();
    unmount();

    useAuthMock.mockReturnValue({ user: { id: 'u-admin', role: 'admin' } });
    render(<ProductsPage />);
    expect(
      screen.getByRole('link', { name: /import products|importar productos/i })
    ).toHaveAttribute('href', '/data-import');
  });

  it('hides the semantic toolbar and disables the query when module is inactive', () => {
    useIsModuleActiveMock.mockReturnValue(false);

    render(<ProductsPage />);

    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(semanticSearchUseQueryMock).toHaveBeenCalledWith(
      expect.any(Object),
      expect.objectContaining({ enabled: false })
    );
    expect(embeddingHealthUseQueryMock).toHaveBeenCalledWith(
      undefined,
      expect.objectContaining({ enabled: false })
    );
  });

  it('debounces literal search into the server query instead of filtering one loaded page', async () => {
    useIsModuleActiveMock.mockReturnValue(false);

    render(<ProductsPage />);
    fireEvent.change(screen.getByTestId('products-table-search'), {
      target: { value: 'product beyond first page' },
    });

    await waitFor(() => {
      expect(productsListUseQueryMock).toHaveBeenLastCalledWith(
        expect.objectContaining({ search: 'product beyond first page' })
      );
    });
  });

  it('keeps semantic queries disabled while the modules snapshot is still placeholder', () => {
    useIsModuleActiveMock.mockReturnValue(true);
    useModulesSnapshotMock.mockReturnValue({
      modules: { 'semantic-search': true },
      isLoading: true,
      isPlaceholder: true,
    });

    render(<ProductsPage />);

    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(semanticSearchUseQueryMock).toHaveBeenCalledWith(
      expect.any(Object),
      expect.objectContaining({ enabled: false })
    );
    expect(embeddingHealthUseQueryMock).toHaveBeenCalledWith(
      undefined,
      expect.objectContaining({ enabled: false })
    );
  });

  it('shows the semantic toolbar when module is active for manager+', () => {
    useIsModuleActiveMock.mockReturnValue(true);

    render(<ProductsPage />);

    expect(screen.getByRole('switch')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /regenerate|regenerar/i })).not.toBeInTheDocument();
  });

  it('reveals the semantic search input after the active module switch is enabled', () => {
    useIsModuleActiveMock.mockReturnValue(true);

    render(<ProductsPage />);
    fireEvent.click(screen.getByRole('switch'));

    expect(screen.getByRole('textbox')).toBeInTheDocument();
    expect(semanticSearchUseQueryMock).toHaveBeenLastCalledWith(
      expect.any(Object),
      expect.objectContaining({ enabled: false })
    );
  });

  it('keeps the index rebuild out of the operator toolbar and away from managers', () => {
    useAuthMock.mockReturnValue({
      user: { id: 'u-1', role: 'admin' },
    });
    useIsModuleActiveMock.mockReturnValue(true);
    const { unmount } = render(<ProductsPage />);
    expect(screen.queryByRole('button', { name: /regenerate|regenerar/i })).not.toBeInTheDocument();
    unmount();

    useAuthMock.mockReturnValue({
      user: { id: 'u-2', role: 'manager' },
    });
    render(<ProductSearchIndexAction />);
    expect(screen.queryByTestId('ai-search-index-update')).not.toBeInTheDocument();
  });

  it('rebuilds the index for admins from AI settings and refreshes search health', async () => {
    useAuthMock.mockReturnValue({
      user: { id: 'u-1', role: 'admin' },
    });
    useIsModuleActiveMock.mockReturnValue(true);

    render(<ProductSearchIndexAction />);
    fireEvent.click(screen.getByTestId('ai-search-index-update'));

    expect(regenerateMutateMock).toHaveBeenCalled();
    await waitFor(() => {
      expect(semanticSearchInvalidateMock).toHaveBeenCalled();
      expect(embeddingHealthInvalidateMock).toHaveBeenCalled();
    });
  });

  it('uses provider-neutral recovery copy when regeneration is unavailable', async () => {
    useAuthMock.mockReturnValue({
      user: { id: 'u-1', role: 'admin' },
    });
    useIsModuleActiveMock.mockReturnValue(true);
    regenerateResultMock.mockReturnValue({ ok: false, embedded: 0 });

    render(<ProductSearchIndexAction />);
    fireEvent.click(screen.getByTestId('ai-search-index-update'));

    await waitFor(() => {
      expect(toastWarningMock).toHaveBeenCalledWith({
        title:
          'Cannot regenerate: enable AI in Company settings and make sure the selected provider is available.',
      });
    });
    expect(semanticSearchInvalidateMock).not.toHaveBeenCalled();
    expect(embeddingHealthInvalidateMock).not.toHaveBeenCalled();
  });
});
