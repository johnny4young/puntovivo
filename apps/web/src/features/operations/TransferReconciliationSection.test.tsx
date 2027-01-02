/**
 * Transfer reconciliation subsection inside the Payments tab.
 *
 * Asserts:
 * - Every bucket is fed by `payments.transferReconciliation`: tender counters,
 *   open, expired and unlinked presentations, and deposit metrics.
 * - A tender whose deposit chain left a surplus shows up in the excess bucket
 *   and in the money-not-applied figure.
 * - An empty day renders the empty state, not a table with headers.
 * - Only a role the server allows can open and submit the manual deposit dialog.
 */
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import i18n from '@/i18n';
import { formatCurrency } from '@/lib/utils';
import { TransferReconciliationSection } from './TransferReconciliationSection';
import {
  availableTransferResolutions,
  deriveTransferBuckets,
  startOfLocalDayIso,
  TRANSFER_ROW_LIMIT,
  type TransferReconciliationRow,
} from './transferReconciliationPresentation';

const depositMutate = vi.fn();
const resolveMutate = vi.fn();
const toastSuccess = vi.fn();
const invalidateReconciliation = vi.fn(async () => undefined);
const invalidatePendingTransfers = vi.fn(async () => undefined);
const refetchPendingTransfers = vi.fn(async () => ({ isError: false }));

let mockRole: 'admin' | 'manager' | 'cashier' = 'admin';
let mockCounters: Record<string, number> = {};
let mockPresentationCounters = { open: 0, expired: 0, unlinked: 0 };
let mockDepositMetrics = { partialOrMultipleDeposits: 0, excessTenders: 0, unappliedAmount: 0 };
let mockTransferRows: TransferReconciliationRow[] = [];
let lastReconciliationInput: Record<string, unknown> | undefined;

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      payments: {
        transferReconciliation: { invalidate: invalidateReconciliation },
        pendingTransfers: { invalidate: invalidatePendingTransfers },
      },
    }),
    payments: {
      transferReconciliation: {
        useQuery: (input: Record<string, unknown>) => {
          lastReconciliationInput = input;
          return {
            data: {
              counters: mockCounters,
              presentationCounters: mockPresentationCounters,
              depositMetrics: mockDepositMetrics,
              rows: mockTransferRows,
            },
            isLoading: false,
            error: null,
            isSuccess: true,
          };
        },
      },
      pendingTransfers: {
        useQuery: () => ({
          data: mockTransferRows,
          isLoading: false,
          isFetching: false,
          isError: false,
          isSuccess: true,
          refetch: refetchPendingTransfers,
        }),
      },
      registerManualDeposit: {
        useMutation: (options: {
          onSuccess?: (
            answer: { appliedAmount: number; surplusAmount: number; status: string },
            variables: Record<string, unknown>
          ) => void;
        }) => ({
          isPending: false,
          mutateAsync: async (input: Record<string, unknown>) => {
            depositMutate(input);
            const answer = {
              appliedAmount: 100_000,
              surplusAmount: 0,
              status: 'manual_confirmed',
            };
            options.onSuccess?.(answer, input);
            return answer;
          },
        }),
      },
      resolveTransferReconciliation: {
        useMutation: (options: {
          onSuccess?: (answer: unknown, variables: Record<string, unknown>) => void;
        }) => ({
          isPending: false,
          mutate: (input: Record<string, unknown>) => {
            resolveMutate(input);
            options.onSuccess?.(
              {
                salePaymentId: input.salePaymentId,
                previousStatus: 'needs_reconciliation',
                status: 'manual_confirmed',
                resolution: input.resolution,
                appliedAmount: 100_000,
                surplusAmount: 0,
                replayed: false,
              },
              input
            );
          },
        }),
      },
    },
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: { id: 'user-1', email: 'demo@test', role: mockRole, tenantId: 't1' },
  }),
}));

function transferRow(
  overrides: Partial<TransferReconciliationRow> = {}
): TransferReconciliationRow {
  return {
    salePaymentId: 'pay-1',
    saleId: 'sale-1',
    saleNumber: 'V-000123',
    siteId: 'site-1',
    amount: 100_000,
    reference: 'REF-77',
    confirmationStatus: 'customer_reported',
    confirmationSource: null,
    confirmedAt: null,
    destinationSnapshot: { id: 'dest-1', label: 'Bancolombia', kind: 'bank_account' },
    createdAt: '2026-11-20T14:05:00.000Z',
    presentationId: null,
    appliedAmount: 0,
    surplusAmount: 0,
    ...overrides,
  };
}

function renderSection() {
  return render(<TransferReconciliationSection />);
}

/** The rendered figure of one bucket tile, from the tile's own value node. */
function bucketValue(bucket: string): string {
  const tile = screen.getByTestId(`transfer-bucket-${bucket}`);
  return tile.querySelector('.val')?.textContent ?? '';
}

beforeEach(() => {
  depositMutate.mockClear();
  resolveMutate.mockClear();
  toastSuccess.mockClear();
  invalidateReconciliation.mockClear();
  invalidatePendingTransfers.mockClear();
  refetchPendingTransfers.mockClear();
  mockRole = 'admin';
  mockCounters = {};
  mockPresentationCounters = { open: 0, expired: 0, unlinked: 0 };
  mockDepositMetrics = { partialOrMultipleDeposits: 0, excessTenders: 0, unappliedAmount: 0 };
  mockTransferRows = [];
});

beforeAll(async () => {
  await i18n.changeLanguage('en');
});

describe('startOfLocalDayIso', () => {
  it('returns local midnight of the given day', () => {
    const iso = startOfLocalDayIso(new Date(2026, 11, 2, 15, 30));
    expect(new Date(iso).getTime()).toBe(new Date(2026, 11, 2, 0, 0, 0, 0).getTime());
  });
});

describe('deriveTransferBuckets', () => {
  const base = {
    counters: {},
    presentationCounters: { open: 0, expired: 0, unlinked: 0 },
    depositMetrics: { partialOrMultipleDeposits: 0, excessTenders: 0, unappliedAmount: 0 },
  };

  it('reads every tender counter from the reconciliation counters', () => {
    const totals = deriveTransferBuckets({
      ...base,
      counters: {
        pending: 2,
        customer_reported: 3,
        manual_confirmed: 1,
        provider_confirmed: 4,
        rejected: 1,
        needs_reconciliation: 5,
      },
    });

    expect(totals.reported).toBe(3);
    expect(totals.confirmed).toBe(5);
    expect(totals.rejected).toBe(1);
    expect(totals.awaitingReconciliation).toBe(5);
    expect(totals.pending).toBe(2);
  });

  it('reads the deposit chain figures from the server depositMetrics', () => {
    const totals = deriveTransferBuckets({
      ...base,
      depositMetrics: { partialOrMultipleDeposits: 3, excessTenders: 2, unappliedAmount: 45_000 },
    });

    expect(totals.partialOrMultipleDeposits).toBe(3);
    expect(totals.excessTenders).toBe(2);
    expect(totals.unappliedAmount).toBe(45_000);
  });

  it('reads open, expired and unlinked presentation counts from server presentationCounters', () => {
    const totals = deriveTransferBuckets({
      ...base,
      presentationCounters: { open: 2, expired: 3, unlinked: 5 },
    });

    expect(totals.pendingPresentations).toBe(2);
    expect(totals.expiredPresentations).toBe(3);
    expect(totals.unlinkedPresentations).toBe(5);
  });
});

describe('TransferReconciliationSection — buckets', () => {
  it('bounds the header counters to today while the rows keep every pending tender', () => {
    renderSection();

    expect(lastReconciliationInput).toEqual({
      limit: TRANSFER_ROW_LIMIT,
      countersFrom: startOfLocalDayIso(),
    });
    expect(screen.getByText("Today's tender status")).toBeInTheDocument();
  });

  it('renders every tender counter from the reconciliation read', () => {
    mockCounters = {
      pending: 2,
      customer_reported: 3,
      manual_confirmed: 1,
      provider_confirmed: 4,
      rejected: 1,
      needs_reconciliation: 5,
    };
    renderSection();

    expect(bucketValue('reported')).toBe('3');
    expect(bucketValue('confirmed')).toBe('5');
    expect(bucketValue('rejected')).toBe('1');
    expect(bucketValue('awaitingReconciliation')).toBe('5');
    expect(bucketValue('pending')).toBe('2');
  });

  it('shows the excess bucket and its unapplied money from the server depositMetrics', () => {
    mockDepositMetrics = { partialOrMultipleDeposits: 0, excessTenders: 1, unappliedAmount: 5_000 };
    renderSection();

    expect(bucketValue('excess')).toBe('1');
    expect(bucketValue('unappliedAmount')).toBe(formatCurrency(5_000));
  });

  it('shows expired, unlinked and open QR presentation counts from server counters', () => {
    mockPresentationCounters = { open: 2, expired: 4, unlinked: 7 };
    renderSection();

    expect(bucketValue('expiredPresentations')).toBe('4');
    expect(bucketValue('pendingPresentations')).toBe('2');
    expect(bucketValue('unlinkedPresentations')).toBe('7');
  });

  it('renders the empty state instead of a table with headers when nothing is pending', () => {
    renderSection();

    expect(screen.getByText('No transfers to reconcile')).toBeInTheDocument();
    expect(screen.queryByRole('table')).not.toBeInTheDocument();
  });

  it('uses server depositMetrics even when the 200-row tender table hits its limit', () => {
    mockDepositMetrics = {
      partialOrMultipleDeposits: 3,
      excessTenders: 2,
      unappliedAmount: 45_000,
    };
    mockTransferRows = Array.from({ length: TRANSFER_ROW_LIMIT }, (_, index) =>
      transferRow({ salePaymentId: `pay-${index}` })
    );
    renderSection();

    expect(bucketValue('partialDeposits')).toBe('3');
    expect(bucketValue('excess')).toBe('2');
    expect(bucketValue('unappliedAmount')).toBe(formatCurrency(45_000));
  });
});

describe('TransferReconciliationSection — tenders', () => {
  it('renders the pending tender with the accumulated deposits the server sent', () => {
    mockTransferRows = [
      transferRow({
        appliedAmount: 40_000,
        surplusAmount: 0,
        confirmationStatus: 'needs_reconciliation',
      }),
    ];
    renderSection();

    const table = screen.getByRole('table');
    expect(within(table).getByText('V-000123')).toBeInTheDocument();
    expect(within(table).getByText('REF-77')).toBeInTheDocument();
    expect(within(table).getByText(formatCurrency(100_000))).toBeInTheDocument();
    expect(within(table).getByText(formatCurrency(40_000))).toBeInTheDocument();
    expect(within(table).getByText('To reconcile')).toBeInTheDocument();
  });

  it('opens the manual deposit dialog, submits a deposit and keeps the outcome visible after the row settles', async () => {
    const user = userEvent.setup();
    mockTransferRows = [transferRow({ presentationId: 'pres-42' })];
    const { rerender } = renderSection();

    await user.click(screen.getByTestId('transfer-deposit-pay-1'));

    expect(screen.getByTestId('manual-deposit-tender')).toBeInTheDocument();
    expect(screen.getByTestId('manual-deposit-expected-amount').textContent).toBe(
      formatCurrency(100_000)
    );
    expect(screen.getByTestId('manual-deposit-reported-reference')).toHaveTextContent('REF-77');
    expect(screen.getByTestId('manual-deposit-presentation')).toHaveTextContent('pres-42');

    await user.type(screen.getByLabelText('Bank reference'), 'BANK-99');
    await user.clear(screen.getByLabelText('Actual amount'));
    await user.type(screen.getByLabelText('Actual amount'), '100000');
    await user.click(screen.getByRole('button', { name: 'Record deposit' }));

    await waitFor(() => {
      expect(depositMutate).toHaveBeenCalledTimes(1);
    });
    expect(depositMutate.mock.calls[0]?.[0]).toMatchObject({
      siteId: 'site-1',
      saleId: 'sale-1',
      salePaymentId: 'pay-1',
      verifiedAmount: 100_000,
      reference: 'BANK-99',
    });
    expect(invalidateReconciliation).toHaveBeenCalledTimes(1);
    expect(invalidatePendingTransfers).toHaveBeenCalledTimes(1);

    // Even after the confirmed row leaves the open table, the dialog stays open showing the outcome.
    mockTransferRows = [];
    rerender(<TransferReconciliationSection />);
    expect(screen.getByTestId('manual-deposit-applied-amount').textContent).toBe(
      formatCurrency(100_000)
    );
    expect(screen.getByTestId('manual-deposit-result-status')).toHaveTextContent(
      'Confirmed manually'
    );
  });

  it('keeps the deposit dialog closed for a role the server would refuse', () => {
    mockRole = 'cashier';
    mockTransferRows = [transferRow()];
    renderSection();

    const depositButton = screen.getByTestId('transfer-deposit-pay-1');
    expect(depositButton).toBeDisabled();
    expect(depositButton).toHaveAttribute('title', expect.stringMatching(/manager|administrator/i));

    fireEvent.click(depositButton);
    expect(screen.queryByTestId('manual-deposit-tender')).not.toBeInTheDocument();
  });

  it('muestra la acción Resolver en filas elegibles y envía una resolución de excedente', async () => {
    const user = userEvent.setup();
    mockTransferRows = [
      transferRow({ salePaymentId: 'pay-conf', confirmationStatus: 'manual_confirmed' }),
      transferRow({
        salePaymentId: 'pay-rec',
        saleNumber: 'V-000456',
        amount: 100_000,
        appliedAmount: 100_000,
        surplusAmount: 15_000,
        confirmationStatus: 'needs_reconciliation',
        deposits: [
          {
            auditLogId: 'aud-1',
            verifiedAmount: 115_000,
            reference: 'NEQ-88',
            recordedAt: '2026-11-20T14:10:00.000Z',
          },
        ],
      }),
    ];
    renderSection();

    expect(screen.queryByTestId('transfer-resolve-pay-conf')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('transfer-resolve-pay-rec'));

    await waitFor(() => {
      expect(screen.getByTestId('transfer-resolve-summary')).toBeInTheDocument();
    });
    expect(screen.getByTestId('transfer-resolution-surplus_refunded')).toBeChecked();

    await user.click(screen.getByTestId('transfer-resolve-submit'));
    expect(screen.getByRole('alert')).toHaveTextContent(/at least 3 characters/i);
    expect(resolveMutate).not.toHaveBeenCalled();

    await user.type(screen.getByTestId('transfer-resolve-note'), 'Refunded in cash');
    await user.click(screen.getByTestId('transfer-resolve-submit'));

    await waitFor(() => {
      expect(resolveMutate).toHaveBeenCalledTimes(1);
    });
    expect(resolveMutate.mock.calls[0]?.[0]).toMatchObject({
      siteId: 'site-1',
      saleId: 'sale-1',
      salePaymentId: 'pay-rec',
      resolution: 'surplus_refunded',
      note: 'Refunded in cash',
    });
    expect(invalidateReconciliation).toHaveBeenCalledTimes(1);
    expect(invalidatePendingTransfers).toHaveBeenCalledTimes(1);
    expect(toastSuccess).toHaveBeenCalledTimes(1);
  });

  it('offers only reject on a parked tender that received no money', async () => {
    const user = userEvent.setup();
    mockTransferRows = [
      transferRow({
        salePaymentId: 'pay-empty',
        amount: 100_000,
        appliedAmount: 0,
        surplusAmount: 0,
        confirmationStatus: 'needs_reconciliation',
        deposits: [],
      }),
    ];
    renderSection();

    await user.click(screen.getByTestId('transfer-resolve-pay-empty'));
    await waitFor(() => {
      expect(screen.getByTestId('transfer-resolution-reject')).toBeChecked();
    });
    expect(screen.queryByTestId('transfer-resolution-accept_shortfall')).not.toBeInTheDocument();
  });

  it('lets a manager void a mistyped deposit by its audit row', async () => {
    const user = userEvent.setup();
    mockTransferRows = [
      transferRow({
        salePaymentId: 'pay-void',
        amount: 100_000,
        appliedAmount: 100_000,
        surplusAmount: 50_000,
        confirmationStatus: 'needs_reconciliation',
        deposits: [
          {
            auditLogId: 'aud-99',
            verifiedAmount: 150_000,
            reference: 'TYPO-1',
            recordedAt: '2026-11-20T14:15:00.000Z',
          },
        ],
      }),
    ];
    renderSection();

    await user.click(screen.getByTestId('transfer-resolve-pay-void'));
    await waitFor(() => {
      expect(screen.getByTestId('transfer-resolution-void_deposit')).toBeInTheDocument();
    });

    expect(screen.queryByTestId('transfer-resolution-reject')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('transfer-resolution-void_deposit'));
    expect(screen.getByTestId('transfer-resolve-deposit-select')).toHaveValue('aud-99');

    await user.type(screen.getByTestId('transfer-resolve-note'), 'Extra zero mistyped');
    await user.click(screen.getByTestId('transfer-resolve-submit'));

    await waitFor(() => {
      expect(resolveMutate).toHaveBeenCalledWith(
        expect.objectContaining({
          salePaymentId: 'pay-void',
          resolution: 'void_deposit',
          voidDepositKey: 'aud-99',
          note: 'Extra zero mistyped',
        })
      );
    });
  });

  it('muestra Resolver en filas pending y customer_reported, ofrece solo rechazar y envía la resolución', async () => {
    const user = userEvent.setup();
    mockTransferRows = [
      transferRow({
        salePaymentId: 'pay-pend',
        saleNumber: 'V-000780',
        amount: 50_000,
        appliedAmount: 0,
        surplusAmount: 0,
        confirmationStatus: 'pending',
        deposits: [],
      }),
      transferRow({
        salePaymentId: 'pay-rep',
        saleNumber: 'V-000781',
        amount: 75_000,
        appliedAmount: 0,
        surplusAmount: 0,
        confirmationStatus: 'customer_reported',
        deposits: [],
      }),
    ];
    renderSection();

    expect(screen.getByTestId('transfer-resolve-pay-pend')).toBeInTheDocument();
    expect(screen.getByTestId('transfer-resolve-pay-rep')).toBeInTheDocument();

    await user.click(screen.getByTestId('transfer-resolve-pay-pend'));
    await waitFor(() => {
      expect(screen.getByTestId('transfer-resolve-summary')).toBeInTheDocument();
    });

    expect(screen.getByTestId('transfer-resolution-reject')).toBeChecked();
    expect(screen.queryByTestId('transfer-resolution-accept_shortfall')).not.toBeInTheDocument();
    expect(screen.queryByTestId('transfer-resolution-surplus_refunded')).not.toBeInTheDocument();
    expect(screen.queryByTestId('transfer-resolution-surplus_kept')).not.toBeInTheDocument();
    expect(screen.queryByTestId('transfer-resolution-void_deposit')).not.toBeInTheDocument();

    await user.click(screen.getByTestId('transfer-resolve-submit'));
    expect(screen.getByRole('alert')).toHaveTextContent(/at least 3 characters/i);
    expect(resolveMutate).not.toHaveBeenCalled();

    await user.type(
      screen.getByTestId('transfer-resolve-note'),
      'Transferencia nunca recibida en el banco'
    );
    await user.click(screen.getByTestId('transfer-resolve-submit'));

    await waitFor(() => {
      expect(resolveMutate).toHaveBeenCalledTimes(1);
    });
    expect(resolveMutate.mock.calls[0]?.[0]).toMatchObject({
      siteId: 'site-1',
      saleId: 'sale-1',
      salePaymentId: 'pay-pend',
      resolution: 'reject',
      note: 'Transferencia nunca recibida en el banco',
    });
    expect(invalidateReconciliation).toHaveBeenCalledTimes(1);
    expect(invalidatePendingTransfers).toHaveBeenCalledTimes(1);
    expect(toastSuccess).toHaveBeenCalledTimes(1);
  });

  it('mantiene deshabilitado Resolver para cajeros en filas pending y customer_reported', () => {
    mockRole = 'cashier';
    mockTransferRows = [
      transferRow({ salePaymentId: 'pay-pend-cashier', confirmationStatus: 'pending' }),
      transferRow({ salePaymentId: 'pay-rep-cashier', confirmationStatus: 'customer_reported' }),
    ];
    renderSection();

    for (const id of ['pay-pend-cashier', 'pay-rep-cashier']) {
      const btn = screen.getByTestId(`transfer-resolve-${id}`);
      expect(btn).toBeDisabled();
      expect(btn).toHaveAttribute('title', expect.stringMatching(/manager|administrator/i));
      fireEvent.click(btn);
    }
    expect(screen.queryByTestId('transfer-resolve-summary')).not.toBeInTheDocument();
  });

  it('calcula las resoluciones disponibles según estado y abonos activos', () => {
    const sampleDeposit = {
      auditLogId: 'aud-1',
      verifiedAmount: 50_000,
      reference: 'Comprobante bancario',
      recordedAt: '2026-11-20T14:10:00.000Z',
    };

    expect(
      availableTransferResolutions(transferRow({ confirmationStatus: 'pending', deposits: [] }))
    ).toEqual(['reject']);
    expect(
      availableTransferResolutions(
        transferRow({ confirmationStatus: 'customer_reported', deposits: [] })
      )
    ).toEqual(['reject']);
    expect(
      availableTransferResolutions(
        transferRow({ confirmationStatus: 'pending', deposits: [sampleDeposit] })
      )
    ).toEqual([]);
    expect(
      availableTransferResolutions(
        transferRow({ confirmationStatus: 'customer_reported', deposits: [sampleDeposit] })
      )
    ).toEqual([]);
    expect(
      availableTransferResolutions(
        transferRow({
          confirmationStatus: 'needs_reconciliation',
          amount: 100_000,
          appliedAmount: 60_000,
          surplusAmount: 0,
          deposits: [sampleDeposit],
        })
      )
    ).toEqual(['accept_shortfall', 'void_deposit']);
    expect(
      availableTransferResolutions(
        transferRow({
          confirmationStatus: 'needs_reconciliation',
          amount: 100_000,
          appliedAmount: 100_000,
          surplusAmount: 15_000,
          deposits: [sampleDeposit],
        })
      )
    ).toEqual(['surplus_refunded', 'surplus_kept', 'void_deposit']);
    expect(
      availableTransferResolutions(
        transferRow({
          confirmationStatus: 'needs_reconciliation',
          amount: 100_000,
          appliedAmount: 0,
          surplusAmount: 0,
          deposits: [],
        })
      )
    ).toEqual(['reject']);

    for (const status of [
      'manual_confirmed',
      'provider_confirmed',
      'rejected',
      'cancelled',
      null,
    ] as const) {
      expect(
        availableTransferResolutions(transferRow({ confirmationStatus: status, deposits: [] }))
      ).toEqual([]);
    }
  });
});
