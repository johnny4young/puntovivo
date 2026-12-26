import type { ButtonHTMLAttributes, ReactNode } from 'react';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import i18next from 'i18next';
import { render } from '@/test/utils';

const mocks = vi.hoisted(() => ({
  refundPolicy: {
    data: undefined as { requiresApproval: boolean } | undefined,
    isFetching: true,
    error: null as Error | null,
    refetch: vi.fn(),
  },
  voidPolicy: {
    data: { requiresApproval: false } as { requiresApproval: boolean } | undefined,
    isFetching: false,
    error: null as Error | null,
    refetch: vi.fn(),
  },
  approval: {
    views: [] as Array<{
      action: 'sale_refund';
      requestId: string | null;
      status: 'not_requested' | 'approved';
      decisionReason: string | null;
    }>,
    approvalRequestId: null as string | null,
    allApproved: false,
    isLoading: false,
    error: null as Error | null,
    isRequesting: false,
    requestApproval: vi.fn(),
    refetch: vi.fn(),
  },
  receiptHtmlFetch: vi.fn(),
  printSaleReceipt: vi.fn(),
  reprintSuccess: vi.fn(),
  returnErrorHandler: null as null | ((error: unknown) => void),
  previewReturnInvalidate: vi.fn(),
  toastSuccess: vi.fn(),
  toastInfo: vi.fn(),
  saleQueryError: null as Error | null,
  activeCashSession: {
    data: null as { id: string; registerName: string } | null,
    isLoading: false,
    isFetching: false,
    error: null as Error | null,
  },
  sale: {
    id: 'sale-1',
    saleNumber: 'VTA-0001',
    status: 'completed',
    paymentStatus: 'paid' as 'paid' | 'partially_refunded',
    // Collection state and return state are separate axes now, and the
    // component gates its buttons on returnState. Leaving it undefined made
    // every assertion below pass for the wrong reason: `undefined !== null`
    // hid the void button without any return having happened.
    returnState: null as null | 'partially_refunded' | 'refunded',
    receiptPresentationSnapshotVersion: null as number | null,
    cashSessionStatus: 'open' as 'open' | 'closed' | null,
    cashSessionRegisterName: 'Caja 1' as string | null,
    cashContributionAmount: 0,
    total: 125,
    currencyCode: 'COP',
    items: [],
    fiscalDocuments: [],
  },
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'manager-1', role: 'manager' } }),
}));

vi.mock('@/features/tenant/TenantProvider', () => ({
  useTenant: () => ({
    currentSite: { id: 'site-1', name: 'Central' },
    currentTenant: { id: 'tenant-1' },
  }),
}));

vi.mock('@/features/approvals/useManagerApproval', () => ({
  useManagerApproval: () => mocks.approval,
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: mocks.toastSuccess,
    info: mocks.toastInfo,
    warning: vi.fn(),
    error: vi.fn(),
  }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    name: string,
    options: {
      onSuccess?: (sale: typeof mocks.sale) => Promise<void>;
      onError?: (error: unknown) => void;
    }
  ) => {
    if (name === 'sales.getForReprint' && options.onSuccess)
      mocks.reprintSuccess.mockImplementation(options.onSuccess);
    if (name === 'sales.returnSale' && options.onError) mocks.returnErrorHandler = options.onError;
    return { mutateAsync: vi.fn(), isPending: false };
  },
}));

vi.mock('@/features/sales/receiptPrinter', () => ({
  createEscposReceiptDispatcher: vi.fn(() => undefined),
  printSaleReceipt: mocks.printSaleReceipt,
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      peripherals: {
        buildReceiptBytes: { fetch: vi.fn() },
        renderReceiptHtml: { fetch: mocks.receiptHtmlFetch },
      },
      sales: {
        getById: { invalidate: vi.fn() },
        previewReturn: { invalidate: mocks.previewReturnInvalidate },
      },
      productSerials: {
        list: { invalidate: vi.fn() },
        lookup: { invalidate: vi.fn() },
      },
    }),
    peripherals: {
      printReceipt: { useMutation: () => ({ mutateAsync: vi.fn() }) },
    },
    sales: {
      getById: {
        useQuery: () => ({
          data: mocks.sale,
          isLoading: false,
          error: mocks.saleQueryError,
        }),
      },
    },
    cashSessions: {
      getActive: {
        useQuery: () => mocks.activeCashSession,
      },
    },
    lossPrevention: {
      evaluateShiftAction: {
        useQuery: ({ action }: { action: 'sale_refund' | 'sale_void' }) =>
          action === 'sale_refund' ? mocks.refundPolicy : mocks.voidPolicy,
      },
    },
  },
}));

vi.mock('@/features/sales/SaleDetailsContent', () => ({
  SaleDetailsContent: ({
    onStartExchange,
  }: {
    onStartExchange?: (saleReturn: { id: string }) => void;
  }) => (
    <div>
      Sale details
      {onStartExchange && (
        <button type="button" onClick={() => onStartExchange({ id: 'return-1' })}>
          Start exchange
        </button>
      )}
    </div>
  ),
}));

vi.mock('@/features/sales/returns/startExchange', () => ({ startExchange: vi.fn() }));

vi.mock('@/features/sales/SaleDetailsFiscalBlock', () => ({
  SaleDetailsFiscalBlock: () => null,
}));

vi.mock('@/features/sales/SaleReprintModal', () => ({
  SaleReprintModal: () => null,
}));

vi.mock('@/components/form-controls/Modal', () => ({
  Modal: ({
    isOpen,
    title,
    children,
    footer,
  }: {
    isOpen: boolean;
    title?: string;
    children: ReactNode;
    footer?: ReactNode;
  }) =>
    isOpen ? (
      <section aria-label={title}>
        {children}
        {footer}
      </section>
    ) : null,
  ModalButton: ({ children, ...props }: ButtonHTMLAttributes<HTMLButtonElement>) => (
    <button type="button" {...props}>
      {children}
    </button>
  ),
  ConfirmModal: ({
    isOpen,
    title,
    message,
    confirmText,
    confirmDisabled,
    children,
  }: {
    isOpen: boolean;
    title?: string;
    message?: string;
    confirmText?: string;
    confirmDisabled?: boolean;
    children?: ReactNode;
  }) =>
    isOpen ? (
      <section aria-label={title}>
        <p>{message}</p>
        {children}
        <button type="button" disabled={confirmDisabled}>
          {confirmText}
        </button>
      </section>
    ) : null,
}));

vi.mock('@/features/sales/RefundConfirmOverlay', () => ({
  RefundConfirmOverlay: ({
    isOpen,
    approvalPanel,
    confirmDisabled,
  }: {
    isOpen: boolean;
    approvalPanel?: ReactNode;
    confirmDisabled?: boolean;
  }) =>
    isOpen ? (
      <section aria-label="Refund confirmation">
        {approvalPanel}
        <button type="button" disabled={confirmDisabled}>
          Confirm refund
        </button>
      </section>
    ) : null,
}));

import { SaleDetailsModal } from './SaleDetailsModal';

describe('SaleDetailsModal shift policy', () => {
  const receiptShareSection = <button type="button">Share receipt</button>;
  beforeAll(async () => {
    await i18next.changeLanguage('en');
  });

  beforeEach(() => {
    mocks.refundPolicy.data = undefined;
    mocks.refundPolicy.isFetching = true;
    mocks.refundPolicy.error = null;
    mocks.refundPolicy.refetch.mockReset().mockResolvedValue({ data: undefined, error: null });
    mocks.approval.views = [];
    mocks.approval.approvalRequestId = null;
    mocks.approval.allApproved = false;
    mocks.approval.error = null;
    mocks.approval.refetch.mockReset();
    mocks.receiptHtmlFetch.mockReset().mockResolvedValue({
      status: 'ready',
      html: '<html><body>Fresh template</body></html>',
    });
    mocks.printSaleReceipt.mockReset().mockImplementation(async (_sale, options) => {
      await options.htmlProvider?.();
    });
    mocks.toastSuccess.mockReset();
    mocks.toastInfo.mockReset();
    mocks.saleQueryError = null;
    mocks.sale.status = 'completed';
    mocks.sale.paymentStatus = 'paid';
    mocks.sale.returnState = null;
    mocks.sale.receiptPresentationSnapshotVersion = null;
    mocks.sale.cashSessionStatus = 'open';
    mocks.sale.cashSessionRegisterName = 'Caja 1';
    mocks.sale.cashContributionAmount = 0;
    mocks.activeCashSession = { data: null, isLoading: false, isFetching: false, error: null };
  });

  it('lets the opener close too once an exchange ticket starts', () => {
    const onClose = vi.fn();
    const onExchangeStarted = vi.fn();
    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={onClose}
        onExchangeStarted={onExchangeStarted}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'Start exchange' }));

    expect(onClose).toHaveBeenCalledOnce();
    expect(onExchangeStarted).toHaveBeenCalledOnce();
  });

  it('fails closed while checking a manager refund cap and until its exact grant is approved', async () => {
    const view = render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    await screen.findByRole('button', { name: 'Share receipt' });

    fireEvent.click(screen.getByRole('button', { name: 'Refund Sale' }));
    expect(screen.getByRole('status')).toHaveTextContent('Checking the current checkout policy');
    expect(screen.getByRole('button', { name: 'Confirm refund' })).toBeDisabled();

    mocks.refundPolicy.isFetching = false;
    mocks.refundPolicy.error = new Error('Policy unavailable');
    view.rerender(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    expect(screen.getByRole('alert')).toHaveTextContent('Approval status could not be refreshed');
    expect(screen.getByRole('button', { name: 'Confirm refund' })).toBeDisabled();

    mocks.refundPolicy.error = null;
    mocks.refundPolicy.data = { requiresApproval: true };
    mocks.approval.views = [
      {
        action: 'sale_refund',
        requestId: 'approval-1',
        status: 'approved',
        decisionReason: null,
      },
    ];
    view.rerender(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    expect(screen.getByTestId('checkout-approval-sale_refund')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Confirm refund' })).toBeDisabled();

    mocks.approval.approvalRequestId = 'approval-1';
    mocks.approval.allApproved = true;
    view.rerender(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    expect(screen.getByRole('button', { name: 'Confirm refund' })).toBeEnabled();
  });

  it('bypasses the query cache when resolving the active receipt template', async () => {
    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    await screen.findByRole('button', { name: 'Share receipt' });

    fireEvent.click(screen.getByRole('button', { name: 'Print' }));

    await waitFor(() => {
      expect(mocks.receiptHtmlFetch).toHaveBeenCalledWith(
        { saleId: 'sale-1', siteId: 'site-1' },
        { staleTime: 0 }
      );
    });
  });

  it('never prints a receipt for a sale that is still a draft', () => {
    mocks.sale.status = 'draft';
    render(<SaleDetailsModal isOpen saleId="sale-1" onClose={vi.fn()} />);
    expect(screen.getByRole('button', { name: 'Print' })).toBeDisabled();
  });

  it('explains frozen receipt presentation only for snapshotted sales', async () => {
    const view = render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    await screen.findByRole('button', { name: 'Share receipt' });
    expect(screen.queryByTestId('receipt-snapshot-guidance')).not.toBeInTheDocument();
    view.unmount();

    mocks.sale.receiptPresentationSnapshotVersion = 1;
    render(<SaleDetailsModal saleId="sale-1" isOpen onClose={vi.fn()} />);
    expect(await screen.findByTestId('receipt-snapshot-guidance')).toHaveTextContent(
      'This receipt keeps its original template and width.'
    );
  });

  it('exposes customer receipt sharing for a completed historical sale', async () => {
    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );

    expect(await screen.findByRole('button', { name: 'Share receipt' })).toBeInTheDocument();
  });

  it('allows another partial return but never offers a whole-ticket void afterwards', async () => {
    // A partially returned ticket that was fully COLLECTED: the two axes must
    // be set independently, or this exercises nothing.
    mocks.sale.paymentStatus = 'paid';
    mocks.sale.returnState = 'partially_refunded';

    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );

    expect(await screen.findByRole('button', { name: 'Refund Sale' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Void Sale' })).not.toBeInTheDocument();
  });

  it.each(['queued', 'failed', 'cancelled'])(
    'does not announce a reprint as successful for %s',
    async outcome => {
      mocks.printSaleReceipt.mockResolvedValueOnce(outcome);
      render(
        <SaleDetailsModal
          saleId="sale-1"
          isOpen
          onClose={vi.fn()}
          receiptShareSection={receiptShareSection}
        />
      );
      await act(async () => {
        await mocks.reprintSuccess(mocks.sale);
      });
      expect(mocks.printSaleReceipt).toHaveBeenCalledOnce();
      expect(mocks.toastSuccess).not.toHaveBeenCalled();
    }
  );

  it('prints an audited reprint as its own copy and explains a cancelled dialog', async () => {
    mocks.printSaleReceipt.mockResolvedValueOnce('cancelled');
    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    await act(async () => {
      await mocks.reprintSuccess(mocks.sale);
    });
    expect(mocks.printSaleReceipt).toHaveBeenCalledWith(
      mocks.sale,
      expect.objectContaining({ shareInFlight: false })
    );
    expect(mocks.toastInfo).toHaveBeenCalledWith({
      title: 'Reprint cancelled',
      description: 'Nothing was printed. The reprint request was still recorded.',
    });
  });

  it('never exposes an internal sale-load error to the operator', () => {
    mocks.saleQueryError = Object.assign(new Error('SQLITE_CORRUPT: internal table detail'), {
      data: { code: 'INTERNAL_SERVER_ERROR' },
    });

    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );

    expect(screen.getByRole('alert')).toHaveTextContent('Something went wrong. Please try again.');
    expect(screen.getByRole('alert')).not.toHaveTextContent('SQLITE_CORRUPT');
  });

  it('shows which shift receives the cash outflow when voiding a cash sale', async () => {
    mocks.approval.allApproved = true;
    mocks.sale.cashContributionAmount = 125;
    mocks.sale.cashSessionStatus = 'closed';
    mocks.activeCashSession = {
      data: { id: 'session-2', registerName: 'Caja 2' },
      isLoading: false,
      isFetching: false,
      error: null,
    };

    const { rerender } = render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'Void Sale' }));
    expect(
      await screen.findByText(
        'Original shift is closed. Cash refund will post to your open shift (Caja 2).'
      )
    ).toBeInTheDocument();
    expect(
      screen.getByRole('region', { name: 'Void Sale' }).querySelector('button')
    ).not.toBeDisabled();

    mocks.activeCashSession = { data: null, isLoading: false, isFetching: false, error: null };
    rerender(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    expect(
      screen.getByText('Original shift is closed. Open a cash shift to record the cash refund.')
    ).toBeInTheDocument();
    expect(
      screen.getByRole('region', { name: 'Void Sale' }).querySelector('button')
    ).toBeDisabled();

    // Error state fails closed with explicit error copy
    mocks.activeCashSession = {
      data: null,
      isLoading: false,
      isFetching: false,
      error: new Error('network error'),
    };
    rerender(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    expect(
      screen.getByText('Could not verify your cash shift. Retry before voiding.')
    ).toBeInTheDocument();
    expect(
      screen.getByRole('region', { name: 'Void Sale' }).querySelector('button')
    ).toBeDisabled();

    // Background refetch state also fails closed
    mocks.activeCashSession = {
      data: { id: 'session-2', registerName: 'Caja 2' },
      isLoading: false,
      isFetching: true,
      error: null,
    };
    rerender(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );
    expect(screen.getByText('Checking active cash shift...')).toBeInTheDocument();
    expect(
      screen.getByRole('region', { name: 'Void Sale' }).querySelector('button')
    ).toBeDisabled();
  });

  it('invalida sales.previewReturn cuando falla la devolución por cambio de saldo', () => {
    mocks.previewReturnInvalidate.mockClear();
    mocks.returnErrorHandler = null;
    render(
      <SaleDetailsModal
        saleId="sale-1"
        isOpen
        onClose={vi.fn()}
        receiptShareSection={receiptShareSection}
      />
    );

    act(() => {
      mocks.returnErrorHandler?.(new Error('SALE_RETURN_CHANGED'));
    });

    expect(mocks.previewReturnInvalidate).toHaveBeenCalled();
  });
});
