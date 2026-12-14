import { describe, expect, it, vi, beforeEach } from 'vitest';
import { act, fireEvent, render, screen } from '@/test/utils';
import { ProfitMarginReportPage } from './ProfitMarginReportPage';
import i18n from '@/i18n';

interface MockSummary {
  revenue: number;
  cogs: number;
  cogsFromLots: number;
  cogsFromSnapshot: number;
  grossProfit: number;
  grossMarginPct: number;
  fees: number;
  netProfit: number;
  netMarginPct: number;
  salesCount: number;
  lineCount: number;
}

interface MockPaymentRow {
  method: 'cash' | 'card' | 'transfer' | 'credit' | 'loyalty' | 'store_credit' | 'other';
  salesCount: number;
  revenue: number;
  cogs: number;
  grossProfit: number;
  grossMarginPct: number;
  fees: number;
  netProfit: number;
  netMarginPct: number;
}

interface MockChannelRow extends MockPaymentRow {
  channelKey: string;
  channelLabel: string | null;
  transferDestinationId: string | null;
}

interface MockData {
  summary: MockSummary;
  products: Array<{
    productId: string;
    name: string;
    sku: string;
    quantity: number;
    revenue: number;
    cogs: number;
    grossProfit: number;
    grossMarginPct: number;
  }>;
  byPaymentMethod: MockPaymentRow[];
  byPaymentChannel: MockChannelRow[];
}

let mockData: MockData | null = null;
let mockLoading = false;
let mockError: { message: string } | null = null;
let mockSites: Array<{ id: string; name: string; isActive: boolean }> = [];
let lastMarginInput: Record<string, unknown> | null = null;
let lastMarginOptions: { enabled?: boolean } | null = null;
const exportToCSVMock = vi.fn();
const downloadFileMock = vi.fn();

// The real CSV exporter runs so the asserted filename is the downloaded one.
vi.mock('@/services/export/exportService', async () => {
  const csv = await vi.importActual<typeof import('@/services/export/exportService/csv')>(
    '@/services/export/exportService/csv'
  );
  const filename = await vi.importActual<typeof import('@/services/export/exportService/filename')>(
    '@/services/export/exportService/filename'
  );
  return {
    exportToCSV: (...args: Parameters<typeof csv.exportToCSV>) => {
      exportToCSVMock(...args);
      csv.exportToCSV(...args);
    },
    generateFilename: filename.generateFilename,
  };
});

vi.mock('@/services/export/exportService/filename', async importOriginal => ({
  ...(await importOriginal<typeof import('@/services/export/exportService/filename')>()),
  downloadFile: (...args: unknown[]) => downloadFileMock(...args),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    sites: {
      list: {
        useQuery: () => ({
          data: { items: mockSites, activeSiteId: null },
          isLoading: false,
          error: null,
        }),
      },
    },
    reports: {
      profit: {
        margin: {
          useQuery: (input: Record<string, unknown>, options?: { enabled?: boolean }) => {
            lastMarginInput = input;
            lastMarginOptions = options ?? null;
            return {
              data: mockData,
              isLoading: mockLoading,
              error: mockError,
            };
          },
        },
      },
    },
  },
}));

vi.mock('@/lib/translateServerError', () => ({
  translateServerError: (_error: unknown, _t: unknown, fallback: string) => fallback,
}));

beforeEach(() => {
  mockData = null;
  mockLoading = false;
  mockError = null;
  mockSites = [{ id: 's-1', name: 'Sede Principal', isActive: true }];
  lastMarginInput = null;
  exportToCSVMock.mockReset();
  downloadFileMock.mockReset();
});

function makeData(overrides: Partial<MockData> = {}): MockData {
  return {
    summary: {
      revenue: 0,
      cogs: 0,
      cogsFromLots: 0,
      cogsFromSnapshot: 0,
      grossProfit: 0,
      grossMarginPct: 0,
      fees: 0,
      netProfit: 0,
      netMarginPct: 0,
      salesCount: 0,
      lineCount: 0,
    },
    products: [],
    byPaymentMethod: [],
    byPaymentChannel: [],
    ...overrides,
  };
}

describe('ProfitMarginReportPage', () => {
  it('renders the loading copy while the query resolves', () => {
    mockLoading = true;
    render(<ProfitMarginReportPage />);
    expect(screen.getByText(/Cargando|Loading/i)).toBeInTheDocument();
  });

  it('surfaces the translated error when the query fails', () => {
    mockError = { message: 'boom' };
    render(<ProfitMarginReportPage />);
    expect(screen.getByText(/No se pudo cargar|could not be loaded/i)).toBeInTheDocument();
  });

  it('renders the summary tiles with revenue, COGS, profit and margin', () => {
    mockData = makeData({
      summary: {
        revenue: 170,
        cogs: 63,
        cogsFromLots: 48,
        cogsFromSnapshot: 15,
        grossProfit: 107,
        grossMarginPct: 62.94,
        fees: 0,
        netProfit: 107,
        netMarginPct: 62.94,
        salesCount: 1,
        lineCount: 2,
      },
    });
    render(<ProfitMarginReportPage />);
    const summary = screen.getByTestId('margin-summary');
    expect(summary).toHaveTextContent(/Net product revenue|Ingresos netos por productos/);
    expect(
      screen.getByText(/never today's catalog cost|nunca al catálogo actual/)
    ).toBeInTheDocument();
    expect(summary.textContent).toMatch(/170/);
    expect(summary.textContent).toMatch(/63/);
    expect(summary.textContent).toMatch(/107/);
    expect(summary.textContent).toContain('62.9%');
  });

  it('renders the per-product breakdown rows', () => {
    mockData = makeData({
      summary: {
        revenue: 170,
        cogs: 63,
        cogsFromLots: 48,
        cogsFromSnapshot: 15,
        grossProfit: 107,
        grossMarginPct: 62.94,
        fees: 0,
        netProfit: 107,
        netMarginPct: 62.94,
        salesCount: 1,
        lineCount: 2,
      },
      products: [
        {
          productId: 'p1',
          name: 'Lotted Widget',
          sku: 'LOT-1',
          quantity: 10,
          revenue: 120,
          cogs: 48,
          grossProfit: 72,
          grossMarginPct: 60,
        },
        {
          productId: 'p2',
          name: 'Plain Gadget',
          sku: 'PLN-1',
          quantity: 5,
          revenue: 50,
          cogs: 15,
          grossProfit: 35,
          grossMarginPct: 70,
        },
      ],
    });
    render(<ProfitMarginReportPage />);
    expect(screen.getByText('Lotted Widget')).toBeInTheDocument();
    expect(screen.getByText('Plain Gadget')).toBeInTheDocument();
    expect(screen.getByText(/LOT-1/)).toBeInTheDocument();
  });

  it('renders the empty state when there are no products', () => {
    mockData = makeData();
    render(<ProfitMarginReportPage />);
    expect(
      screen.getAllByText(/Sin ventas en este rango|No sales in this range/i).length
    ).toBeGreaterThan(0);
    expect(screen.getByTestId('margin-by-payment-method')).toHaveTextContent(
      /Sin rentabilidad por medio de pago|No profitability by payment method/i
    );
  });

  it('supports local-day presets, site filter, payment cross-filter, transfer sub-channels, commissions, and CSV export', async () => {
    mockSites = [
      { id: 's-1', name: 'Sede Norte', isActive: true },
      { id: 's-2', name: 'Sede Sur', isActive: true },
    ];
    mockData = makeData({
      summary: {
        revenue: 1_500_000,
        cogs: 1_050_000,
        cogsFromLots: 0,
        cogsFromSnapshot: 1_050_000,
        grossProfit: 450_000,
        grossMarginPct: 30,
        fees: 21_000,
        netProfit: 429_000,
        netMarginPct: 28.6,
        salesCount: 9,
        lineCount: 12,
      },
      products: [
        {
          productId: 'p-1',
          name: 'Chaqueta Urbana',
          sku: 'CHQ-1',
          quantity: 5,
          revenue: 1_500_000,
          cogs: 1_050_000,
          grossProfit: 450_000,
          grossMarginPct: 30,
        },
      ],
      byPaymentMethod: [
        {
          method: 'transfer',
          salesCount: 5,
          revenue: 900_000,
          cogs: 630_000,
          grossProfit: 270_000,
          grossMarginPct: 30,
          fees: 0,
          netProfit: 270_000,
          netMarginPct: 30,
        },
        {
          method: 'card',
          salesCount: 4,
          revenue: 600_000,
          cogs: 420_000,
          grossProfit: 180_000,
          grossMarginPct: 30,
          fees: 21_000,
          netProfit: 159_000,
          netMarginPct: 26.5,
        },
      ],
      byPaymentChannel: [
        {
          channelKey: 'transfer:dest:d-nequi',
          method: 'transfer',
          channelLabel: 'Nequi Caja',
          transferDestinationId: 'd-nequi',
          salesCount: 3,
          revenue: 500_000,
          cogs: 350_000,
          grossProfit: 150_000,
          grossMarginPct: 30,
          fees: 0,
          netProfit: 150_000,
          netMarginPct: 30,
        },
        {
          channelKey: 'transfer:dest:d-bank',
          method: 'transfer',
          channelLabel: 'Bancolombia',
          transferDestinationId: 'd-bank',
          salesCount: 2,
          revenue: 400_000,
          cogs: 280_000,
          grossProfit: 120_000,
          grossMarginPct: 30,
          fees: 0,
          netProfit: 120_000,
          netMarginPct: 30,
        },
      ],
    });
    render(<ProfitMarginReportPage />);

    expect(lastMarginInput).toMatchObject({
      fromDay: expect.stringMatching(/^\d{4}-\d{2}-\d{2}$/),
      toDay: expect.stringMatching(/^\d{4}-\d{2}-\d{2}$/),
      limit: 50,
    });
    expect(lastMarginInput).not.toHaveProperty('fromDate');

    const section = screen.getByTestId('margin-by-payment-method');
    expect(section).toHaveTextContent('Nequi Caja');
    expect(section).toHaveTextContent('Bancolombia');
    expect(section).toHaveTextContent(/21/);
    expect(section).toHaveTextContent(/159/);

    // Site filter updates query
    fireEvent.change(screen.getByTestId('margin-site-filter'), { target: { value: 's-2' } });
    expect(lastMarginInput).toMatchObject({ siteId: 's-2' });

    // Date preset "Today" sets fromDay === toDay
    fireEvent.click(screen.getByTestId('margin-preset-today'));
    expect(lastMarginInput?.fromDay).toBe(lastMarginInput?.toDay);

    // Click payment method row to cross-filter, then clear
    fireEvent.click(screen.getByTestId('payment-method-row-card'));
    expect(lastMarginInput).toMatchObject({ paymentMethod: 'card' });
    expect(screen.getByTestId('margin-active-method-filter')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('payment-method-row-card'));
    expect(lastMarginInput).not.toHaveProperty('paymentMethod');

    // CSV exports
    fireEvent.click(screen.getByTestId('margin-export-methods-csv'));
    fireEvent.click(screen.getByTestId('margin-export-products-csv'));
    expect(exportToCSVMock).toHaveBeenCalledTimes(2);
    const [methodsCall, productsCall] = exportToCSVMock.mock.calls as [
      unknown[],
      [unknown, Array<{ key: string; header: string }>, string],
    ];
    expect(methodsCall[2]).toMatch(/^(rentabilidad-medios|profitability-by-method)-/);
    expect(productsCall[2]).toMatch(/^(rentabilidad-productos|profitability-by-product)-/);
    expect(productsCall[1].find(column => column.key === 'sku')?.header).toBe('SKU');
    // One extension and no timestamp: the date range already names the file.
    expect(downloadFileMock.mock.calls.map(call => call[1])).toEqual([
      expect.stringMatching(
        /^(rentabilidad-medios|profitability-by-method)-\d{4}-\d{2}-\d{2}-\d{4}-\d{2}-\d{2}\.csv$/
      ),
      expect.stringMatching(
        /^(rentabilidad-productos|profitability-by-product)-\d{4}-\d{2}-\d{2}-\d{4}-\d{2}-\d{2}\.csv$/
      ),
    ]);

    await act(() => i18n.changeLanguage('en'));
    try {
      fireEvent.click(screen.getByTestId('margin-export-methods-csv'));
      expect(exportToCSVMock.mock.calls.at(-1)?.[2]).toMatch(/^profitability-by-method-/);
    } finally {
      await act(() => i18n.changeLanguage('es'));
    }
  });

  it('disables the query and explains the 366-day limit when the selected range exceeds 366 days', () => {
    render(<ProfitMarginReportPage />);
    const fromInput = screen.getByLabelText(/desde|from/i, { selector: 'input' });
    const toInput = screen.getByLabelText(/hasta|to/i, { selector: 'input' });
    fireEvent.change(fromInput, { target: { value: '2024-01-01' } });
    fireEvent.change(toInput, { target: { value: '2025-12-31' } });

    expect(lastMarginOptions?.enabled).toBe(false);
    expect(screen.getByRole('alert')).toHaveTextContent(/366/);
  });
});
