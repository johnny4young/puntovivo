import { beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { render, screen } from '@/test/utils';
import TillReturnSheet from './TillReturnSheet';

type ApprovalRule = { required: boolean; reason: string | null; limitAmount: number | null };

const state = vi.hoisted(() => ({
  today: [] as unknown[],
  found: null as unknown,
  sale: null as unknown,
  approvalRule: { required: false, reason: null, limitAmount: null } as ApprovalRule,
  approvalStatus: 'not_requested',
  allApproved: false,
  // A fresh owner per test: a return waiting on a manager is remembered per cashier.
  tenantId: 'tenant-1',
  siteId: 'site-1',
  lookupFails: false,
  commitFails: false,
  approvalInput: null as null | { summary: { amount?: number } },
  customAllocations: null as null | Array<{
    salePaymentId: string | null;
    originalMethod: string;
    destination: string;
    amount: number;
  }>,
  customTransferReceived: null as null | number,
}));
const refetchApproval = vi.hoisted(() => vi.fn());
const returnSale = vi.hoisted(() => vi.fn());
const requestApproval = vi.hoisted(() => vi.fn());
const hydrateFromReturn = vi.hoisted(() => vi.fn());
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    sales: {
      returnableToday: { useQuery: () => ({ data: state.today }) },
      getById: { useQuery: () => ({ data: state.sale, error: null }) },
      previewReturn: {
        useQuery: (input: { items: Array<{ quantity: number }> }, opts: { enabled: boolean }) => {
          if (!opts.enabled)
            return { data: undefined, isFetching: false, error: null, refetch: vi.fn() };
          const refundAmount = input.items.reduce((sum, item) => sum + item.quantity * 1000, 0);
          return {
            data: {
              refundAmount: state.customAllocations
                ? state.customAllocations.reduce((sum, row) => sum + row.amount, 0)
                : refundAmount,
              cashAmount: state.customAllocations ? 0 : refundAmount,
              customerLedgerReceivableAmount: (state.customAllocations ?? [])
                .filter(row => row.destination === 'receivable')
                .reduce((sum, row) => sum + row.amount, 0),
              storeCreditIssueAmount: (state.customAllocations ?? [])
                .filter(row => row.destination === 'store_credit')
                .reduce((sum, row) => sum + row.amount, 0),
              cancelledTransferAmount: (state.customAllocations ?? [])
                .filter(row => row.destination === 'cancelled_transfer')
                .reduce((sum, row) => sum + row.amount, 0),
              externalAmount: (state.customAllocations ?? [])
                .filter(row => row.destination === 'external')
                .reduce((sum, row) => sum + row.amount, 0),
              transferReceivedAmount: state.customTransferReceived ?? 0,
              allocations: state.customAllocations ?? [
                {
                  salePaymentId: 'pay-1',
                  originalMethod: 'cash',
                  destination: 'cash',
                  amount: refundAmount,
                },
              ],
              approval: state.approvalRule,
            },
            isFetching: false,
            error: null,
            refetch: vi.fn(),
          };
        },
      },
    },
    useUtils: () => ({
      sales: {
        findByReceipt: {
          fetch: () =>
            state.lookupFails ? Promise.reject(new Error('offline')) : Promise.resolve(state.found),
        },
      },
    }),
  },
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    _path: string,
    options: {
      onSuccess?: (result: unknown) => Promise<void> | void;
      onError?: (error: unknown) => void;
    }
  ) => ({
    mutate: (input: unknown) => {
      returnSale(input);
      if (state.commitFails) options.onError?.(new Error('grant expired'));
      else void options.onSuccess?.({ returns: [{ id: 'ret-1' }] });
    },
    isPending: false,
  }),
}));

vi.mock('@/features/sales/returns/returnInvalidations', () => ({
  invalidateAfterReturn: () => Promise.resolve(),
}));

vi.mock('@/features/approvals/useManagerApproval', () => ({
  useManagerApproval: (input: { summary: { amount?: number } }) => {
    state.approvalInput = input;
    return {
      views: [
        {
          action: 'sale_refund',
          requestId: state.approvalStatus === 'not_requested' ? null : 'req-1',
          status: state.approvalStatus,
          decisionReason: null,
          approvalsCollected: 0,
          requiredApprovals: 1,
        },
      ],
      approvalRequestId: state.allApproved ? 'req-1' : null,
      allApproved: state.allApproved,
      isLoading: false,
      error: null,
      isRequesting: false,
      requestApproval,
      refetch: refetchApproval,
    };
  },
}));

vi.mock('@/features/approvals/InlineApprovalDecision', () => ({
  InlineApprovalDecision: () => <div data-testid="inline-approval-sale_refund" />,
}));

vi.mock('@/features/sales/useCartWorkspaceStore', () => ({
  useCartWorkspaceStore: { getState: () => ({ hydrateFromReturn }) },
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'user-1', role: 'cashier' } }),
}));

vi.mock('@/features/tenant/TenantProvider', () => ({
  useTenant: () => ({ currentTenant: { id: state.tenantId }, currentSite: { id: state.siteId } }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({ useToast: () => toast }));

const receipt = {
  id: 'sale-1',
  saleNumber: 'VTA-N-000842',
  total: 23400,
  currencyCode: 'COP',
  completedAt: new Date().toISOString(),
  registerName: 'Caja 1',
  customerName: null,
};

function line(
  id: string,
  name: string,
  quantity: number,
  remaining = quantity,
  serials: string[] = []
) {
  return {
    id,
    productId: `p-${id}`,
    productNameSnapshot: name,
    quantity,
    remainingQuantity: remaining,
    returnableAmount: remaining * 1000,
    total: quantity * 1000,
    unitEquivalence: 1,
    lots: [],
    serials: serials.map(serial => ({
      id: `ss-${serial}`,
      productSerialId: `ps-${serial}`,
      serialNumber: serial,
      returned: false,
    })),
  };
}

function sale(items = [line('l-oil', 'Aceite 1 L', 1), line('l-rice', 'Arroz 500 g', 2)]) {
  return {
    id: 'sale-1',
    returnableAmount: items.reduce((sum, item) => sum + item.returnableAmount, 0),
    saleNumber: 'VTA-N-000842',
    currencyCode: 'COP',
    customerId: null,
    priceTier: 1,
    items,
  };
}

async function scan(user: ReturnType<typeof userEvent.setup>, code = 'VTA-N-000842') {
  await user.type(screen.getByTestId('till-return-code'), `${code}{Enter}`);
}

let testRun = 0;

describe('TillReturnSheet', () => {
  beforeEach(() => {
    testRun += 1;
    state.tenantId = `tenant-${testRun}`;
    state.today = [receipt];
    state.found = receipt;
    state.sale = sale();
    state.approvalRule = { required: false, reason: null, limitAmount: null };
    state.approvalStatus = 'not_requested';
    state.allApproved = false;
    state.siteId = 'site-1';
    state.lookupFails = false;
    state.commitFails = false;
    refetchApproval.mockReset();
    returnSale.mockReset();
    requestApproval.mockReset();
    hydrateFromReturn.mockReset();
    toast.success.mockReset();
  });

  it('opens a scanned receipt with its lines and says it was read', async () => {
    const user = userEvent.setup();
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    expect(await screen.findByTestId('till-return-form')).toBeInTheDocument();
    expect(screen.getByTestId('till-return-read')).toHaveTextContent('receipt read');
    expect(screen.getByTestId('till-return-receipt')).toHaveTextContent(
      /VTA-N-000842 · today .+ · Caja 1/
    );
    expect(screen.getByText('Aceite 1 L')).toBeInTheDocument();
    expect(screen.getByText('Arroz 500 g')).toBeInTheDocument();
  });

  it('says when a receipt is not found and keeps the lookup open', async () => {
    const user = userEvent.setup();
    state.found = null;
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user, 'V-999999');
    expect(await screen.findByRole('alert')).toHaveTextContent('That receipt was not found.');
    expect(screen.queryByTestId('till-return-form')).not.toBeInTheDocument();
  });

  it('opens a sale picked from today without the read pill', async () => {
    const user = userEvent.setup();
    render(<TillReturnSheet onClose={vi.fn()} />);
    await user.click(screen.getByTestId('till-return-sale-VTA-N-000842'));
    expect(await screen.findByTestId('till-return-form')).toBeInTheDocument();
    expect(screen.queryByTestId('till-return-read')).not.toBeInTheDocument();
  });

  it('refunds the ticked quantity with the chosen reason when no approval is needed', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<TillReturnSheet onClose={onClose} />);
    await scan(user);
    const submit = await screen.findByTestId('till-return-submit');
    expect(submit).toBeDisabled();

    await user.click(screen.getByTestId('till-return-check-l-rice'));
    await user.clear(screen.getByTestId('till-return-quantity-l-rice'));
    await user.type(screen.getByTestId('till-return-quantity-l-rice'), '1');
    await user.click(screen.getByTestId('till-return-reason-charge_error'));
    expect(screen.getByTestId('till-return-amount')).toHaveTextContent('Refund in cash');
    expect(screen.getByTestId('till-return-amount')).toHaveTextContent('as it was paid');
    expect(screen.queryByTestId('till-return-approval')).not.toBeInTheDocument();

    await user.click(screen.getByTestId('till-return-submit'));
    expect(returnSale).toHaveBeenCalledWith({
      id: 'sale-1',
      items: [{ saleItemId: 'l-rice', quantity: 1 }],
      destination: 'original',
      reason: 'charge_error',
      expectedSettlement: {
        customerLedgerReceivableAmount: 0,
        storeCreditIssueAmount: 0,
        cancelledTransferAmount: 0,
        externalAmount: 0,
      },
    });
    await vi.waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(hydrateFromReturn).not.toHaveBeenCalled();
  });

  it('asks a manager first and never refunds while the request is open', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'shift_amount', limitAmount: 10000 };
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    await user.click(screen.getByTestId('till-return-reason-expired'));

    expect(screen.getByTestId('till-return-approval')).toHaveTextContent(
      /Over your .*10.000 limit: a manager approves it/
    );
    expect(screen.getByTestId('till-return-submit')).toHaveTextContent('Ask for approval');
    await user.click(screen.getByTestId('till-return-submit'));
    expect(requestApproval).toHaveBeenCalledWith('sale_refund', 'Damaged item');
    expect(returnSale).not.toHaveBeenCalled();
  });

  it('shows the PIN form at the till for a pending request', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    state.approvalStatus = 'pending';
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    await user.click(screen.getByTestId('till-return-reason-other'));
    expect(screen.getByTestId('till-return-submit')).toHaveTextContent('Waiting for approval');
    expect(screen.getByTestId('till-return-submit')).toBeDisabled();

    await user.click(screen.getByTestId('till-return-pin'));
    expect(await screen.findByTestId('inline-approval-sale_refund')).toBeInTheDocument();
    expect(requestApproval).not.toHaveBeenCalled();
  });

  it('refunds with the grant once approved and opens the replacement sale for an exchange', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    state.approvalStatus = 'approved';
    state.allApproved = true;
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    await user.click(screen.getByTestId('till-return-reason-wrong_item'));
    expect(screen.getByTestId('till-return-approval')).toHaveTextContent('Approved');

    await user.click(screen.getByTestId('till-return-submit'));
    expect(returnSale).toHaveBeenCalledWith(
      expect.objectContaining({ reason: 'wrong_item', approvalRequestId: 'req-1' })
    );
    await vi.waitFor(() =>
      expect(hydrateFromReturn).toHaveBeenCalledWith({
        ownerKey: `${state.tenantId}:user-1`,
        returnId: 'ret-1',
        saleNumber: 'VTA-N-000842',
        customerId: null,
        customerName: null,
        priceTier: 1,
      })
    );
  });

  it('resumes a return waiting on a manager after the sheet closes', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    state.approvalStatus = 'pending';
    const first = render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    await user.click(screen.getByTestId('till-return-reason-other'));
    first.unmount();

    render(<TillReturnSheet onClose={vi.fn()} />);
    expect(await screen.findByTestId('till-return-check-l-oil')).toBeChecked();
    expect(screen.getByTestId('till-return-reason-other')).toBeChecked();
    expect(screen.queryByTestId('till-return-code')).not.toBeInTheDocument();
  });

  it('forgets a return nobody is approving', async () => {
    const user = userEvent.setup();
    const first = render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    first.unmount();

    render(<TillReturnSheet onClose={vi.fn()} />);
    expect(screen.getByTestId('till-return-code')).toBeInTheDocument();
  });

  it('asks the manager for everything still returnable, whatever is ticked now', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    expect(state.approvalInput?.summary.amount).toBe(3000);
  });

  it('keeps the chosen serial when a return waiting on a manager reopens', async () => {
    const user = userEvent.setup();
    state.sale = sale([line('l-phone', 'Teléfono', 3, 3, ['A-1', 'B-2', 'C-3'])]);
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    state.approvalStatus = 'pending';
    const first = render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.clear(await screen.findByTestId('till-return-quantity-l-phone'));
    await user.type(screen.getByTestId('till-return-quantity-l-phone'), '1');
    await user.click(screen.getByRole('checkbox', { name: 'A-1' }));
    await user.click(screen.getByRole('checkbox', { name: 'C-3' }));
    first.unmount();

    render(<TillReturnSheet onClose={vi.fn()} />);
    expect(await screen.findByRole('checkbox', { name: 'C-3' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'A-1' })).not.toBeChecked();
  });

  it('does not reopen a waiting return at another site', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    state.approvalStatus = 'pending';
    const first = render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    first.unmount();

    state.siteId = 'site-2';
    render(<TillReturnSheet onClose={vi.fn()} />);
    expect(screen.getByTestId('till-return-code')).toBeInTheDocument();
  });

  it('says the lookup failed instead of calling a real receipt missing', async () => {
    const user = userEvent.setup();
    state.lookupFails = true;
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The receipt could not be looked up. Try again.'
    );
  });

  it('reads the approval again when the commit is refused', async () => {
    const user = userEvent.setup();
    state.approvalRule = { required: true, reason: 'role', limitAmount: null };
    state.approvalStatus = 'approved';
    state.allApproved = true;
    state.commitFails = true;
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    await user.click(await screen.findByTestId('till-return-check-l-oil'));
    await user.click(screen.getByTestId('till-return-reason-other'));
    await user.click(screen.getByTestId('till-return-submit'));
    expect(refetchApproval).toHaveBeenCalled();
  });

  it('preselects the only line of a one-line receipt', async () => {
    const user = userEvent.setup();
    state.sale = sale([line('l-oil', 'Aceite 1 L', 1)]);
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    expect(await screen.findByTestId('till-return-check-l-oil')).toBeChecked();
  });

  it('says when nothing is left to return', async () => {
    const user = userEvent.setup();
    state.sale = sale([line('l-oil', 'Aceite 1 L', 1, 0)]);
    render(<TillReturnSheet onClose={vi.fn()} />);
    await scan(user);
    expect(await screen.findByTestId('till-return-nothing')).toHaveTextContent(
      'This sale has already been fully returned.'
    );
  });

  it('aggregates duplicate store-credit allocation segments in the refund breakdown', async () => {
    const user = userEvent.setup();
    state.customAllocations = [
      {
        salePaymentId: 'pay-cash',
        originalMethod: 'cash',
        destination: 'store_credit',
        amount: 5_000,
      },
      {
        salePaymentId: 'pay-credit',
        originalMethod: 'credit',
        destination: 'receivable',
        amount: 5_000,
      },
      {
        salePaymentId: 'pay-credit',
        originalMethod: 'credit',
        destination: 'store_credit',
        amount: 10_000,
      },
    ];
    try {
      render(<TillReturnSheet onClose={vi.fn()} />);
      await scan(user);
      await user.click(await screen.findByTestId('till-return-check-l-oil'));
      const amountBox = screen.getByTestId('till-return-amount');
      expect(amountBox.textContent?.match(/Store credit/gi)).toHaveLength(1);
      expect(amountBox).toHaveTextContent(/15[.,]000/);
      expect(amountBox).toHaveTextContent(/5[.,]000/);

      await user.click(screen.getByTestId('till-return-reason-charge_error'));
      await user.click(screen.getByTestId('till-return-submit'));
      expect(returnSale).toHaveBeenCalledWith(
        expect.objectContaining({
          expectedSettlement: expect.objectContaining({
            customerLedgerReceivableAmount: 5_000,
            storeCreditIssueAmount: 15_000,
          }),
        })
      );
    } finally {
      state.customAllocations = null;
    }
  });

  it('muestra recibido, pendiente por cancelar y a reembolsar en transferencia no recibida, sin pedir referencia externa ni mostrar monto cancelado como reembolso', async () => {
    const user = userEvent.setup();
    state.customAllocations = [
      {
        salePaymentId: 'pay-transfer',
        originalMethod: 'transfer',
        destination: 'cancelled_transfer',
        amount: 60_000,
      },
    ];
    state.customTransferReceived = 0;
    try {
      render(<TillReturnSheet onClose={vi.fn()} />);
      await scan(user);
      await user.click(await screen.findByTestId('till-return-check-l-oil'));

      const amountBox = screen.getByTestId('till-return-amount');
      expect(amountBox).toHaveTextContent(/Cancels pending transfer/i);
      expect(screen.getByTestId('till-return-total')).toHaveTextContent(/(?:COP|\$)\s*0/);
      expect(screen.getByTestId('till-return-transfer-breakdown')).toHaveTextContent(/Received/i);
      expect(screen.getByTestId('till-return-transfer-breakdown')).toHaveTextContent(
        /Pending to cancel/i
      );
      expect(screen.getByTestId('till-return-transfer-breakdown')).toHaveTextContent(/To refund/i);
      expect(screen.getByTestId('till-return-transfer-breakdown')).toHaveTextContent(/60[.,]000/);

      await user.click(screen.getByTestId('till-return-reason-other'));
      const submitBtn = screen.getByTestId('till-return-submit');
      expect(submitBtn).toBeEnabled();
      expect(submitBtn).toHaveTextContent(/Confirm cancellation/i);

      await user.click(submitBtn);
      expect(returnSale).toHaveBeenCalledWith(
        expect.objectContaining({
          expectedSettlement: {
            customerLedgerReceivableAmount: 0,
            storeCreditIssueAmount: 0,
            cancelledTransferAmount: 60_000,
            externalAmount: 0,
          },
        })
      );
      expect(toast.success).toHaveBeenCalledWith(
        expect.objectContaining({
          title: expect.stringMatching(/no refund issued/i),
        })
      );
    } finally {
      state.customAllocations = null;
      state.customTransferReceived = null;
    }
  });
});
