import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from '@/test/utils';

const {
  accountingUseQueryMock,
  settingsUseQueryMock,
  sitesUseQueryMock,
  updateAccountsMutateMock,
  rememberSiteMutateMock,
  rememberSiteResetMock,
} = vi.hoisted(() => ({
  accountingUseQueryMock: vi.fn(),
  settingsUseQueryMock: vi.fn(),
  sitesUseQueryMock: vi.fn(),
  updateAccountsMutateMock: vi.fn(),
  rememberSiteMutateMock: vi.fn(),
  rememberSiteResetMock: vi.fn(),
}));

const pucAccounts = {
  paymentMethods: {
    cash: '110505',
    card: '111005',
    transfer: '111005',
    credit: '130505',
    other: '110505',
  },
  income: '413595',
  iva: '240802',
  inc: '246205',
  tips: '238095',
  receivable: '130505',
  storeCredit: '280505',
  loyalty: '280505',
  refunds: '417595',
  rounding: '429581',
  transferShortfall: '539595',
  transferSurplus: '429505',
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    sites: {
      list: {
        useQuery: () => sitesUseQueryMock(),
      },
    },
    reports: {
      accounting: {
        vouchers: {
          useQuery: (input: unknown, options: unknown) => accountingUseQueryMock(input, options),
        },
        settings: {
          useQuery: () => settingsUseQueryMock(),
        },
        updateAccounts: {
          useMutation: () => ({
            mutate: updateAccountsMutateMock,
            isPending: false,
            error: null,
          }),
        },
        rememberSite: {
          useMutation: () => ({
            mutate: rememberSiteMutateMock,
            reset: rememberSiteResetMock,
            isSuccess: false,
            error: null,
          }),
        },
      },
    },
  },
}));

import { AccountingExportPage } from './AccountingExportPage';

beforeEach(() => {
  accountingUseQueryMock.mockReset();
  settingsUseQueryMock.mockReset();
  sitesUseQueryMock.mockReset();
  updateAccountsMutateMock.mockReset();
  rememberSiteMutateMock.mockReset();
  rememberSiteResetMock.mockReset();
  sitesUseQueryMock.mockReturnValue({
    data: {
      items: [
        { id: 'site-1', name: 'Main site' },
        { id: 'site-2', name: 'Second site' },
      ],
    },
    isLoading: false,
  });
  settingsUseQueryMock.mockReturnValue({
    data: {
      schemaVersion: 2,
      pucDefaultsVersion: 2,
      accounts: pucAccounts,
      defaults: pucAccounts,
      lastSiteId: 'site-2',
    },
    isLoading: false,
    error: null,
  });
  accountingUseQueryMock.mockReturnValue({
    data: { vouchers: [], truncated: false },
    error: null,
    isLoading: false,
  });
});

const voucher = (kind: string, eventId: string, total: number, refundAmount = 0) => ({
  kind,
  eventId,
  saleNumber: `VTA-${eventId}`,
  createdAt: '2026-07-15T10:00:00.000Z',
  localDate: '2026-07-15',
  siteNameSnapshot: 'Main site',
  customerNameSnapshot: null,
  customerTaxIdSnapshot: null,
  currencyCode: 'COP',
  subtotal: total,
  discountAmount: 0,
  taxAmount: 0,
  tipAmount: 0,
  serviceChargeAmount: 0,
  total,
  ivaAmount: 0,
  incAmount: 0,
  lines: [],
  payments: [{ method: 'cash', destination: 'cash', amount: total }],
  fiscalDocumentNumber: null,
  fiscalCufe: null,
  fiscalStatus: null,
  refundAmount,
  taxReconciled: true,
  paymentReconciled: true,
});

describe('AccountingExportPage date range', () => {
  it('disables the accounting request and exports while the range is invalid', async () => {
    render(<AccountingExportPage />);
    await waitFor(() => {
      expect(accountingUseQueryMock).toHaveBeenLastCalledWith(
        expect.objectContaining({ siteId: 'site-2' }),
        expect.objectContaining({ enabled: true })
      );
    });

    fireEvent.change(screen.getByLabelText(/^(From|Desde)$/), {
      target: { value: '9999-12-31' },
    });

    expect(accountingUseQueryMock).toHaveBeenLastCalledWith(
      expect.any(Object),
      expect.objectContaining({ enabled: false })
    );
    expect(screen.getByTestId('accounting-invalid-range')).toHaveAttribute('role', 'alert');
    expect(screen.getByTestId('accounting-export-journal')).toBeDisabled();
    expect(screen.getByTestId('accounting-export-generic')).toBeDisabled();
  });

  it('hydrates and persists the last tenant site without issuing an enabled all-sites request', async () => {
    render(<AccountingExportPage />);

    await waitFor(() => {
      expect(screen.getByTestId('accounting-site-filter')).toHaveValue('site-2');
    });
    const enabledCalls = accountingUseQueryMock.mock.calls.filter(
      call => (call[1] as { enabled?: boolean }).enabled
    );
    expect(enabledCalls.every(call => (call[0] as { siteId?: string }).siteId === 'site-2')).toBe(
      true
    );

    fireEvent.change(screen.getByTestId('accounting-site-filter'), {
      target: { value: 'site-1' },
    });
    expect(rememberSiteResetMock).toHaveBeenCalledOnce();
    expect(rememberSiteMutateMock).toHaveBeenCalledWith({ siteId: 'site-1' });
  });

  it('submits validated PUC account edits', async () => {
    render(<AccountingExportPage />);
    fireEvent.click(screen.getByText(/PUC account configuration|Configuración de cuentas PUC/));

    const income = await screen.findByLabelText(/Sales income|Ingreso por ventas/);
    fireEvent.change(income, { target: { value: '413596' } });
    fireEvent.click(screen.getByTestId('accounting-save-puc'));

    expect(updateAccountsMutateMock).toHaveBeenCalledWith({
      ...pucAccounts,
      income: '413596',
    });
  });

  it('permite editar las cuentas de faltante y sobrante en transferencias', async () => {
    render(<AccountingExportPage />);
    fireEvent.click(screen.getByText(/PUC account configuration|Configuración de cuentas PUC/));

    fireEvent.change(
      await screen.findByLabelText(/Transfer shortfall|Faltante en transferencias/),
      {
        target: { value: '530596' },
      }
    );
    fireEvent.change(screen.getByLabelText(/Transfer surplus|Sobrante en transferencias/), {
      target: { value: '238096' },
    });
    fireEvent.click(screen.getByTestId('accounting-save-puc'));

    expect(updateAccountsMutateMock).toHaveBeenCalledWith({
      ...pucAccounts,
      transferShortfall: '530596',
      transferSurplus: '238096',
    });
  });

  it('exporta y guarda con un servidor que no conoce las cuentas de transferencias', async () => {
    const older: Partial<typeof pucAccounts> = { ...pucAccounts };
    delete older.transferShortfall;
    delete older.transferSurplus;
    settingsUseQueryMock.mockReturnValue({
      data: { accounts: older, defaults: older, lastSiteId: null },
      isLoading: false,
      error: null,
    });
    accountingUseQueryMock.mockReturnValue({
      data: { vouchers: [voucher('sale', 's1', 100_000)], truncated: false },
      error: null,
      isLoading: false,
    });
    render(<AccountingExportPage />);
    expect(screen.getByTestId('accounting-export-journal')).toBeEnabled();

    fireEvent.click(screen.getByText(/PUC account configuration|Configuración de cuentas PUC/));
    const income = await screen.findByLabelText(/Sales income|Ingreso por ventas/);
    expect(
      screen.queryByLabelText(/Transfer shortfall|Faltante en transferencias/)
    ).not.toBeInTheDocument();
    fireEvent.change(income, { target: { value: '413596' } });
    fireEvent.click(screen.getByTestId('accounting-save-puc'));
    expect(updateAccountsMutateMock).toHaveBeenCalledWith({ ...older, income: '413596' });
  });

  it('avisa las ventas cuya resolución de transferencia ya no está en la auditoría sin bloquear', () => {
    const mock = (erasedTransferResolutions: string[]) =>
      accountingUseQueryMock.mockReturnValue({
        data: {
          vouchers: [voucher('void', 's1', 100_000)],
          truncated: false,
          erasedTransferResolutions,
        },
        error: null,
        isLoading: false,
      });
    mock([]);
    const { unmount } = render(<AccountingExportPage />);
    expect(screen.queryByTestId('accounting-erased-transfers')).not.toBeInTheDocument();
    expect(accountingUseQueryMock).toHaveBeenLastCalledWith(
      expect.objectContaining({ includeTransferDifferences: true }),
      expect.any(Object)
    );
    unmount();

    mock(['VTA-000101', 'VTA-000102']);
    render(<AccountingExportPage />);
    expect(screen.getByTestId('accounting-erased-transfers')).toHaveTextContent(
      /2 (sale|venta)\(s\).*VTA-000101, VTA-000102/
    );
    expect(screen.getByTestId('accounting-export-journal')).toBeEnabled();
  });

  it('rejects a zero-prefixed PUC account before submitting', async () => {
    render(<AccountingExportPage />);
    fireEvent.click(screen.getByText(/PUC account configuration|Configuración de cuentas PUC/));

    fireEvent.change(await screen.findByLabelText(/Sales income|Ingreso por ventas/), {
      target: { value: '0000' },
    });

    expect(screen.getByTestId('accounting-save-puc')).toBeDisabled();
    expect(updateAccountsMutateMock).not.toHaveBeenCalled();
  });

  it('surfaces a site loading failure while keeping accounting requests disabled', () => {
    sitesUseQueryMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      error: new Error('db'),
    });
    render(<AccountingExportPage />);

    expect(screen.getByRole('alert')).toHaveTextContent(
      /Sites could not be loaded|No se pudieron cargar las sedes/
    );
    expect(accountingUseQueryMock).toHaveBeenLastCalledWith(
      expect.any(Object),
      expect.objectContaining({ enabled: false })
    );
  });

  it('blocks exports when a refund does not reconcile with its payment destinations', () => {
    accountingUseQueryMock.mockReturnValue({
      data: {
        vouchers: [
          {
            kind: 'refund',
            eventId: 'return-corrupt-payment',
            saleNumber: 'VTA-000404',
            createdAt: '2026-07-15T15:00:00.000Z',
            localDate: '2026-07-15',
            siteNameSnapshot: 'Main site',
            customerNameSnapshot: 'Test customer',
            customerTaxIdSnapshot: '900123456',
            currencyCode: 'COP',
            subtotal: 100,
            discountAmount: 0,
            taxAmount: 0,
            tipAmount: 0,
            serviceChargeAmount: 0,
            total: 100,
            ivaAmount: 0,
            incAmount: 0,
            lines: [],
            payments: [{ method: 'cash', destination: 'cash', amount: 40 }],
            fiscalDocumentNumber: null,
            fiscalCufe: null,
            fiscalStatus: null,
            refundAmount: 100,
            taxReconciled: true,
            paymentReconciled: false,
          },
        ],
        truncated: false,
      },
      error: null,
      isLoading: false,
    });

    render(<AccountingExportPage />);

    expect(screen.getByTestId('accounting-payment-unreconciled')).toHaveTextContent('VTA-000404');
    expect(screen.getByTestId('accounting-export-journal')).toBeDisabled();
    expect(screen.getByTestId('accounting-export-generic')).toBeDisabled();
  });

  it('warns how many refunds and voids the invoice CSV leaves out, only when there are some', () => {
    const mockVouchers = (vouchers: ReturnType<typeof voucher>[]) =>
      accountingUseQueryMock.mockReturnValue({
        data: { vouchers, truncated: false },
        error: null,
        isLoading: false,
      });

    mockVouchers([voucher('sale', 's1', 100_000)]);
    const { unmount } = render(<AccountingExportPage />);
    expect(screen.queryByTestId('accounting-siigo-exclusions')).not.toBeInTheDocument();
    expect(screen.queryByTestId('accounting-siigo-transfer-differences')).not.toBeInTheDocument();
    unmount();

    mockVouchers([
      voucher('sale', 's1', 100_000),
      voucher('void', 'v1', 30_000),
      voucher('refund', 'r1', 15_000, 15_000),
    ]);
    render(<AccountingExportPage />);
    const notice = screen.getByTestId('accounting-siigo-exclusions');
    expect(notice).toHaveTextContent(/2 (events|eventos)/i);
    expect(notice).toHaveTextContent(/45[.,]000/);
    cleanup();

    mockVouchers([
      voucher('sale', 's1', 100_000),
      voucher('transfer_shortfall', 'd1', 0),
      voucher('transfer_surplus', 'd2', 0),
      voucher('transfer_shortfall_void', 'd3', 0),
    ]);
    render(<AccountingExportPage />);
    expect(screen.getByTestId('accounting-siigo-transfer-differences')).toHaveTextContent(
      /3 (transfer differences|diferencias de transferencia)/i
    );
    expect(screen.queryByTestId('accounting-siigo-exclusions')).not.toBeInTheDocument();
  });
});
