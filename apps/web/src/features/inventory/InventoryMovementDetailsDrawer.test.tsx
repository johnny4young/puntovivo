/**
 * InventoryMovementDetailsDrawer tests.
 *
 * Covers:
 * - trimmed movement fields, unattributed site, em-dash placeholders, close action, null item;
 * - clickable source document link opening PurchaseDetailsModal, SaleDetailsModal, and
 *   InventoryTransferDetailsModal on demand;
 * - onExchangeStarted closing modal/drawer and navigating to /sales;
 * - static reference text when the movement has no source to open;
 * - multi-lot cards, untouched lot cost adjustment modal with live delta, and blocked states;
 * - zero serious accessibility violations.
 *
 * @module features/inventory/InventoryMovementDetailsDrawer.test
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { AppRouter } from '@puntovivo/server';
import type { inferRouterOutputs } from '@trpc/server';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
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

type SourceQueryResult = inferRouterOutputs<AppRouter>['inventory']['resolveMovementSource'];

let resolveSourceState: { data: SourceQueryResult | undefined; isLoading: boolean; error: null } = {
  data: { source: null, lots: [] },
  isLoading: false,
  error: null,
};

const mutateMock = vi.fn();
let mutationError: Error | null = null;
const invalidateMock = vi.fn().mockResolvedValue(undefined);
const refetchMock = vi.fn();
let sourceQueryOptions: unknown;
let mutationOptionsCapture:
  { onSuccess?: () => Promise<void> | void; onError?: (err: unknown) => void } | undefined;

vi.mock('@/lib/trpc', () => ({
  trpc: {
    inventory: {
      resolveMovementSource: {
        useQuery: (_input: unknown, options: unknown) => {
          sourceQueryOptions = options;
          return { ...resolveSourceState, refetch: refetchMock };
        },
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
        if (mutationError) options?.onError?.(mutationError);
        else void options?.onSuccess?.();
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
    refetchMock.mockClear();
    mutationOptionsCapture = undefined;
    mutationError = null;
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

  it('renders static reference text when the movement has no source to open', () => {
    render(
      <InventoryMovementDetailsDrawer
        item={{ ...item, reference: 'manual-adjustment' }}
        onClose={vi.fn()}
      />
    );

    expect(screen.queryByTestId('movement-source-link')).not.toBeInTheDocument();
    expect(screen.getByText('manual-adjustment')).toBeInTheDocument();
  });

  it('mounts PurchaseDetailsModal and InventoryTransferDetailsModal only when source link is clicked', async () => {
    resolveSourceState = {
      data: {
        source: {
          kind: 'purchase',
          id: 'pur-1',
          label: 'COM-000001',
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

    // The document can be returned or voided in there, so the cards must not wait for a remount.
    expect(sourceQueryOptions).toMatchObject({ staleTime: 0 });
    expect(refetchMock).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText('Close purchase modal'));
    expect(refetchMock).toHaveBeenCalledOnce();
    expect(screen.queryByTestId('mock-purchase-details-modal')).not.toBeInTheDocument();

    resolveSourceState = {
      data: {
        source: {
          kind: 'transfer',
          id: 'trf-7',
          label: 'Main Store → North Branch',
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
          label: 'VTA-000042',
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
          label: 'COM-000002',
        },
        lots: [
          {
            id: 'lot-open',
            lotNumber: 'L-100',
            onHand: 10,
            unitCost: 10,
            carryingValueCents: 10000,
            valuationVersion: 3,
            blockedReason: null,
          },
          {
            id: 'lot-consumed',
            lotNumber: 'L-101',
            onHand: 4,
            unitCost: 10,
            carryingValueCents: 4000,
            valuationVersion: 3,
            blockedReason: 'consumed',
          },
          {
            id: 'lot-payable',
            lotNumber: 'L-102',
            onHand: 5,
            unitCost: 10,
            carryingValueCents: 5000,
            valuationVersion: 3,
            blockedReason: 'payable_linked',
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
      expectedVersion: 3,
      reason: 'Typo in invoice line cost',
    });
    expect(mutationOptionsCapture).toBeDefined();
    await waitFor(() => {
      expect(invalidateMock).toHaveBeenCalled();
    });
  });

  it('keeps the exact receipt value for an untouched cost and refreshes the card when a save fails', async () => {
    resolveSourceState = {
      data: {
        source: null,
        lots: [
          {
            id: 'lot-1',
            lotNumber: 'L-1',
            onHand: 60,
            unitCost: 833.33,
            carryingValueCents: 5000000,
            valuationVersion: 1,
            blockedReason: null,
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
    fireEvent.click(screen.getByTestId('adjust-lot-cost-lot-1'));
    await screen.findByTestId('lot-unit-cost-adjustment-form');
    expect(screen.getByTestId('lot-cost-projected-value')).toHaveTextContent(/50,000/);
    expect(screen.getByTestId('lot-cost-delta-value')).not.toHaveTextContent(/[1-9]/);

    fireEvent.change(screen.getByTestId('lot-unit-cost-reason'), {
      target: { value: 'Typo in invoice line cost' },
    });
    fireEvent.submit(screen.getByTestId('lot-unit-cost-adjustment-form'));
    expect(mutateMock).not.toHaveBeenCalled();
    expect(screen.getByTestId('lot-unit-cost-error')).toHaveTextContent(/must differ/i);

    act(() => mutationOptionsCapture?.onError?.(new Error('rejected')));
    expect(invalidateMock).toHaveBeenCalledOnce();
  });

  it('corrects by exact lot total when the unit cost cannot express it', async () => {
    resolveSourceState = {
      data: {
        source: null,
        lots: [
          {
            id: 'lot-1',
            lotNumber: 'L-1',
            onHand: 1000,
            unitCost: 0.04,
            carryingValueCents: 3550,
            valuationVersion: 1,
            blockedReason: null,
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
    fireEvent.click(screen.getByTestId('adjust-lot-cost-lot-1'));
    await screen.findByTestId('lot-unit-cost-adjustment-form');
    expect(screen.getByText(/catalog cost does not change/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('radio', { name: 'Lot total' }));
    const total = screen.getByLabelText('New value');
    expect(total).toHaveValue(35.5);
    fireEvent.change(screen.getByTestId('lot-unit-cost-reason'), {
      target: { value: 'Typo in invoice line cost' },
    });
    fireEvent.submit(screen.getByTestId('lot-unit-cost-adjustment-form'));
    expect(screen.getByTestId('lot-unit-cost-error')).toHaveTextContent(/must differ/i);
    expect(mutateMock).not.toHaveBeenCalled();

    fireEvent.change(total, { target: { value: '36.5' } });
    expect(screen.getByTestId('lot-cost-projected-value')).toHaveTextContent('0.04');
    expect(screen.getByTestId('lot-cost-delta-value')).toHaveTextContent(/\+.*1\.00/);
    fireEvent.submit(screen.getByTestId('lot-unit-cost-adjustment-form'));
    expect(mutateMock).toHaveBeenCalledWith({
      lotId: 'lot-1',
      newTotalValue: 36.5,
      expectedVersion: 1,
      reason: 'Typo in invoice line cost',
    });
    await waitFor(() => expect(invalidateMock).toHaveBeenCalled());
  });

  describe('when the lot changes while its cost dialog is open', () => {
    const lot = {
      id: 'lot-1',
      lotNumber: 'L-1',
      onHand: 5,
      unitCost: 10,
      carryingValueCents: 5000,
      valuationVersion: 1,
      blockedReason: null,
    } satisfies SourceQueryResult['lots'][number];
    const showLots = (...lots: SourceQueryResult['lots']) => {
      resolveSourceState = { data: { source: null, lots }, isLoading: false, error: null };
    };
    const ui = () => (
      <ToastProvider>
        <InventoryMovementDetailsDrawer item={item} onClose={vi.fn()} />
      </ToastProvider>
    );
    const openDialog = async () => {
      showLots(lot);
      const { rerender } = render(ui());
      fireEvent.click(screen.getByTestId('adjust-lot-cost-lot-1'));
      const form = await screen.findByTestId('lot-unit-cost-adjustment-form');
      const refetchTo = (...lots: SourceQueryResult['lots']) => {
        showLots(...lots);
        rerender(ui());
      };
      return { form, refetchTo };
    };
    const type = (testId: string, value: string) =>
      fireEvent.change(screen.getByTestId(testId), { target: { value } });

    it('retries a rejected save against the refreshed lot without retyping', async () => {
      const { form, refetchTo } = await openDialog();
      fireEvent.click(screen.getByTestId('lot-cost-basis-total'));
      type('lot-unit-cost-input', '55');
      type('lot-unit-cost-reason', 'Typo in invoice line cost');
      mutationError = Object.assign(new Error('stale'), {
        data: { errorCode: 'STALE_VERSION' },
      });
      fireEvent.submit(form);
      expect(mutateMock).toHaveBeenLastCalledWith(expect.objectContaining({ expectedVersion: 1 }));

      // A total correction elsewhere can move the value and keep the rounded unit cost.
      refetchTo({ ...lot, carryingValueCents: 5002, valuationVersion: 2 });
      expect(screen.getByTestId('lot-unit-cost-error')).toHaveTextContent(/another user/i);
      expect(form).toHaveTextContent('50.02');
      expect(screen.getByTestId('lot-cost-delta-value')).toHaveTextContent('4.98');
      expect(screen.getByTestId('lot-unit-cost-input')).toHaveValue(55);

      mutationError = null;
      fireEvent.submit(form);
      expect(mutateMock).toHaveBeenLastCalledWith({
        lotId: 'lot-1',
        newTotalValue: 55,
        expectedVersion: 2,
        reason: 'Typo in invoice line cost',
      });
      await waitFor(() => expect(form).not.toBeInTheDocument());
    });

    it('announces a background change to a typed correction and follows it otherwise', async () => {
      const { form, refetchTo } = await openDialog();
      refetchTo({ ...lot, unitCost: 11, carryingValueCents: 5500, valuationVersion: 2 });
      expect(screen.getByTestId('lot-unit-cost-input')).toHaveValue(11);
      expect(screen.queryByTestId('lot-unit-cost-error')).not.toBeInTheDocument();

      type('lot-unit-cost-input', '12');
      refetchTo({ ...lot, unitCost: 13, carryingValueCents: 6500, valuationVersion: 3 });
      expect(screen.getByTestId('lot-unit-cost-error')).toHaveTextContent(/another user/i);
      expect(screen.getByTestId('lot-cost-delta-value')).toHaveTextContent('-$5.00');

      type('lot-unit-cost-reason', 'Typo in invoice line cost');
      fireEvent.submit(form);
      expect(mutateMock).toHaveBeenCalledWith(
        expect.objectContaining({ newUnitCost: 12, expectedVersion: 3 })
      );
      await waitFor(() => expect(form).not.toBeInTheDocument());
    });

    it('withdraws the save once the lot is no longer eligible or disappears', async () => {
      const { form, refetchTo } = await openDialog();
      type('lot-unit-cost-input', '12');
      type('lot-unit-cost-reason', 'Typo in invoice line cost');
      refetchTo({
        ...lot,
        onHand: 0,
        carryingValueCents: 0,
        valuationVersion: 2,
        blockedReason: 'not_active',
      });
      expect(screen.getByTestId('lot-unit-cost-error')).toHaveTextContent(/active lots/i);
      expect(screen.getByRole('button', { name: 'Save cost' })).toBeDisabled();
      fireEvent.submit(form);
      expect(mutateMock).not.toHaveBeenCalled();

      refetchTo();
      expect(form).not.toBeInTheDocument();
      expect(screen.getByTestId('inventory-movement-details-drawer')).toBeInTheDocument();
    });
  });

  it('has no serious accessibility violations', async () => {
    resolveSourceState = {
      data: {
        source: {
          kind: 'purchase',
          id: 'pur-1',
          label: 'COM-000001',
        },
        lots: [
          {
            id: 'lot-open',
            lotNumber: 'L-100',
            onHand: 10,
            unitCost: 10,
            carryingValueCents: 10000,
            valuationVersion: 3,
            blockedReason: null,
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
