/**
 * CustomerLedgerModal smoke tests.
 *
 * Mocks the trpc client + auth so the render assertions stay
 * deterministic. Covers:
 * - empty state when the customer has no ledger entries
 * - populated ledger renders kinds + amounts
 * - balance metric flips to the danger tone when > 0 (customer owes)
 * - cupo + projected balance behave correctly per `creditLimit`
 * - role gating: cashier never reaches this surface; manager sees
 * Cargar a cuenta disabled; admin sees it enabled.
 * - both writes go through the critical-command path, so a repeated
 * confirm collapses onto one idempotency key server-side instead of
 * paying the customer's debt down twice.
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import i18next from '@/i18n';
import { fireEvent, render, screen } from '@/test/utils';
import type { Customer } from '@/types';
import { CustomerLedgerModal } from '../CustomerLedgerModal';

const exportToCSVMock = vi.hoisted(() => vi.fn());

let mockRole: 'admin' | 'manager' = 'admin';
let mockLedgerRows: Array<{
  id: string;
  occurredAt: string;
  kind: 'sale' | 'payment' | 'adjustment';
  amount: number;
  note: string | null;
  referenceSaleId: string | null;
}> = [];
let mockBalance = 0;

const toastSuccess = vi.fn();
const toastError = vi.fn();
const toastWarning = vi.fn();

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: {
      id: 'user-1',
      tenantId: 'tenant-1',
      role: mockRole,
    },
  }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: toastWarning,
  }),
}));

vi.mock('@/services/export/exportService', () => ({
  exportToCSV: exportToCSVMock,
  // CustomerLedgerModal now imports buildSemanticFilename to
  // resolve the canonical ledger-statement filename pattern; the test
  // does not care about the exact name (it only verifies the export
  // helper was invoked) so a passthrough constant is enough.
  buildSemanticFilename: () => 'ledger-estadocuenta-test.csv',
}));

const cashSessionInvalidations = vi.hoisted(() => ({
  getActive: { invalidate: vi.fn(async () => undefined) },
  movements: { invalidate: vi.fn(async () => undefined) },
  report: { invalidate: vi.fn(async () => undefined) },
  myShiftSummary: { invalidate: vi.fn(async () => undefined) },
}));
const operationsTodayInvalidate = vi.hoisted(() => vi.fn(async () => undefined));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      customerLedger: {
        list: { invalidate: vi.fn(async () => undefined) },
        getBalance: { invalidate: vi.fn(async () => undefined) },
      },
      cashSessions: cashSessionInvalidations,
      operations: { today: { invalidate: operationsTodayInvalidate } },
    }),
    customerLedger: {
      list: {
        useQuery: () => ({
          data: mockLedgerRows,
          isLoading: false,
          error: null,
        }),
      },
      getBalance: {
        useQuery: () => ({
          data: { balance: mockBalance },
          isLoading: false,
          error: null,
        }),
      },
    },
  },
}));

/**
 * Both ledger writes move money and are not reversible from the UI, so they
 * are critical commands: the hook mints one envelope per logical input, and
 * the server refuses a call without one. Mocking the hook (rather than the
 * raw trpc procedure) is what pins that wiring — a revert to
 * `trpc.customerLedger.addPayment.useMutation` makes the path assertion fail.
 */
const criticalMutateAsync = vi.hoisted(() => vi.fn(async () => undefined));
const criticalPaths = vi.hoisted(() => [] as string[]);
const criticalOnSuccess = vi.hoisted(() => new Map<string, () => Promise<void>>());
let criticalError: Error | null = null;

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (path: string, options?: { onSuccess?: () => Promise<void> }) => {
    criticalPaths.push(path);
    if (options?.onSuccess) criticalOnSuccess.set(path, options.onSuccess);
    return { mutateAsync: criticalMutateAsync, isPending: false, error: criticalError };
  },
}));

function makeCustomer(overrides: Partial<Customer> = {}): Customer {
  return {
    id: 'cust-1',
    tenantId: 'tenant-1',
    name: 'Sra. Rosa',
    taxId: '123-4',
    isActive: true,
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    ...overrides,
  } as Customer;
}

describe('CustomerLedgerModal', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    criticalError = null;
    await i18next.changeLanguage('en');
    mockRole = 'admin';
    mockLedgerRows = [];
    mockBalance = 0;
    exportToCSVMock.mockClear();
    criticalPaths.length = 0;
  });

  it('refreshes the cash-session reads after a payment, which lands in the drawer', async () => {
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);

    await criticalOnSuccess.get('customerLedger.addPayment')?.();

    expect(cashSessionInvalidations.getActive.invalidate).toHaveBeenCalledTimes(1);
    expect(cashSessionInvalidations.movements.invalidate).toHaveBeenCalledTimes(1);
    expect(cashSessionInvalidations.report.invalidate).toHaveBeenCalledTimes(1);
    expect(cashSessionInvalidations.myShiftSummary.invalidate).toHaveBeenCalledTimes(1);
    // The Hoy receivables card reads the same balance.
    expect(operationsTodayInvalidate).toHaveBeenCalledTimes(1);
    expect(toastSuccess).toHaveBeenCalledTimes(1);
  });

  it('refreshes the Hoy receivables card after an adjustment', async () => {
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);

    await criticalOnSuccess.get('customerLedger.addAdjustment')?.();

    expect(operationsTodayInvalidate).toHaveBeenCalledTimes(1);
  });

  it('warns when a post-payment refresh fails so stale drawer totals are not hidden', async () => {
    cashSessionInvalidations.getActive.invalidate.mockRejectedValueOnce(new Error('network'));
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);

    await criticalOnSuccess.get('customerLedger.addPayment')?.();

    expect(toastWarning).toHaveBeenCalledTimes(1);
    expect(toastSuccess).not.toHaveBeenCalled();
  });

  it('renders the empty state when the customer has no ledger entries', () => {
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    expect(screen.getByTestId('ledger-empty')).toBeInTheDocument();
    // Estado cuenta button is disabled because there is nothing to
    // export.
    expect(screen.getByTestId('ledger-cta-estado-cuenta')).toBeDisabled();
  });

  it('renders ledger rows with localized kind labels', () => {
    mockLedgerRows = [
      {
        id: 'r1',
        occurredAt: '2026-05-15T10:00:00Z',
        kind: 'payment',
        amount: -50,
        note: 'Abono efectivo',
        referenceSaleId: null,
      },
      {
        id: 'r2',
        occurredAt: '2026-05-10T10:00:00Z',
        kind: 'sale',
        amount: 100,
        note: null,
        referenceSaleId: 'sale-1',
      },
    ];
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    expect(screen.getByText('Payment')).toBeInTheDocument();
    expect(screen.getByText('Credit sale')).toBeInTheDocument();
  });

  it('exports the statement with a human-readable CSV filename', () => {
    mockLedgerRows = [
      {
        id: 'r1',
        occurredAt: '2026-05-15T10:00:00Z',
        kind: 'payment',
        amount: -50,
        note: 'Abono efectivo',
        referenceSaleId: null,
      },
    ];
    render(
      <CustomerLedgerModal
        isOpen
        customer={makeCustomer({
          name: 'Juan Pérez S.A.S.',
          taxId: 'NIT 900.123.456-7',
        })}
        onClose={vi.fn()}
      />
    );

    fireEvent.click(screen.getByTestId('ledger-cta-estado-cuenta'));

    // `CustomerLedgerModal` now resolves the filename via
    // the centralized `buildSemanticFilename` helper (mocked above to
    // a deterministic string). The component strips the `.csv`
    // extension before invoking `exportToCSV` (which appends it
    // again), so the mock receives the stem.
    expect(exportToCSVMock).toHaveBeenCalledWith(
      mockLedgerRows,
      expect.any(Array),
      'ledger-estadocuenta-test',
      { includeTimestamp: false }
    );
  });

  it('flips the balance pill to the danger tone when the customer owes money', () => {
    mockBalance = 150;
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    const balanceCell = screen.getByTestId('ledger-metric-balance');
    expect(balanceCell.className).toMatch(/danger/);
  });

  it('renders Sin cupo when creditLimit is 0', () => {
    render(
      <CustomerLedgerModal isOpen customer={makeCustomer({ creditLimit: 0 })} onClose={vi.fn()} />
    );
    expect(screen.getByTestId('ledger-metric-cupo')).toHaveTextContent('No limit');
  });

  it('flips the projected pill to the warning tone when balance exceeds cupo', () => {
    mockBalance = 300;
    render(
      <CustomerLedgerModal isOpen customer={makeCustomer({ creditLimit: 200 })} onClose={vi.fn()} />
    );
    const projected = screen.getByTestId('ledger-metric-projected');
    expect(projected.className).toMatch(/warning/);
  });

  it('enables Cargar a cuenta for admin users', () => {
    mockRole = 'admin';
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    const cta = screen.getByTestId('ledger-cta-cargar-cuenta');
    expect(cta).not.toBeDisabled();
  });

  it('disables Cargar a cuenta for manager users (admin-only gate)', () => {
    mockRole = 'manager';
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    const cta = screen.getByTestId('ledger-cta-cargar-cuenta');
    expect(cta).toBeDisabled();
    expect(cta).toHaveAttribute('title', expect.stringMatching(/Admin/i));
  });

  it('keeps the ledger panel open when Escape closes the abono modal', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={onClose} />);

    await user.click(screen.getByTestId('ledger-cta-abono'));
    expect(screen.getByRole('heading', { name: 'Receive payment' })).toBeInTheDocument();

    await user.keyboard('{Escape}');

    expect(screen.queryByRole('heading', { name: 'Receive payment' })).not.toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Account statement' })).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });
  it('routes both ledger writes through the critical-command path', () => {
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    expect(criticalPaths).toEqual(['customerLedger.addPayment', 'customerLedger.addAdjustment']);
  });

  it('translates monetary rejections in the inline payment dialog', async () => {
    criticalError = Object.assign(new Error('CUSTOMER_LEDGER_INVALID_AMOUNT'), {
      data: { errorCode: 'CUSTOMER_LEDGER_INVALID_AMOUNT' },
    });
    const user = userEvent.setup();
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    await user.click(screen.getByRole('button', { name: /receive payment/i }));
    expect(
      screen.getByText(
        'The rounded amount must not be zero or exceed the supported monetary range.'
      )
    ).toBeInTheDocument();
    expect(screen.queryByText('CUSTOMER_LEDGER_INVALID_AMOUNT')).not.toBeInTheDocument();
  });

  it('contains a handled mutation rejection at the form event boundary', async () => {
    criticalMutateAsync.mockRejectedValueOnce(new Error('CUSTOMER_LEDGER_INVALID_AMOUNT'));
    const user = userEvent.setup();
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);
    await user.click(screen.getByRole('button', { name: /receive payment/i }));
    fireEvent.change(screen.getByTestId('customer-ledger-amount-input'), {
      target: { value: '1' },
    });
    await user.click(screen.getByText('Confirm payment'));
    expect(criticalMutateAsync).toHaveBeenCalledOnce();
    expect(screen.getByRole('heading', { name: 'Receive payment' })).toBeInTheDocument();
  });

  it('sends a confirmed abono through the critical mutation', async () => {
    const user = userEvent.setup();
    render(<CustomerLedgerModal isOpen customer={makeCustomer()} onClose={vi.fn()} />);

    await user.click(screen.getByRole('button', { name: /receive payment/i }));
    fireEvent.change(screen.getByTestId('customer-ledger-amount-input'), {
      target: { value: '250' },
    });
    await user.click(screen.getByText('Confirm payment'));

    expect(criticalMutateAsync).toHaveBeenCalledExactlyOnceWith({
      customerId: 'cust-1',
      amount: 250,
      note: undefined,
      paymentMethod: 'cash',
    });
  });
});
