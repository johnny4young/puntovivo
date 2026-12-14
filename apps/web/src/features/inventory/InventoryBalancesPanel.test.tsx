import { beforeAll, describe, expect, it, vi } from 'vitest';
import { act, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18next from 'i18next';
import { render } from '@/test/utils';
import type { InventoryBalancesBySiteResult } from '@/types';
import { InventoryBalancesPanel, type InventoryBalancesPanelSite } from './InventoryBalancesPanel';

type BalancesQueryResult = {
  data: InventoryBalancesBySiteResult | undefined;
  isLoading: boolean;
  error: Error | null;
  refetch: () => void;
};

let balancesQueryResult: BalancesQueryResult;
const balancesQuerySpy = vi.fn();
const bothSites = [
  { id: 'site-primary', name: 'Main Site' },
  { id: 'site-secondary', name: 'Warehouse' },
];
let destinationSites = bothSites;
let serialQueryItems: Array<{ id: string; serialNumber: string }> = [];
let lotQueryItems: Array<{
  id: string;
  lotNumber: string;
  expiresAt: string | null;
  status: string;
  onHand: number;
}> = [];
let capturedCreateOptions: { onSuccess?: () => Promise<unknown> } | null = null;

const balancesInvalidate = vi.fn(async () => undefined);
const stockInvalidate = vi.fn(async () => undefined);
const productStockInvalidate = vi.fn(async () => undefined);

const transferMutationState = {
  mutateAsync: vi.fn(async () => undefined),
  reset: vi.fn(),
  isPending: false,
  error: null as Error | null,
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      inventory: {
        listBalancesBySite: { invalidate: balancesInvalidate },
        listStock: { invalidate: stockInvalidate },
        productStock: { invalidate: productStockInvalidate },
      },
      transfers: { list: { invalidate: vi.fn(async () => undefined) } },
      productSerials: {
        list: { invalidate: vi.fn(async () => undefined) },
        lookup: { invalidate: vi.fn(async () => undefined) },
      },
      inventoryLots: {
        list: { invalidate: vi.fn(async () => undefined) },
      },
      products: {
        list: { invalidate: vi.fn(async () => undefined) },
        search: { invalidate: vi.fn(async () => undefined) },
      },
    }),
    inventory: {
      listBalancesBySite: {
        useQuery: (input: { siteId: string }) => {
          balancesQuerySpy(input);
          return balancesQueryResult;
        },
      },
    },
    productSerials: {
      list: {
        useQuery: () => ({ data: { items: serialQueryItems }, isLoading: false, error: null }),
      },
    },
    inventoryLots: {
      list: {
        useQuery: () => ({ data: { items: lotQueryItems }, isLoading: false, error: null }),
      },
    },
    transfers: {
      destinations: { useQuery: () => ({ data: destinationSites }) },
      create: {
        useMutation: (_opts: unknown) => transferMutationState,
      },
      list: {
        useQuery: () => ({
          data: { items: [] },
          isLoading: false,
          error: null,
          refetch: vi.fn(),
        }),
      },
      void: {
        useMutation: (_opts: unknown) => ({
          mutate: vi.fn(),
          mutateAsync: vi.fn(async () => undefined),
          reset: vi.fn(),
          isPending: false,
          error: null,
        }),
      },
      receive: {
        useMutation: (_opts: unknown) => ({
          mutate: vi.fn(),
          mutateAsync: vi.fn(async () => undefined),
          reset: vi.fn(),
          isPending: false,
          error: null,
        }),
      },
      getById: {
        useQuery: (_input: { id: string }, _opts: unknown) => ({
          data: undefined,
          isLoading: false,
          error: null,
          refetch: vi.fn(),
        }),
      },
    },
  },
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    path: string,
    options: {
      onSuccess?: () => Promise<unknown>;
    }
  ) => {
    if (path === 'transfers.create') {
      capturedCreateOptions = options;
    }
    return transferMutationState;
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

const primarySite: InventoryBalancesPanelSite = {
  id: 'site-primary',
  name: 'Main Site',
  isActive: true,
};

const secondarySite: InventoryBalancesPanelSite = {
  id: 'site-secondary',
  name: 'Warehouse',
  isActive: true,
};

const inactiveSite: InventoryBalancesPanelSite = {
  id: 'site-inactive',
  name: 'Inactive Site',
  isActive: false,
};

const primaryBalances: InventoryBalancesBySiteResult = {
  siteId: primarySite.id,
  items: [
    {
      id: 'balance-1',
      tenantId: 'tenant-1',
      siteId: primarySite.id,
      productId: 'product-1',
      productName: 'Cable 2.5m',
      productSku: 'CABLE-25',
      onHand: 12.5,
      reserved: 0,
      available: 12.5,
      minStock: 2,
      isLowStock: false,
      updatedAt: new Date().toISOString(),
    },
  ],
  summary: {
    totalOnHand: 12.5,
    totalReserved: 0,
    totalAvailable: 12.5,
    lowStockCount: 0,
    productsTracked: 1,
  },
};

function setBalancesResult(partial?: Partial<BalancesQueryResult>): void {
  balancesQueryResult = {
    data: primaryBalances,
    isLoading: false,
    error: null,
    refetch: vi.fn(),
    ...partial,
  };
}

describe('InventoryBalancesPanel', () => {
  beforeAll(async () => {
    await i18next.changeLanguage('en');
  });

  it('renders balance rows and summary totals for the selected site', () => {
    setBalancesResult();
    render(<InventoryBalancesPanel sites={[primarySite, secondarySite]} sitesLoading={false} />);

    expect(screen.getByText('Cable 2.5m')).toBeInTheDocument();
    expect(screen.getByText('CABLE-25')).toBeInTheDocument();
    expect(screen.getAllByText('12.5').length).toBeGreaterThan(0);
    expect(screen.getByText('Total on hand')).toBeInTheDocument();
  });

  it('shows a fallback message when no active sites are configured', () => {
    setBalancesResult();
    render(<InventoryBalancesPanel sites={[inactiveSite]} sitesLoading={false} />);

    expect(
      screen.getByText('No active sites yet. Create one to start tracking per-site stock.')
    ).toBeInTheDocument();
  });

  it('invalidates site and aggregate inventory reads after a transfer succeeds', async () => {
    setBalancesResult();
    balancesInvalidate.mockClear();
    stockInvalidate.mockClear();
    productStockInvalidate.mockClear();

    render(<InventoryBalancesPanel sites={[primarySite, secondarySite]} sitesLoading={false} />);
    expect(capturedCreateOptions?.onSuccess).toBeInstanceOf(Function);

    await act(async () => {
      await capturedCreateOptions?.onSuccess?.();
    });

    expect(balancesInvalidate).toHaveBeenCalled();
    expect(stockInvalidate).toHaveBeenCalled();
    expect(productStockInvalidate).toHaveBeenCalled();
  });

  it('drives tRPC with the newly chosen site when the selector changes', async () => {
    setBalancesResult();
    balancesQuerySpy.mockClear();

    render(<InventoryBalancesPanel sites={[primarySite, secondarySite]} sitesLoading={false} />);

    const user = userEvent.setup();
    await user.selectOptions(screen.getByLabelText('Site'), secondarySite.id);

    const lastCall = balancesQuerySpy.mock.calls.at(-1)?.[0];
    expect(lastCall).toEqual({ siteId: secondarySite.id });
  });

  it('disables the Transfer stock button until the business has two active sites', () => {
    setBalancesResult();
    destinationSites = bothSites.slice(0, 1);
    const { rerender } = render(
      <InventoryBalancesPanel sites={[primarySite]} sitesLoading={false} />
    );
    expect(screen.getByRole('button', { name: /Transfer stock/i })).toBeDisabled();

    // A paired terminal lists only its own site and can still ship to another.
    destinationSites = bothSites;
    rerender(<InventoryBalancesPanel sites={[primarySite]} sitesLoading />);
    rerender(<InventoryBalancesPanel sites={[primarySite]} sitesLoading={false} />);
    expect(screen.getByRole('button', { name: /Transfer stock/i })).toBeEnabled();
  });

  it('opens the transfer modal and blocks submission when required fields are missing', async () => {
    setBalancesResult();
    transferMutationState.mutateAsync.mockClear();

    render(<InventoryBalancesPanel sites={[primarySite, secondarySite]} sitesLoading={false} />);

    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: /Transfer stock/i }));

    const submitButton = await screen.findByRole('button', { name: 'Transfer' });
    expect(submitButton).toBeDisabled();
    expect(screen.getByRole('combobox', { name: 'From site' })).toBeDisabled();

    expect(screen.getByText('Transfer stock between sites')).toBeInTheDocument();
    expect(transferMutationState.mutateAsync).not.toHaveBeenCalled();
  });

  it('selects exact serialized identities and derives transfer quantity from them', async () => {
    serialQueryItems = [
      { id: 'serial-1', serialNumber: 'SCN-001' },
      { id: 'serial-2', serialNumber: 'SCN-002' },
    ];
    setBalancesResult({
      data: {
        ...primaryBalances,
        items: [{ ...primaryBalances.items[0]!, tracksSerials: true, onHand: 2, available: 2 }],
      },
    });
    transferMutationState.mutateAsync.mockClear();

    render(<InventoryBalancesPanel sites={[primarySite, secondarySite]} sitesLoading={false} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: /Transfer stock/i }));
    await user.selectOptions(await screen.findByRole('combobox', { name: 'Product' }), 'product-1');
    await user.click(screen.getByRole('checkbox', { name: 'SCN-001' }));
    await user.click(screen.getByRole('checkbox', { name: 'SCN-002' }));

    expect(screen.getByRole('spinbutton', { name: /Quantity/ })).toHaveValue(2);
    expect(screen.getByRole('spinbutton', { name: /Quantity/ })).toHaveAttribute('readonly');
    await user.click(screen.getByRole('button', { name: 'Transfer' }));
    expect(transferMutationState.mutateAsync).toHaveBeenCalledWith(
      expect.objectContaining({
        items: [
          expect.objectContaining({
            productId: 'product-1',
            quantity: 2,
            serialIds: ['serial-1', 'serial-2'],
          }),
        ],
      })
    );
    serialQueryItems = [];
  });

  it('moves exact lot quantities instead of an aggregate stock number', async () => {
    lotQueryItems = [
      {
        id: 'lot-1',
        lotNumber: 'BATCH-001',
        expiresAt: '2027-05-31',
        status: 'active',
        onHand: 4.5,
      },
    ];
    setBalancesResult({
      data: {
        ...primaryBalances,
        items: [
          {
            ...primaryBalances.items[0]!,
            tracksLots: true,
            onHand: 4.5,
            available: 4.5,
          },
        ],
      },
    });
    transferMutationState.mutateAsync.mockClear();

    render(<InventoryBalancesPanel sites={[primarySite, secondarySite]} sitesLoading={false} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: /Transfer stock/i }));
    await user.selectOptions(await screen.findByRole('combobox', { name: 'Product' }), 'product-1');
    await user.type(screen.getByLabelText('Quantity from lot BATCH-001'), '1.25');
    expect(screen.getByRole('spinbutton', { name: /Quantity Available at origin/ })).toHaveValue(
      1.25
    );
    await user.click(screen.getByRole('button', { name: 'Transfer' }));

    expect(transferMutationState.mutateAsync).toHaveBeenCalledWith(
      expect.objectContaining({
        items: [
          expect.objectContaining({
            productId: 'product-1',
            quantity: 1.25,
            lotAllocations: [{ lotId: 'lot-1', quantity: 1.25 }],
          }),
        ],
      })
    );
    lotQueryItems = [];
  });
});
