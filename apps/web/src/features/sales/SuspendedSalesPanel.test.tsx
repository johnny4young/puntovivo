/**
 * SuspendedSalesPanel component tests.
 *
 * Covers a previously missing behavior: the panel was
 * only exercised by the E2E round-trip. This test file covers the
 * local state machine (empty / loading / error / draft rows /
 * discard-confirm flow) plus the restaurant table badge
 * surface.
 *
 * The test mounts the panel directly with a stubbed tRPC layer so we
 * can drive the listDrafts query state deterministically without
 * lifting the QueryClient hydration logic.
 */
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { MemoryRouter } from 'react-router';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import i18n from '@/i18n';

const authMock = vi.hoisted(() => ({
  role: 'manager' as 'admin' | 'manager' | 'cashier',
}));
const modulesMock = vi.hoisted(() => ({
  dineIn: true,
}));
const tenantMock = vi.hoisted(() => ({
  siteId: 'site-1',
}));
const deviceMock = vi.hoisted(() => ({
  id: 'device-1' as string | null,
}));
const criticalPendingMock = vi.hoisted(() => ({
  changeTable: false,
  splitDraft: false,
  discard: false,
}));

const listDraftsMock = vi.fn();
const discardMutateAsync = vi.fn();
// mutation stub for `sales.changeTable`. Resolves/rejects
// independently of the discard stub so the transfer-modal flow can be
// driven in isolation.
const changeTableMutateAsync = vi.fn();
// mutation stub for `sales.splitDraft`. Same per-procedure
// isolation pattern as `changeTableMutateAsync`.
const splitDraftMutateAsync = vi.fn();
const refetchMock = vi.fn();
const invalidateMock = vi.fn();
const restaurantTablesInvalidateMock = vi.fn();
const restaurantServicesInvalidateMock = vi.fn();
// gate query feeding the "Cambiar mesa" CTA. Default
// (empty catalog) keeps the CTA hidden so legacy tests stay green.
const restaurantTablesListMock = vi.fn();
// dropdown feed for the transfer modal. Augments each row
// with `openDraft` so the modal can mark occupied tables.
const restaurantTablesListWithDraftStatusMock = vi.fn();
// SplitBillModal reads the source draft's items through
// `sales.getById`. Each test can set the items shape per-case.
const salesGetByIdMock = vi.fn();

const toastSuccess = vi.fn();
const toastError = vi.fn();

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    warning: vi.fn(),
    info: vi.fn(),
  }),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: { id: 'user-1', role: authMock.role },
  }),
}));

vi.mock('@/features/modules/useRegisterZone', () => ({
  useRegisterZone: (zone: string) => zone !== 'tables' || modulesMock.dineIn,
}));

vi.mock('@/features/tenant/TenantProvider', () => ({
  useTenant: () => ({
    currentTenant: { id: 't-1', name: 'Restaurante Sabor', slug: 'sabor' },
    currentSite: { id: tenantMock.siteId, name: 'Sucursal Centro', tenantId: 't-1' },
  }),
}));

vi.mock('@/lib/deviceId', () => ({
  getCachedDeviceIdSync: () => deviceMock.id,
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    procedure: string,
    opts?: {
      onSuccess?: (data: unknown, variables: unknown) => Promise<void> | void;
      onError?: (err: unknown) => void;
    }
  ) => {
    const mutateAsync =
      procedure === 'sales.changeTable'
        ? changeTableMutateAsync
        : procedure === 'sales.splitDraft'
          ? splitDraftMutateAsync
          : discardMutateAsync;
    return {
      mutate: vi.fn((variables: Record<string, unknown>) => {
        void mutateAsync(variables).then(
          async (result: unknown) => {
            await opts?.onSuccess?.(result, variables);
          },
          (err: unknown) => {
            opts?.onError?.(err);
          }
        );
      }),
      mutateAsync,
      isPending:
        procedure === 'sales.changeTable'
          ? criticalPendingMock.changeTable
          : procedure === 'sales.splitDraft'
            ? criticalPendingMock.splitDraft
            : criticalPendingMock.discard,
    };
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    managerApprovals: {
      mine: { useQuery: () => ({ data: [], isLoading: false, error: null, refetch: vi.fn() }) },
    },
    sales: {
      listDrafts: {
        useQuery: (...args: unknown[]) => listDraftsMock(...args),
      },
      getById: {
        useQuery: (...args: unknown[]) => salesGetByIdMock(...args),
      },
      previewDiscard: {
        useQuery: () => ({
          data: {
            controlled: false,
            preparedLines: [],
            precheckPrinted: false,
            amount: 100,
            currencyCode: 'COP',
            approval: { required: false, reason: null, limitAmount: null },
          },
          error: null,
          isError: false,
          refetch: vi.fn(),
        }),
      },
    },
    restaurantTables: {
      list: {
        useQuery: (...args: unknown[]) => restaurantTablesListMock(...args),
      },
      listWithDraftStatus: {
        useQuery: (...args: unknown[]) => restaurantTablesListWithDraftStatusMock(...args),
      },
    },
    useUtils: () => ({
      sales: { listDrafts: { invalidate: invalidateMock } },
      inventory: { listStock: { invalidate: invalidateMock } },
      products: { list: { invalidate: invalidateMock } },
      productSerials: {
        list: { invalidate: invalidateMock },
        lookup: { invalidate: invalidateMock },
      },
      restaurantTables: {
        listWithDraftStatus: { invalidate: restaurantTablesInvalidateMock },
        listSummary: { invalidate: vi.fn() },
      },
      restaurantServices: {
        getTableState: { invalidate: restaurantServicesInvalidateMock },
      },
    }),
  },
}));

vi.mock('@/features/restaurants/RestaurantSplitSheet', () => ({
  RestaurantSplitSheet: (props: {
    tableId: string;
    tableName: string;
    onCharge: (account: {
      id: string;
      tableId: string;
      label: string | null;
      suspendedAt: string | null;
      resumedDeviceId: null;
    }) => void;
  }) => (
    <div data-testid="split-sheet-stub">
      {`${props.tableId} · ${props.tableName}`}
      <button
        type="button"
        onClick={() =>
          props.onCharge({
            id: 'sale-2',
            tableId: props.tableId,
            label: 'Mesa A',
            suspendedAt: '2026-05-14T10:00:00.000Z',
            resumedDeviceId: null,
          })
        }
      >
        charge
      </button>
    </div>
  ),
}));

import { SuspendedSalesPanel } from './SuspendedSalesPanel';

function renderPanel(props?: { isOpen?: boolean; onResume?: () => void }) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const onClose = vi.fn();
  const renderTree = (next?: { isOpen?: boolean; onResume?: () => void }) => (
    <QueryClientProvider client={queryClient}>
      <MemoryRouter>
        <SuspendedSalesPanel
          isOpen={next?.isOpen ?? true}
          onClose={onClose}
          onResume={next?.onResume ?? vi.fn()}
        />
      </MemoryRouter>
    </QueryClientProvider>
  );
  const view = render(renderTree(props));
  return {
    ...view,
    rerenderPanel(next?: { isOpen?: boolean; onResume?: () => void }) {
      view.rerender(renderTree(next));
    },
  };
}

function makeDraft(overrides?: Record<string, unknown>) {
  return {
    id: 'sale-1',
    saleNumber: 'VTA-N-000001',
    customerId: null,
    customerName: null,
    subtotal: 10,
    taxAmount: 0,
    total: 10,
    notes: null,
    suspendedAt: '2026-05-14T10:00:00.000Z',
    suspendedBy: null,
    resumedBy: null,
    resumedDeviceId: null,
    suspendedLabel: null,
    restaurantCheckLabel: null,
    restaurantCheckId: null,
    tableId: null,
    tableName: null,
    createdBy: 'user-1',
    cashSessionId: null,
    createdAt: '2026-05-14T10:00:00.000Z',
    updatedAt: '2026-05-14T10:00:00.000Z',
    itemCount: 2,
    ...overrides,
  };
}

beforeEach(async () => {
  vi.clearAllMocks();
  listDraftsMock.mockReset();
  discardMutateAsync.mockReset();
  changeTableMutateAsync.mockReset();
  splitDraftMutateAsync.mockReset();
  refetchMock.mockReset();
  invalidateMock.mockReset();
  restaurantTablesInvalidateMock.mockReset();
  restaurantServicesInvalidateMock.mockReset();
  restaurantTablesListMock.mockReset();
  restaurantTablesListWithDraftStatusMock.mockReset();
  salesGetByIdMock.mockReset();
  authMock.role = 'manager';
  deviceMock.id = 'device-1';
  modulesMock.dineIn = true;
  tenantMock.siteId = 'site-1';
  criticalPendingMock.changeTable = false;
  criticalPendingMock.splitDraft = false;
  criticalPendingMock.discard = false;
  // default both restaurantTables queries to "empty
  // catalog" so legacy cases stay green. Cases that need the CTA
  // override with `mockReturnValue` per-test.
  restaurantTablesListMock.mockReturnValue({
    data: { items: [] },
    isLoading: false,
    error: null,
  });
  restaurantTablesListWithDraftStatusMock.mockReturnValue({
    data: { items: [] },
    isLoading: false,
    error: null,
  });
  // default the items read to "no items", same defensive
  // empty default as the catalog mocks. Cases that mount SplitBillModal
  // override with a populated `items` array.
  salesGetByIdMock.mockReturnValue({
    data: { items: [] },
    isLoading: false,
    isError: false,
    error: null,
  });
  await i18n.changeLanguage('es');
});

describe('SuspendedSalesPanel — base render', () => {
  it('scopes the operational draft panel to the active site', () => {
    listDraftsMock.mockReturnValue({
      data: { items: [] },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });

    renderPanel();

    expect(listDraftsMock).toHaveBeenCalledWith(
      { page: 1, perPage: 50, siteId: 'site-1' },
      { enabled: true, staleTime: 5_000 }
    );
  });

  it('renders nothing when isOpen is false', () => {
    listDraftsMock.mockReturnValue({
      data: { items: [] },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    const { container } = renderPanel({ isOpen: false });
    expect(container.firstChild).toBeNull();
  });

  it('shows the empty state when listDrafts returns no items', () => {
    listDraftsMock.mockReturnValue({
      data: { items: [] },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel();
    expect(screen.getByTestId('suspended-sales-empty')).toBeDefined();
  });

  it('renders the error block with a retry button when listDrafts fails', () => {
    listDraftsMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      isError: true,
      error: new Error('boom'),
      refetch: refetchMock,
    });
    renderPanel();
    expect(screen.getByTestId('suspended-sales-error')).toBeDefined();
    fireEvent.click(screen.getByRole('button', { name: /reintentar|retry/i }));
    expect(refetchMock).toHaveBeenCalledTimes(1);
  });

  it('paginates every server result and reports the authoritative total', async () => {
    listDraftsMock.mockImplementation((input: { page: number }) => ({
      data: {
        items: [
          makeDraft({
            id: input.page === 1 ? 'sale-first' : 'sale-fifty-one',
            saleNumber: input.page === 1 ? 'VTA-N-000001' : 'VTA-N-000051',
          }),
        ],
        page: input.page,
        perPage: 50,
        totalItems: 51,
        totalPages: 2,
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    }));

    renderPanel();
    expect(screen.getByRole('heading', { name: /Ventas suspendidas/ })).toHaveTextContent('51');
    fireEvent.click(screen.getByTestId('suspended-sales-next-page'));

    await waitFor(() => {
      expect(listDraftsMock).toHaveBeenCalledWith(
        { page: 2, perPage: 50, siteId: 'site-1' },
        { enabled: true, staleTime: 5_000 }
      );
    });
    expect(screen.getAllByText('VTA-N-000051').length).toBeGreaterThan(0);
    expect(screen.getByTestId('suspended-sales-previous-page')).not.toBeDisabled();
  });

  it('resets pagination when the active site changes or the panel reopens', async () => {
    listDraftsMock.mockImplementation((input: { page: number; siteId: string }) => ({
      data: {
        items: [makeDraft({ id: `${input.siteId}-${input.page}` })],
        page: input.page,
        perPage: 50,
        totalItems: input.siteId === 'site-1' ? 51 : 1,
        totalPages: input.siteId === 'site-1' ? 2 : 1,
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    }));

    const view = renderPanel();
    fireEvent.click(screen.getByTestId('suspended-sales-next-page'));
    await waitFor(() =>
      expect(listDraftsMock).toHaveBeenLastCalledWith(
        { page: 2, perPage: 50, siteId: 'site-1' },
        { enabled: true, staleTime: 5_000 }
      )
    );

    tenantMock.siteId = 'site-2';
    view.rerenderPanel();
    await waitFor(() =>
      expect(listDraftsMock).toHaveBeenLastCalledWith(
        { page: 1, perPage: 50, siteId: 'site-2' },
        { enabled: true, staleTime: 5_000 }
      )
    );

    tenantMock.siteId = 'site-1';
    view.rerenderPanel();
    fireEvent.click(await screen.findByTestId('suspended-sales-next-page'));
    await waitFor(() =>
      expect(listDraftsMock).toHaveBeenLastCalledWith(
        { page: 2, perPage: 50, siteId: 'site-1' },
        { enabled: true, staleTime: 5_000 }
      )
    );
    view.rerenderPanel({ isOpen: false });
    view.rerenderPanel({ isOpen: true });
    await waitFor(() =>
      expect(listDraftsMock).toHaveBeenLastCalledWith(
        { page: 1, perPage: 50, siteId: 'site-1' },
        { enabled: true, staleTime: 5_000 }
      )
    );
  });

  it('clamps to the last valid page when concurrent work shrinks the result set', async () => {
    let resultShrunk = false;
    listDraftsMock.mockImplementation((input: { page: number }) => ({
      data: resultShrunk
        ? { items: [], page: input.page, perPage: 50, totalItems: 1, totalPages: 1 }
        : {
            items: [makeDraft()],
            page: input.page,
            perPage: 50,
            totalItems: 51,
            totalPages: 2,
          },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    }));

    const view = renderPanel();
    fireEvent.click(screen.getByTestId('suspended-sales-next-page'));
    resultShrunk = true;
    view.rerenderPanel();

    await waitFor(() =>
      expect(listDraftsMock).toHaveBeenLastCalledWith(
        { page: 1, perPage: 50, siteId: 'site-1' },
        { enabled: true, staleTime: 5_000 }
      )
    );
  });
});

describe('SuspendedSalesPanel — draft cards ( + )', () => {
  it('renders one card per draft and includes the saleNumber + label', () => {
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({ id: 'sale-a', suspendedLabel: 'Mesa libre', itemCount: 1 }),
          makeDraft({ id: 'sale-b', saleNumber: 'VTA-N-000002', itemCount: 3 }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel();
    expect(screen.getAllByTestId('suspended-draft-card')).toHaveLength(2);
    expect(screen.getByText('Mesa libre')).toBeDefined();
    // The fallback row (label=null) uses the saleNumber as the heading
    // AND echoes it in the subtitle, so the same text appears twice.
    expect(screen.getAllByText('VTA-N-000002').length).toBeGreaterThanOrEqual(1);
  });

  it('renders the table badge when the draft carries a tableId + tableName', () => {
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({
            id: 'sale-table',
            suspendedLabel: 'Mesa 5',
            tableId: 'rt-1',
            tableName: 'Mesa 5',
          }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel();
    const badge = screen.getByTestId('suspended-draft-table-badge');
    expect(badge.textContent).toContain('Mesa 5');
  });

  it('uses the normalized check label before the physical table fallback', () => {
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({
            suspendedLabel: 'Mesa 5',
            restaurantCheckLabel: 'Cuenta terraza',
            restaurantCheckId: 'check-1',
            tableId: 'rt-1',
            tableName: 'Mesa 5',
          }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel();
    expect(screen.getByText('Cuenta terraza')).toBeDefined();
    expect(screen.getByTestId('suspended-draft-table-badge').textContent).toContain('Mesa 5');
  });

  it('omits the badge when the draft has no tableId (free-text fallback)', () => {
    listDraftsMock.mockReturnValue({
      data: {
        items: [makeDraft({ suspendedLabel: 'Cliente Juan', tableId: null, tableName: null })],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-table-badge')).toBeNull();
  });

  it('fires onResume with the picked draft summary when the resume button is clicked', async () => {
    const onResume = vi.fn();
    listDraftsMock.mockReturnValue({
      data: { items: [makeDraft({ id: 'sale-resume' })] },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel({ onResume });
    const resumeButton = screen.getByTestId('suspended-draft-resume');
    fireEvent.click(resumeButton);
    expect(onResume).toHaveBeenCalledTimes(1);
    expect(onResume.mock.calls[0]?.[0]).toMatchObject({ id: 'sale-resume' });
    await waitFor(() => expect(resumeButton).not.toBeDisabled());
  });

  it('locks competing draft actions while resume is pending', async () => {
    let resolveResume!: () => void;
    const onResume = vi.fn(
      () =>
        new Promise<void>(resolve => {
          resolveResume = resolve;
        })
    );
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({
            id: 'sale-resume-pending',
            tableId: 'rt-a',
            tableName: 'Mesa A',
            restaurantCheckId: 'check-a',
          }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    restaurantTablesListMock.mockReturnValue({
      data: {
        items: [
          {
            id: 'rt-a',
            tenantId: 't-1',
            siteId: 'site-1',
            name: 'Mesa A',
            seatCount: 4,
            area: null,
            notes: null,
            isActive: true,
            createdAt: '',
            updatedAt: '',
          },
        ],
      },
      isLoading: false,
      error: null,
    });
    renderPanel({ onResume });

    fireEvent.click(screen.getByTestId('suspended-draft-resume'));
    expect(screen.getByTestId('suspended-draft-resume')).toBeDisabled();
    expect(screen.getByTestId('suspended-draft-transfer')).toBeDisabled();
    expect(screen.getByTestId('suspended-draft-split')).toBeDisabled();
    expect(screen.getByTestId('suspended-draft-discard')).toBeDisabled();
    fireEvent.click(screen.getByTestId('suspended-draft-discard'));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    resolveResume();
    await waitFor(() => expect(screen.getByTestId('suspended-draft-resume')).not.toBeDisabled());
  });

  it('opens the discard confirm modal and forwards saleId to the mutation on confirm', async () => {
    discardMutateAsync.mockResolvedValue(undefined);
    listDraftsMock.mockReturnValue({
      data: { items: [makeDraft({ id: 'sale-discard' })] },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-discard'));
    // ConfirmModal renders a confirm button labelled with "Discard"
    // / "Descartar" depending on the locale. The row's own "Descartar"
    // button keeps the same text, so query within the dialog to
    // disambiguate.
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', {
      name: /descartar|discard/i,
    });
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(discardMutateAsync).toHaveBeenCalledWith({ saleId: 'sale-discard' })
    );
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(restaurantTablesInvalidateMock).toHaveBeenCalledTimes(1);
    expect(restaurantServicesInvalidateMock).toHaveBeenCalledTimes(1);
  });

  it('does not offer discard to a cashier who can only hand off another cashier draft', () => {
    authMock.role = 'cashier';
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({
            id: 'sale-handoff',
            createdBy: 'cashier-other',
            suspendedBy: 'cashier-other',
            restaurantCheckId: 'check-handoff',
            tableId: 'rt-handoff',
            tableName: 'Mesa Handoff',
          }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });

    renderPanel();
    expect(screen.getByTestId('suspended-draft-resume')).toBeInTheDocument();
    expect(screen.queryByTestId('suspended-draft-discard')).toBeNull();
  });

  it('offers discard to the cashier only while the active draft is claimed by this device', () => {
    authMock.role = 'cashier';
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({
            id: 'sale-active-local',
            suspendedAt: null,
            resumedBy: 'user-1',
            resumedDeviceId: 'device-1',
          }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });

    renderPanel();

    expect(screen.getByTestId('suspended-draft-resume')).toBeInTheDocument();
    expect(screen.getByTestId('suspended-draft-discard')).toBeInTheDocument();
  });

  it('hides discard from a stale device after the active claim moves elsewhere', () => {
    authMock.role = 'cashier';
    deviceMock.id = 'device-stale';
    listDraftsMock.mockReturnValue({
      data: {
        items: [
          makeDraft({
            id: 'sale-active-rebound',
            suspendedAt: null,
            resumedBy: 'user-1',
            resumedDeviceId: 'device-current',
          }),
        ],
      },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });

    renderPanel();

    expect(screen.getByTestId('suspended-draft-resume')).toBeInTheDocument();
    expect(screen.queryByTestId('suspended-draft-discard')).toBeNull();
  });
});

describe('SuspendedSalesPanel — transfer-to-table CTA', () => {
  const tableA = {
    id: 'rt-a',
    tenantId: 't-1',
    siteId: 'site-1',
    name: 'Mesa A',
    seatCount: 4,
    area: null,
    notes: null,
    isActive: true,
    createdAt: '',
    updatedAt: '',
    openDraft: null as null | {
      saleId: string;
      saleNumber: string;
      suspendedAt: string | null;
      suspendedBy: string | null;
      total: number;
    },
  };
  const tableB = {
    id: 'rt-b',
    tenantId: 't-1',
    siteId: 'site-1',
    name: 'Mesa B',
    seatCount: 2,
    area: null,
    notes: null,
    isActive: true,
    createdAt: '',
    updatedAt: '',
    openDraft: null as null | {
      saleId: string;
      saleNumber: string;
      suspendedAt: string | null;
      suspendedBy: string | null;
      total: number;
    },
  };

  function mockListDrafts(items: ReturnType<typeof makeDraft>[]) {
    listDraftsMock.mockReturnValue({
      data: { items },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
  }

  it('hides the CTA and disables the catalog query for cashier users', () => {
    authMock.role = 'cashier';
    mockListDrafts([makeDraft({ id: 'sale-1' })]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-transfer')).toBeNull();
    expect(restaurantTablesListMock).toHaveBeenCalledWith(
      undefined,
      expect.objectContaining({ enabled: false })
    );
  });

  it('hides the CTA and disables the catalog query when dine-in is disabled', () => {
    modulesMock.dineIn = false;
    mockListDrafts([makeDraft({ id: 'sale-1' })]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-transfer')).toBeNull();
    expect(restaurantTablesListMock).toHaveBeenCalledWith(
      undefined,
      expect.objectContaining({ enabled: false })
    );
  });

  it('hides the CTA when the restaurant_tables catalog is empty', () => {
    mockListDrafts([makeDraft({ id: 'sale-1' })]);
    // restaurantTablesListMock default returns an empty catalog.
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-transfer')).toBeNull();
  });

  it('hides the CTA while the catalog query is loading (no flash)', () => {
    mockListDrafts([makeDraft({ id: 'sale-1' })]);
    restaurantTablesListMock.mockReturnValue({
      data: undefined,
      isLoading: true,
      error: null,
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-transfer')).toBeNull();
  });

  it('hides the CTA when the catalog query errors out (defensive)', () => {
    mockListDrafts([makeDraft({ id: 'sale-1' })]);
    restaurantTablesListMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      error: new Error('boom'),
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-transfer')).toBeNull();
  });

  it('renders the CTA per row once the catalog has at least one table', () => {
    mockListDrafts([
      makeDraft({ id: 'sale-1' }),
      makeDraft({ id: 'sale-2', saleNumber: 'VTA-N-000002' }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    expect(screen.getAllByTestId('suspended-draft-transfer')).toHaveLength(2);
  });

  it('hides parked-only table actions while an active claim awaits recovery', () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-active-recovery',
        suspendedAt: null,
        resumedBy: 'user-1',
        resumedDeviceId: 'device-1',
        itemCount: 2,
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });

    renderPanel();

    expect(screen.getByTestId('suspended-draft-resume')).toBeInTheDocument();
    expect(screen.queryByTestId('suspended-draft-transfer')).toBeNull();
    expect(screen.queryByTestId('suspended-draft-split')).toBeNull();
  });

  it('opens the transfer modal pre-selected with the draft current tableId', () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-on-a',
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    expect(select.value).toBe('rt-a');
    // The "(actual)" marker resolves on the row matching the draft's id.
    const currentOption = Array.from(select.options).find(o => o.value === 'rt-a');
    expect(currentOption?.text).toMatch(/actual/i);
    expect(Array.from(select.options, option => option.value)).not.toContain('__clear__');
  });

  it('flags occupied tables in the dropdown with an "(ocupada)" suffix', () => {
    mockListDrafts([makeDraft({ id: 'sale-1', tableId: null, tableName: null })]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: {
        items: [
          tableA,
          {
            ...tableB,
            openDraft: {
              saleId: 'sale-on-b',
              saleNumber: 'VTA-N-000099',
              suspendedAt: '2026-05-14T09:00:00.000Z',
              suspendedBy: 'user-1',
              total: 25,
            },
          },
        ],
      },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    const occupiedOption = Array.from(select.options).find(o => o.value === 'rt-b');
    expect(occupiedOption?.text).toMatch(/ocupada/i);
  });

  it('confirms a transfer to a new table and invalidates the affected queries', async () => {
    changeTableMutateAsync.mockResolvedValue(undefined);
    mockListDrafts([
      makeDraft({
        id: 'sale-move',
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    fireEvent.change(select, { target: { value: 'rt-b' } });
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', { name: /mover orden/i });
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(changeTableMutateAsync).toHaveBeenCalledWith({
        saleId: 'sale-move',
        tableId: 'rt-b',
      })
    );
    await waitFor(() => expect(toastSuccess).toHaveBeenCalled());
    expect(invalidateMock).toHaveBeenCalled();
    expect(restaurantTablesInvalidateMock).toHaveBeenCalledTimes(1);
    expect(restaurantServicesInvalidateMock).toHaveBeenCalledTimes(1);
  });

  it('keeps the clear sentinel only for a tableless legacy draft', () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-detach',
        tableId: null,
        tableName: null,
        suspendedLabel: 'Barra',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    expect(select).toHaveValue('__clear__');
    expect(Array.from(select.options, option => option.value)).toContain('__clear__');
    expect(changeTableMutateAsync).not.toHaveBeenCalled();
  });

  it('keeps the modal open and surfaces a localized hint on mutation error', async () => {
    changeTableMutateAsync.mockRejectedValue(
      Object.assign(new Error('boom'), {
        data: { errorCode: 'SALE_CHANGE_TABLE_INVALID_STATUS' },
      })
    );
    mockListDrafts([
      makeDraft({
        id: 'sale-err',
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    fireEvent.change(select, { target: { value: 'rt-b' } });
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', { name: /mover orden/i });
    fireEvent.click(confirm);
    await waitFor(() => expect(screen.getByTestId('transfer-modal-error')).toBeDefined());
    // Modal stays open after the failure so the operator can retry.
    expect(screen.getByTestId('transfer-modal-table-select')).toBeDefined();
    expect(toastSuccess).not.toHaveBeenCalled();
  });
});

// split-bill CTA + SplitBillModal coverage. Same mocking
// surface as the transfer CTA tests; an extra `salesGetByIdMock` feeds
// the modal's items list.
describe('SuspendedSalesPanel — split-bill CTA', () => {
  const tableA = {
    id: 'rt-a',
    tenantId: 't-1',
    siteId: 'site-1',
    name: 'Mesa A',
    seatCount: 4,
    area: null,
    notes: null,
    isActive: true,
    createdAt: '',
    updatedAt: '',
    openDraft: null as null | {
      saleId: string;
      saleNumber: string;
      suspendedAt: string | null;
      suspendedBy: string | null;
      total: number;
    },
  };
  const tableB = { ...tableA, id: 'rt-b', name: 'Mesa B' };

  function mockListDrafts(items: ReturnType<typeof makeDraft>[]) {
    listDraftsMock.mockReturnValue({
      data: { items },
      isLoading: false,
      isError: false,
      error: null,
      refetch: refetchMock,
    });
  }

  function seedItems(items: Array<Record<string, unknown>>) {
    salesGetByIdMock.mockReturnValue({
      data: { items },
      isLoading: false,
      isError: false,
      error: null,
    });
  }

  it('hides the split CTA for cashier users (manager/admin only)', () => {
    authMock.role = 'cashier';
    mockListDrafts([makeDraft({ id: 'sale-1', itemCount: 3 })]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-split')).toBeNull();
  });

  it('hides the split CTA when the catalog is empty (non-restaurant tenant)', () => {
    mockListDrafts([makeDraft({ id: 'sale-1', itemCount: 3 })]);
    // restaurantTablesListMock default is empty.
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-split')).toBeNull();
  });

  it('hides the split CTA when the draft has no items (nothing to split)', () => {
    mockListDrafts([makeDraft({ id: 'sale-empty', itemCount: 0 })]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    expect(screen.queryByTestId('suspended-draft-split')).toBeNull();
  });

  it('renders the split CTA when manager + catalog populated + draft has items', () => {
    mockListDrafts([
      makeDraft({ id: 'sale-1', itemCount: 2 }),
      makeDraft({ id: 'sale-2', saleNumber: 'VTA-N-000002', itemCount: 3 }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    renderPanel();
    expect(screen.getAllByTestId('suspended-draft-split')).toHaveLength(2);
  });

  it('opens the split modal with the source draft items listed', async () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    seedItems([
      {
        id: 'item-1',
        productName: 'Pizza margarita',
        quantity: 1,
        unitPrice: 100,
        total: 100,
      },
      {
        id: 'item-2',
        productName: 'Coca-Cola',
        quantity: 2,
        unitPrice: 5,
        total: 10,
      },
    ]);
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    expect(await screen.findByText(/Pizza margarita/)).toBeDefined();
    expect(screen.getByText(/Coca-Cola/)).toBeDefined();
    // Confirm button starts disabled because nothing is selected.
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', {
      name: /dividir cuenta/i,
    });
    expect(confirm.hasAttribute('disabled')).toBe(true);
  });

  it('opens the table split sheet for a restaurant check and charges the picked account', async () => {
    const onResume = vi.fn();
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
        restaurantCheckId: 'check-1',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    renderPanel({ onResume });
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    const sheet = await screen.findByTestId('split-sheet-stub');
    expect(sheet).toHaveTextContent('rt-a · Mesa A');
    expect(screen.queryByTestId('split-modal-table-select')).not.toBeInTheDocument();
    fireEvent.click(within(sheet).getByRole('button', { name: 'charge' }));
    expect(onResume).toHaveBeenCalledWith(
      {
        id: 'sale-2',
        label: 'Mesa A',
        tableId: 'rt-a',
        suspendedAt: '2026-05-14T10:00:00.000Z',
        resumedDeviceId: null,
      },
      { charge: true }
    );
    await waitFor(() => expect(screen.queryByTestId('split-sheet-stub')).not.toBeInTheDocument());
  });

  it('fires sales.splitDraft with the selected item ids + same-table target', async () => {
    splitDraftMutateAsync.mockResolvedValue({
      source: { id: 'sale-split' },
      created: { id: 'new-1', saleNumber: 'VTA-N-000010', suspendedLabel: 'Mesa A' },
    });
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
        restaurantCheckId: null,
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    seedItems([
      { id: 'item-1', productName: 'Pizza', quantity: 1, unitPrice: 100, total: 100 },
      { id: 'item-2', productName: 'Coca', quantity: 2, unitPrice: 5, total: 10 },
    ]);
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    // Pick the first item only.
    fireEvent.click(screen.getByTestId('split-modal-item-item-1'));
    const tableSelect = screen.getByTestId('split-modal-table-select') as HTMLSelectElement;
    expect(tableSelect.value).toBe('__same__');
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', {
      name: /dividir cuenta/i,
    });
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(splitDraftMutateAsync).toHaveBeenCalledWith({
        sourceSaleId: 'sale-split',
        saleItemIds: ['item-1'],
        // Default target is "Misma mesa" — server gets the source's tableId.
        tableId: 'rt-a',
        label: undefined,
      })
    );
    await waitFor(() => expect(toastSuccess).toHaveBeenCalled());
    expect(invalidateMock).toHaveBeenCalled();
    expect(restaurantTablesInvalidateMock).toHaveBeenCalledTimes(1);
    expect(restaurantServicesInvalidateMock).toHaveBeenCalledTimes(1);
  });

  it('disables party merges when a normalized service targets an occupied table', () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-move',
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
        restaurantCheckId: 'check-a',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: {
        items: [
          {
            ...tableA,
            openDrafts: [
              {
                saleId: 'sale-move',
                saleNumber: 'VTA-N-000001',
                suspendedAt: '2026-05-14T10:00:00.000Z',
                suspendedBy: 'user-1',
                total: 10,
              },
            ],
          },
          {
            ...tableB,
            openDraft: {
              saleId: 'sale-on-b',
              saleNumber: 'VTA-N-000002',
              suspendedAt: '2026-05-14T10:00:00.000Z',
              suspendedBy: 'user-2',
              total: 20,
            },
            openDrafts: [
              {
                saleId: 'sale-on-b',
                saleNumber: 'VTA-N-000002',
                suspendedAt: '2026-05-14T10:00:00.000Z',
                suspendedBy: 'user-2',
                total: 20,
              },
            ],
          },
        ],
      },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    expect(Array.from(select.options).find(option => option.value === 'rt-b')).toBeDisabled();
  });

  it('blocks moving one normalized check away from a shared source service', () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-move',
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
        restaurantCheckId: 'check-a',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: {
        items: [
          {
            ...tableA,
            openDrafts: [
              {
                saleId: 'sale-move',
                saleNumber: 'VTA-N-000001',
                suspendedAt: '2026-05-14T10:00:00.000Z',
                suspendedBy: 'user-1',
                total: 10,
              },
              {
                saleId: 'sale-shared',
                saleNumber: 'VTA-N-000003',
                suspendedAt: '2026-05-14T10:01:00.000Z',
                suspendedBy: 'user-1',
                total: 15,
              },
            ],
          },
          { ...tableB, openDrafts: [] },
        ],
      },
      isLoading: false,
      error: null,
    });
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-transfer'));
    const select = screen.getByTestId('transfer-modal-table-select') as HTMLSelectElement;
    expect(Array.from(select.options).find(option => option.value === 'rt-b')).toBeDisabled();
    expect(screen.getByTestId('transfer-modal-shared-service-hint')).toHaveTextContent(
      /varias cuentas abiertas/
    );
  });

  it('prevents a table split from leaving an empty source check', async () => {
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    seedItems([
      { id: 'item-1', productName: 'Pizza', quantity: 1, unitPrice: 100, total: 100 },
      { id: 'item-2', productName: 'Coca', quantity: 1, unitPrice: 5, total: 5 },
    ]);
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    fireEvent.click(screen.getByTestId('split-modal-toggle-all'));

    expect(screen.getByTestId('split-modal-source-required')).toHaveTextContent(
      /Deje al menos un producto/
    );
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('button', { name: /dividir cuenta/i })).toBeDisabled();
    expect(splitDraftMutateAsync).not.toHaveBeenCalled();
  });

  it('locks every split payload control while the critical command is pending', async () => {
    criticalPendingMock.splitDraft = true;
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    seedItems([
      { id: 'item-1', productName: 'Pizza', quantity: 1, unitPrice: 100, total: 100 },
      { id: 'item-2', productName: 'Coca', quantity: 1, unitPrice: 5, total: 5 },
    ]);

    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));

    expect(screen.getByTestId('split-modal-toggle-all')).toBeDisabled();
    expect(screen.getByTestId('split-modal-item-item-1')).toBeDisabled();
    expect(screen.getByTestId('split-modal-table-select')).toBeDisabled();
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('button', { name: /dividiendo/i })).toBeDisabled();
  });

  it('omits label when the operator picks a real table (label only applies to free-text)', async () => {
    splitDraftMutateAsync.mockResolvedValue({
      source: { id: 'sale-split' },
      created: {
        id: 'new-2',
        saleNumber: 'VTA-N-000020',
        suspendedLabel: 'Mesa B',
      },
    });
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
        suspendedLabel: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA, tableB] },
      isLoading: false,
      error: null,
    });
    seedItems([
      { id: 'item-1', productName: 'Pizza', quantity: 1, unitPrice: 100, total: 100 },
      { id: 'item-2', productName: 'Coca', quantity: 1, unitPrice: 5, total: 5 },
    ]);
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    fireEvent.click(screen.getByTestId('split-modal-item-item-1'));
    // Pick a real table (rt-b) — the label input is hidden so the
    // operator cannot type one, and the payload must omit it.
    const tableSelect = screen.getByTestId('split-modal-table-select') as HTMLSelectElement;
    fireEvent.change(tableSelect, { target: { value: 'rt-b' } });
    expect(screen.queryByTestId('split-modal-label-input')).toBeNull();
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', {
      name: /dividir cuenta/i,
    });
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(splitDraftMutateAsync).toHaveBeenCalledWith({
        sourceSaleId: 'sale-split',
        saleItemIds: ['item-1'],
        tableId: 'rt-b',
        label: undefined,
      })
    );
  });

  it('keeps free-text splitting available for a draft that has no physical table', async () => {
    splitDraftMutateAsync.mockResolvedValue({
      source: { id: 'sale-split' },
      created: {
        id: 'new-1',
        saleNumber: 'VTA-N-000011',
        suspendedLabel: 'Comensal 2',
      },
    });
    mockListDrafts([
      makeDraft({
        id: 'sale-split',
        itemCount: 1,
        tableId: null,
        tableName: null,
        suspendedLabel: 'Barra',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    seedItems([
      { id: 'item-1', productName: 'Pizza', quantity: 1, unitPrice: 100, total: 100 },
      { id: 'item-2', productName: 'Coca', quantity: 1, unitPrice: 5, total: 5 },
    ]);
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    fireEvent.click(screen.getByTestId('split-modal-item-item-1'));
    const tableSelect = screen.getByTestId('split-modal-table-select') as HTMLSelectElement;
    expect(tableSelect).toHaveValue('__clear__');
    const labelInput = (await screen.findByTestId('split-modal-label-input')) as HTMLInputElement;
    fireEvent.change(labelInput, { target: { value: 'Comensal 2' } });
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', {
      name: /dividir cuenta/i,
    });
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(splitDraftMutateAsync).toHaveBeenCalledWith({
        sourceSaleId: 'sale-split',
        saleItemIds: ['item-1'],
        tableId: null,
        label: 'Comensal 2',
      })
    );
  });

  it('keeps the split modal open and surfaces a localized hint on mutation error', async () => {
    splitDraftMutateAsync.mockRejectedValue(
      Object.assign(new Error('boom'), {
        data: { errorCode: 'SALE_SPLIT_INVALID_STATUS' },
      })
    );
    mockListDrafts([
      makeDraft({
        id: 'sale-err',
        itemCount: 2,
        tableId: 'rt-a',
        tableName: 'Mesa A',
      }),
    ]);
    restaurantTablesListMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    restaurantTablesListWithDraftStatusMock.mockReturnValue({
      data: { items: [tableA] },
      isLoading: false,
      error: null,
    });
    seedItems([
      { id: 'item-1', productName: 'Pizza', quantity: 1, unitPrice: 100, total: 100 },
      { id: 'item-2', productName: 'Coca', quantity: 1, unitPrice: 5, total: 5 },
    ]);
    renderPanel();
    fireEvent.click(screen.getByTestId('suspended-draft-split'));
    fireEvent.click(screen.getByTestId('split-modal-item-item-1'));
    const dialog = await screen.findByRole('dialog');
    const confirm = within(dialog).getByRole('button', {
      name: /dividir cuenta/i,
    });
    fireEvent.click(confirm);
    await waitFor(() => expect(screen.getByTestId('split-modal-error')).toBeDefined());
    // Modal stays open for retry — assertion that the table select is
    // still in the DOM.
    expect(screen.getByTestId('split-modal-table-select')).toBeDefined();
    expect(toastSuccess).not.toHaveBeenCalled();
  });
});
