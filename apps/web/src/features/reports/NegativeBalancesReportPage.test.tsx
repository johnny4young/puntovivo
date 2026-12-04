import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@/test/utils';
import i18n from '@/i18n';
import { NegativeBalancesReportPage } from './NegativeBalancesReportPage';

interface MockRow {
  customerId: string;
  customerName: string;
  customerTaxId: string | null;
  balance: number;
  lastEntryAt: string;
  lastEntryKind: 'sale' | 'payment' | 'adjustment' | 'sale_reversal';
  includesSaleReversal: boolean;
}

interface MockData {
  summary: { customerCount: number; totalBalance: number };
  rows: MockRow[];
}

let mockData: MockData | null = null;
let mockLoading = false;
let mockError: { message: string } | null = null;
let lastInput: Record<string, unknown> | null = null;
const exportToCSVMock = vi.fn();
const toastErrorMock = vi.fn();
vi.mock('@/services/export/exportService', () => ({
  exportToCSV: (...args: unknown[]) => exportToCSVMock(...args),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ error: toastErrorMock }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    reports: {
      receivables: {
        negativeBalances: {
          useQuery: (input: Record<string, unknown>) => {
            lastInput = input;
            return { data: mockData, isLoading: mockLoading, error: mockError };
          },
        },
      },
    },
  },
}));

vi.mock('@/lib/translateServerError', () => ({
  translateServerError: (_error: unknown, _t: unknown, fallback: string) => fallback,
}));

const rows: MockRow[] = [
  {
    customerId: 'c-1',
    customerName: 'Devolución SAS',
    customerTaxId: '900123',
    balance: -40,
    lastEntryAt: '2026-01-03T10:00:00Z',
    lastEntryKind: 'sale_reversal',
    includesSaleReversal: true,
  },
  {
    customerId: 'c-2',
    customerName: 'Anticipo Ltda',
    customerTaxId: null,
    balance: -30,
    lastEntryAt: '2026-01-02T10:00:00Z',
    lastEntryKind: 'payment',
    includesSaleReversal: false,
  },
];

beforeEach(async () => {
  mockData = null;
  mockLoading = false;
  mockError = null;
  lastInput = null;
  exportToCSVMock.mockReset();
  toastErrorMock.mockReset();
  await act(() => i18n.changeLanguage('es'));
});

describe('NegativeBalancesReportPage', () => {
  it('shows the loading copy, then the error strip when the query fails', () => {
    mockLoading = true;
    const { unmount } = render(<NegativeBalancesReportPage />);
    expect(screen.getByText('Cargando el reporte…')).toBeInTheDocument();
    unmount();

    mockLoading = false;
    mockError = { message: 'boom' };
    render(<NegativeBalancesReportPage />);
    expect(screen.getByRole('alert')).toHaveTextContent(
      'No se pudo cargar el reporte de saldos negativos.'
    );
  });

  it('lists each customer with balance, last entry and reversal flag in server order', async () => {
    mockData = { summary: { customerCount: 2, totalBalance: -70 }, rows };
    render(<NegativeBalancesReportPage />);

    expect(await screen.findByRole('heading', { name: 'Saldos negativos' })).toBeInTheDocument();
    expect(lastInput).toEqual({ limit: 500 });
    expect(screen.getByTestId('negative-balances-summary')).toHaveTextContent('2');

    const bodyRows = within(screen.getByTestId('negative-balances-table')).getAllByRole('row');
    expect(bodyRows).toHaveLength(3);
    expect(bodyRows[1]).toHaveTextContent('Devolución SAS');
    expect(bodyRows[1]).toHaveTextContent('900123');
    expect(bodyRows[1]).toHaveTextContent('Devolución o anulación');
    expect(within(bodyRows[1]!).getByText('Sí')).toBeInTheDocument();
    expect(bodyRows[2]).toHaveTextContent('Anticipo Ltda');
    expect(bodyRows[2]).toHaveTextContent('Sin documento');
    expect(bodyRows[2]).toHaveTextContent('Abono');
    expect(within(bodyRows[2]!).getByText('No')).toBeInTheDocument();
    expect(screen.queryByTestId('negative-balances-truncated')).not.toBeInTheDocument();
  });

  it('says how many rows are shown when the server caps the list', () => {
    mockData = { summary: { customerCount: 600, totalBalance: -9000 }, rows };
    render(<NegativeBalancesReportPage />);
    expect(screen.getByTestId('negative-balances-truncated')).toHaveTextContent(
      'Se muestran 2 de 600 clientes.'
    );
  });

  it('shows the empty state and no export without negative balances', () => {
    mockData = { summary: { customerCount: 0, totalBalance: 0 }, rows: [] };
    render(<NegativeBalancesReportPage />);
    expect(screen.getByText('Sin saldos negativos')).toBeInTheDocument();
    expect(screen.queryByTestId('negative-balances-export-csv')).not.toBeInTheDocument();
  });

  it('exports the listed rows to CSV with translated labels', async () => {
    mockData = { summary: { customerCount: 2, totalBalance: -70 }, rows };
    render(<NegativeBalancesReportPage />);

    fireEvent.click(screen.getByTestId('negative-balances-export-csv'));

    await waitFor(() => expect(exportToCSVMock).toHaveBeenCalledTimes(1));
    const [exported, columns, filename] = exportToCSVMock.mock.calls[0]!;
    expect(exported).toEqual([
      expect.objectContaining({
        customer: 'Devolución SAS',
        taxId: '900123',
        balance: -40,
        lastEntryKind: 'Devolución o anulación',
        reversal: 'Sí',
      }),
      expect.objectContaining({ customer: 'Anticipo Ltda', taxId: '', reversal: 'No' }),
    ]);
    expect(columns).toHaveLength(6);
    expect(filename).toBe('saldos-negativos');
  });

  it('tells the user when the export chunk fails to load', async () => {
    mockData = { summary: { customerCount: 2, totalBalance: -70 }, rows };
    vi.resetModules();
    vi.doMock('@/services/export/exportService', () => {
      throw new Error('Failed to fetch dynamically imported module');
    });
    render(<NegativeBalancesReportPage />);

    fireEvent.click(screen.getByTestId('negative-balances-export-csv'));

    await waitFor(() =>
      expect(toastErrorMock).toHaveBeenCalledWith({
        title: 'No se pudo cargar la exportación CSV. Recargue la página e intente de nuevo.',
      })
    );
    expect(exportToCSVMock).not.toHaveBeenCalled();
    vi.doUnmock('@/services/export/exportService');
    vi.resetModules();
  });
});
