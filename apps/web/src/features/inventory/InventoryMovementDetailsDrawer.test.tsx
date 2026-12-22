/**
 * InventoryMovementDetailsDrawer tests.
 *
 * Covers:
 * - trimmed movement fields, unattributed site, em-dash placeholders, close action, null item;
 * - clickable source document link opening PurchaseDetailsModal, SaleDetailsModal, and
 *   InventoryTransferDetailsModal lazily and conditionally;
 * - onExchangeStarted closing modal/drawer and navigating to /sales;
 * - static reference text when source is null or canOpen is false;
 * - multi-lot cards, untouched lot cost adjustment modal with live delta, and blocked states;
 * - zero serious accessibility violations.
 *
 * @module features/inventory/InventoryMovementDetailsDrawer.test
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import i18next from 'i18next';
import { render } from '@/test/utils';
import { ToastProvider } from '@/components/feedback/ToastProvider';
import type { InventoryMovement } from '@/types';
import { assertNoA11yViolations } from '@/test/a11y';
import { InventoryMovementDetailsDrawer } from './InventoryMovementDetailsDrawer';

const navigateMock = vi.fn();
vi.mock('react-router', async importOriginal => {
  const actual = await importOriginal<typeof import('react-router')>();
  return {
    ...actual,
    useNavigate: () => navigateMock,
  };
});

interface SourceQueryResult {
  source: {
    kind: 'sale' | 'purchase' | 'transfer' | 'return';
    id: string;
    parentId: string | null;
    parentKind: 'sale' | 'purchase' | null;
    label: string;
    canOpen: boolean;
  } | null;
  lots: Array<{
    id: string;
    lotNumber: string;
    siteId: string;
    productId: string;
    onHand: number;
    unitCost: number;
    carryingValueCents: number | null;
    status: string;
    canAdjustUnitCost: boolean;
    blockedReason:
      | 'consumed'
      | 'not_active'
      | 'recalled'
      | 'active_count'
      | 'blended_lot'
      | 'origin_not_verifiable'
      | 'legacy_valuation_unadopted'
      | 'payable_linked'
      | 'voided_purchase'
      | null;
    hasLinkedPayable: boolean;
  }>;
}

let resolveSourceState: { data: SourceQueryResult | undefined; isLoading: boolean; error: null } = {
  data: { source: null, lots: [] },
  isLoading: false,
  error: null,
};

const mutateMock = vi.fn();
const invalidateMock = vi.fn().mockResolvedValue(undefined);
let mutationOptionsCapture: { onSuccess?: () => Promise<void> | void } | undefined;

vi.mock('@/lib/trpc', () => ({
  trpc: {
    inventory: {
      resolveMovementSource: {
        useQuery: () => resolveSourceState,
      },
    },
    useUtils: () => ({
      inventory: {
        listMovements: { invalidate: invalidateMock },
        listStock: { invalidate: invalidateMock },
        resolveMovementSource: { invalidate: invalidateMock },
      },
      inventoryLots: {
        list: { invalidate: invalidateMock },
        expiring: { invalidate: invalidateMock },
      },
    }),
  },
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    _path: string,
    options?: { onSuccess?: () => Promise<void> | void; onError?: (err: unknown) => void }
  ) => {
    mutationOptionsCapture = options;
    return {
      mutate: (input: unknown) => {
        mutateMock(input);
        void options?.onSuccess?.();
      },
      isPending: false,
    };
  },
}));

vi.mock('@/features/sales/SaleDetailsModal', () => ({
  SaleDetailsModal: ({
    saleId,
    onClose,
    onExchangeStarted,
  }: {
    saleId: string;
    onClose: () => void;
    onExchangeStarted?: () => void;
  }) => (
    <div data-testid="mock-sale-details-modal">
      <span>Sale modal: {saleId}</span>
      <button type="button" onClick={onExchangeStarted}>
        Start exchange
      </button>
      <button type="button" onClick={onClose}>
        Close sale modal
      </button>
    </div>
  ),
}));

vi.mock('@/features/purchases/PurchaseDetailsModal', () => ({
  PurchaseDetailsModal: ({ purchaseId, onClose }: { purchaseId: string; onClose: () => void }) => (
    <div data-testid="mock-purchase-details-modal">
      <span>Purchase modal: {purchaseId}</span>
      <button type="button" onClick={onClose}>
        Close purchase modal
      </button>
    </div>
  ),
}));

vi.mock('@/features/inventory/InventoryTransferDetailsModal', () => ({
  InventoryTransferDetailsModal: ({
    transferId,
    onClose,
  }: {
    transferId: string;
    onClose: () => void;
  }) => (
    <div data-testid="mock-transfer-details-modal">
      <span>Transfer modal: {transferId}</span>
      <button type="button" onClick={onClose}>
        Close transfer modal
      </button>
    </div>
  ),
}));

const item = {
  id: 'm-1',
  tenantId: 't-1',
  productId: 'p-1',
  productName: 'Arroz Diana 500g',
  productSku: 'ABR-0001',
  categoryName: 'Abarrotes',
  siteId: 'site-1',
  siteName: 'Main Store',
  type: 'purchase',
  quantity: 10,
  previousStock: 13,
  newStock: 23,
  reference: 'COM-000001',
  notes: 'Partial receipt',
  createdBy: 'u-1',
  createdAt: '2026-06-01T10:00:00.000Z',
} as InventoryMovement;

describe('InventoryMovementDetailsDrawer', () => {
  beforeEach(async () => {
    await i18next.changeLanguage('en');
    navigateMock.mockReset();
    mutateMock.mockReset();
    invalidateMock.mockClear();
    mutationOptionsCapture = undefined;
    resolveSourceState = { data: { source: null, lots: [] }, isLoading: false, error: null };
  });

  it('renders the trimmed movement fields and mounts no source modals by default', () => {
    render(
      <ToastProvider>
        <InventoryMovementDetailsDrawer item={item} onClose={vi.fn()} />
      </ToastProvider>
    );

    const drawer = screen.getByTestId('inventory-movement-details-drawer');
    expect(within(drawer).getByText('COM-000001')).toBeInTheDocument();
    expect(within(drawer).getByText('Partial receipt')).toBeInTheDocument();
    expect(within(drawer).getByText('23')).toBeInTheDocument();
    expect(within(drawer).getByText('+10')).toBeInTheDocument();
    expect(within(drawer).getByText('Main Store')).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Arroz Diana 500g' })).toBeInTheDocument();
    expect(screen.queryByTestId('mock-sale-details-modal')).not.toBeInTheDocument();
    expect(screen.queryByTestId('mock-purchase-details-modal')).not.toBeInTheDocument();
    expect(screen.queryByTestId('mock-transfer-details-modal')).not.toBeInTheDocument();
  });

  it('labels historical movements whose site cannot be attributed', () => {
    render(
      <InventoryMovementDetailsDrawer
        item={{ ...item, siteId: null, siteName: null }}
        onClose={vi.fn()}
      />
    );

    expect(screen.getByText('Historical movement without site attribution')).toBeInTheDocument();
  });

  it('renders an em-dash for an empty reference and notes', () => {
    const bare: InventoryMovement = { ...item };
    delete (bare as Partial<InventoryMovement>).reference;
    delete (bare as Partial<InventoryMovement>).notes;
    render(<InventoryMovementDetailsDrawer item={bare} onClose={vi.fn()} />);

    const drawer = screen.getByTestId('inventory-movement-details-drawer');
    expect(within(drawer).getAllByText('—').length).toBeGreaterThanOrEqual(2);
  });

  it('calls onClose when the Close footer action is clicked', () => {
    const onClose = vi.fn();
    render(<InventoryMovementDetailsDrawer item={item} onClose={onClose} />);

    fireEvent.click(screen.getByRole('button', { name: /^(close|cerrar)$/i }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('stays closed when item is null', () => {
    render(<InventoryMovementDetailsDrawer item={null} onClose={vi.fn()} />);

    expect(screen.queryByTestId('inventory-movement-details-drawer')).not.toBeInTheDocument();
  });

  it('renders static reference text when source cannot be opened', () => {
    resolveSourceState = {
      data: {
        source: {
          kind: 'purchase',
          id: 'pur-99',
          parentId: null,
          parentKind: null,
          label: 'COM-000099',
          canOpen: false,
        },
        lots: [],
      },
      isLoading: false,
      error: null,
    };

    render(
      <ToastProvider>
        <InventoryMovementDetailsDrawer item={item} onClose={vi.fn()} />
      </ToastProvider>
    );

    expect(screen.queryByTestId('movement-source-link')).not.toBeInTheDocument();
    expect(screen.getByText('COM-000099')).toBeInTheDocument();
  });

  it('lazily mounts PurchaseDetailsModal and InventoryTransferDetailsModal when source link is clicked', async () => {
    resolveSourceState = {
      data: {
        source: {
          kind: 'purchase',
          id: 'pur-1',
          parentId: null,
          parentKind: null,
          label: 'COM-000001',
          canOpen: true,
        },
        lots: [],
      },
      isLoading: false,
      error: null,
    };

    const { rerender } = render(<InventoryMovementDetailsDrawer item={item} onClose={vi.fn()} />);

    fireEvent.click(screen.getByTestId('movement-source-link'));
    await waitFor(() => {
      expect(screen.getByTestId('mock-purchase-details-modal')).toBeInTheDocument();
    });
    expect(screen.getByText('Purchase modal: pur-1')).toBeInTheDocument();

    fireEvent.click(screen.getByText('Close purchase modal'));
    expect(screen.queryByTestId('mock-purchase-details-modal')).not.toBeInTheDocument();

    resolveSourceState = {
      data: {
        source: {
          kind: 'transfer',
          id: 'trf-7',
          parentId: null,
          parentKind: null,
          label: 'Main Store → North Branch',
          canOpen: true,
        },
        lots: [],
      },
      isLoading: false,
      error: null,
    };
    rerender(<InventoryMovementDetailsDrawer item={{ ...item, id: 'm-2' }} onClose={vi.fn()} />);

    fireEvent.click(screen.getByTestId('movement-source-link'));
    await waitFor(() => {
      expect(screen.getByTestId('mock-transfer-details-modal')).toBeInTheDocument();
    });
    expect(screen.getByText('Transfer modal: trf-7')).toBeInTheDocument();
  });

  it('opens SaleDetailsModal and closes drawer + navigates to /sales on exchange start', async () => {
    const onClose = vi.fn();
    resolveSourceState = {
      data: {
        source: {
          kind: 'sale',
          id: 'sale-42',
          parentId: null,
          parentKind: null,
          label: 'VTA-000042',
          canOpen: true,
        },
        lots: [],
      },
      isLoading: false,
      error: null,
    };

    render(<InventoryMovementDetailsDrawer item={{ ...item, type: 'sale' }} onClose={onClose} />);

    fireEvent.click(screen.getByTestId('movement-source-link'));
    await waitFor(() => {
      expect(screen.getByTestId('mock-sale-details-modal')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Start exchange'));
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(navigateMock).toHaveBeenCalledWith('/sales');
    expect(screen.queryByTestId('mock-sale-details-modal')).not.toBeInTheDocument();
  });

  it('renders multi-lot cards, supports adjusting untouched lot unit cost, and shows blocked reasons', async () => {
    resolveSourceState = {
      data: {
        source: {
          kind: 'purchase',
          id: 'pur-2',
          parentId: null,
          parentKind: null,
          label: 'COM-000002',
          canOpen: true,
        },
        lots: [
          {
            id: 'lot-open',
            lotNumber: 'L-100',
            siteId: 'site-1',
            productId: 'p-1',
            onHand: 10,
            unitCost: 10,
            carryingValueCents: 10000,
            status: 'active',
            canAdjustUnitCost: true,
            blockedReason: null,
            hasLinkedPayable: false,
          },
          {
            id: 'lot-consumed',
            lotNumber: 'L-101',
            siteId: 'site-1',
            productId: 'p-1',
            onHand: 4,
            unitCost: 10,
            carryingValueCents: 4000,
            status: 'active',
            canAdjustUnitCost: false,
            blockedReason: 'consumed',
            hasLinkedPayable: false,
          },
          {
            id: 'lot-payable',
            lotNumber: 'L-102',
            siteId: 'site-1',
            productId: 'p-1',
            onHand: 5,
            unitCost: 10,
            carryingValueCents: 5000,
            status: 'active',
            canAdjustUnitCost: false,
            blockedReason: 'payable_linked',
            hasLinkedPayable: true,
          },
        ],
      },
      isLoading: false,
      error: null,
    };

    render(
      <ToastProvider>
        <InventoryMovementDetailsDrawer item={item} onClose={vi.fn()} />
      </ToastProvider>
    );

    expect(screen.getByTestId('movement-lot-card-lot-open')).toBeInTheDocument();
    expect(screen.getByTestId('movement-lot-card-lot-consumed')).toBeInTheDocument();
    expect(screen.getByTestId('movement-lot-card-lot-payable')).toBeInTheDocument();

    // Blocked cards hide adjust button and display explicit reason
    expect(screen.queryByTestId('adjust-lot-cost-lot-consumed')).not.toBeInTheDocument();
    expect(screen.getByTestId('lot-blocked-reason-lot-consumed')).toHaveTextContent(
      /already has sales, transfers, returns, or count variances/i
    );
    expect(screen.getByTestId('lot-blocked-reason-lot-payable')).toHaveTextContent(
      /supplier payable invoice/i
    );

    // Untouched lot opens adjustment modal
    fireEvent.click(screen.getByTestId('adjust-lot-cost-lot-open'));
    await waitFor(() => {
      expect(screen.getByTestId('lot-unit-cost-adjustment-form')).toBeInTheDocument();
    });

    fireEvent.change(screen.getByTestId('lot-unit-cost-input'), { target: { value: '12.5' } });
    expect(screen.getByTestId('lot-cost-projected-value')).toHaveTextContent(/125/);
    expect(screen.getByTestId('lot-cost-delta-value')).toHaveTextContent(/\+.*25/);

    fireEvent.change(screen.getByTestId('lot-unit-cost-reason'), {
      target: { value: 'Typo in invoice line cost' },
    });
    fireEvent.submit(screen.getByTestId('lot-unit-cost-adjustment-form'));

    expect(mutateMock).toHaveBeenCalledWith({
      lotId: 'lot-open',
      newUnitCost: 12.5,
      reason: 'Typo in invoice line cost',
    });
    expect(mutationOptionsCapture).toBeDefined();
    await waitFor(() => {
      expect(invalidateMock).toHaveBeenCalled();
    });
  });

  it('has no serious accessibility violations', async () => {
    resolveSourceState = {
      data: {
        source: {
          kind: 'purchase',
          id: 'pur-1',
          parentId: null,
          parentKind: null,
          label: 'COM-000001',
          canOpen: true,
        },
        lots: [
          {
            id: 'lot-open',
            lotNumber: 'L-100',
            siteId: 'site-1',
            productId: 'p-1',
            onHand: 10,
            unitCost: 10,
            carryingValueCents: 10000,
            status: 'active',
            canAdjustUnitCost: true,
            blockedReason: null,
            hasLinkedPayable: false,
          },
        ],
      },
      isLoading: false,
      error: null,
    };

    const { baseElement } = render(
      <InventoryMovementDetailsDrawer item={item} onClose={vi.fn()} />
    );
    await assertNoA11yViolations(baseElement);
  });
});
