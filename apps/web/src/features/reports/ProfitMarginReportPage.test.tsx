import { describe, expect, it, vi, beforeEach } from 'vitest';
import { act, fireEvent, render, screen } from '@/test/utils';
import { ProfitMarginReportPage } from './ProfitMarginReportPage';
import i18n from '@/i18n';
import { formatDate, formatNumber } from '@/lib/utils';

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

interface MockShrinkage {
  totalCost: number;
  totalMovements: number;
  unvaluedMovementCount: number;
  commercialGrossProfit: number;
  commercialGrossMarginPct: number;
  netMerchandiseProfit: number;
  netMerchandiseMarginPct: number;
  byReason: Array<{
    reason: 'expiry' | 'damage' | 'shrinkage' | 'transfer_shortage';
    movementCount: number;
    unvaluedMovementCount: number;
    quantity: number;
    cost: number;
  }>;
  topProducts: Array<{
    productId: string;
    name: string;
    sku: string;
    unitAbbreviation: string | null;
    movementCount: number;
    unvaluedMovementCount: number;
    quantity: number;
    cost: number;
    primaryReason: 'expiry' | 'damage' | 'shrinkage' | 'transfer_shortage';
  }>;
  transferShortages: Array<{
    transferItemId: string;
    transferId: string;
    receivedAt: string;
    fromSiteId: string;
    fromSiteName: string;
    toSiteId: string;
    toSiteName: string;
    productId: string;
    productName: string;
    productSku: string;
    unitAbbreviation: string | null;
    quantity: number;
    cost: number;
    unvalued: boolean;
  }>;
}

interface MockProductRow {
  productId: string;
  name: string;
  sku: string;
  quantity: number;
  revenue: number;
  cogs: number;
  grossProfit: number;
  grossMarginPct: number;
}

interface MockData {
  summary: MockSummary;
  products: MockProductRow[];
  productCount: number;
  losingProducts: MockProductRow[];
  losingProductCount: number;
  byPaymentMethod: MockPaymentRow[];
  byPaymentChannel: MockChannelRow[];
  inventoryShrinkage: MockShrinkage;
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
    productCount: overrides.products?.length ?? 0,
    losingProducts: [],
    losingProductCount: overrides.losingProducts?.length ?? 0,
    byPaymentMethod: [],
    byPaymentChannel: [],
    inventoryShrinkage: {
      totalCost: 0,
      totalMovements: 0,
      unvaluedMovementCount: 0,
      commercialGrossProfit: overrides.summary?.grossProfit ?? 0,
      commercialGrossMarginPct: overrides.summary?.grossMarginPct ?? 0,
      netMerchandiseProfit: overrides.summary?.grossProfit ?? 0,
      netMerchandiseMarginPct: overrides.summary?.grossMarginPct ?? 0,
      byReason: [],
      topProducts: [],
      transferShortages: [],
    },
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

  it('reaches the products sold at a loss behind the most profitable ones, on screen and in the CSV', () => {
    const row = (id: string, grossProfit: number): MockProductRow => ({
      productId: id,
      name: `Producto ${id}`,
      sku: id,
      quantity: 1,
      revenue: 10_000,
      cogs: 10_000 - grossProfit,
      grossProfit,
      grossMarginPct: grossProfit / 100,
    });
    const winners = Array.from({ length: 55 }, (_, index) => row(`W-${index}`, 5_000 - index));
    mockData = makeData({
      products: winners,
      productCount: 57,
      losingProducts: [row('L-worst', -3_000), row('L-mild', -1_000)],
    });
    render(<ProfitMarginReportPage />);

    expect(screen.getByTestId('margin-products-range')).toHaveTextContent(/50.*57/);
    expect(screen.queryByText('Producto L-worst')).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('margin-export-products-csv'));
    const exported = exportToCSVMock.mock.calls.at(-1)?.[0] as MockProductRow[];
    expect(exported).toHaveLength(57);
    expect(exported.slice(-2).map(item => item.productId)).toEqual(['L-mild', 'L-worst']);

    const toggle = screen.getByTestId('margin-only-losses');
    expect(toggle).toHaveAttribute('aria-pressed', 'false');
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByText('Producto L-worst')).toBeInTheDocument();
    expect(screen.queryByText('Producto W-0')).not.toBeInTheDocument();
    expect(screen.queryByTestId('margin-products-range')).not.toBeInTheDocument();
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
      limit: 500,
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

  it('renders a compact one-line empty state when the period has no shrinkage movements', () => {
    mockData = makeData({
      summary: {
        revenue: 500_000,
        cogs: 300_000,
        cogsFromLots: 0,
        cogsFromSnapshot: 300_000,
        grossProfit: 200_000,
        grossMarginPct: 40,
        fees: 0,
        netProfit: 200_000,
        netMarginPct: 40,
        salesCount: 4,
        lineCount: 6,
      },
    });
    render(<ProfitMarginReportPage />);
    expect(screen.getByTestId('margin-inventory-shrinkage')).toBeInTheDocument();
    expect(screen.getByTestId('margin-shrinkage-empty')).toBeInTheDocument();
    expect(screen.queryByTestId('margin-shrinkage-bridge')).not.toBeInTheDocument();
    expect(screen.queryByTestId('margin-export-shrinkage-csv')).not.toBeInTheDocument();
  });

  it('labels the shrinkage bridge as covering every payment method while a method filter is active', () => {
    mockData = makeData({
      byPaymentMethod: [
        {
          method: 'card',
          salesCount: 4,
          revenue: 600_000,
          cogs: 420_000,
          grossProfit: 180_000,
          grossMarginPct: 30,
          fees: 0,
          netProfit: 180_000,
          netMarginPct: 30,
        },
      ],
      inventoryShrinkage: {
        totalCost: 10_000,
        totalMovements: 1,
        unvaluedMovementCount: 0,
        commercialGrossProfit: 180_000,
        commercialGrossMarginPct: 30,
        netMerchandiseProfit: 170_000,
        netMerchandiseMarginPct: 28.33,
        byReason: [
          {
            reason: 'damage',
            movementCount: 1,
            unvaluedMovementCount: 0,
            quantity: 1,
            cost: 10_000,
          },
        ],
        topProducts: [],
        transferShortages: [],
      },
    });
    render(<ProfitMarginReportPage />);
    const allMethodsLabel = i18n.t('reports:margin.shrinkage.bridge.commercialGrossAllMethods');
    const bridge = screen.getByTestId('margin-shrinkage-bridge');
    expect(bridge).not.toHaveTextContent(allMethodsLabel);

    fireEvent.click(screen.getByTestId('payment-method-row-card'));
    expect(screen.getByTestId('margin-shrinkage-bridge')).toHaveTextContent(allMethodsLabel);
  });

  it('renders the shrinkage reconciliation bridge, reason breakdown, top products, unvalued notice, and CSV export', () => {
    mockData = makeData({
      summary: {
        revenue: 1_000_000,
        cogs: 600_000,
        cogsFromLots: 0,
        cogsFromSnapshot: 600_000,
        grossProfit: 400_000,
        grossMarginPct: 40,
        fees: 0,
        netProfit: 400_000,
        netMarginPct: 40,
        salesCount: 10,
        lineCount: 15,
      },
      inventoryShrinkage: {
        totalCost: 65_000,
        totalMovements: 5,
        unvaluedMovementCount: 1,
        commercialGrossProfit: 400_000,
        commercialGrossMarginPct: 40,
        netMerchandiseProfit: 335_000,
        netMerchandiseMarginPct: 33.5,
        byReason: [
          {
            reason: 'expiry',
            movementCount: 3,
            unvaluedMovementCount: 0,
            quantity: 12,
            cost: 45_000,
          },
          {
            reason: 'damage',
            movementCount: 2,
            unvaluedMovementCount: 1,
            quantity: 4,
            cost: 20_000,
          },
        ],
        topProducts: [
          {
            productId: 'p-milk',
            name: 'Leche Entera 1L',
            sku: 'LAC-01',
            unitAbbreviation: 'KG',
            movementCount: 3,
            unvaluedMovementCount: 0,
            quantity: 8.5,
            cost: 45_000,
            primaryReason: 'expiry',
          },
        ],
        transferShortages: [],
      },
    });
    render(<ProfitMarginReportPage />);

    const bridge = screen.getByTestId('margin-shrinkage-bridge');
    expect(bridge.textContent).toMatch(/400/);
    expect(bridge.textContent).toMatch(/65/);
    expect(bridge.textContent).toMatch(/335/);
    expect(screen.getByTestId('margin-shrinkage-unvalued')).toBeInTheDocument();
    expect(screen.getByTestId('margin-shrinkage-unvalued')).not.toHaveTextContent(
      /histórico|historical/i
    );
    expect(screen.getByTestId('margin-shrinkage-reasons')).toHaveTextContent(
      /Vencimiento de lote|Lot expiry/i
    );
    expect(screen.getByTestId('margin-shrinkage-products')).toHaveTextContent('Leche Entera 1L');
    expect(screen.getByTestId('margin-shrinkage-products')).toHaveTextContent(
      `${formatNumber(8.5)} KG`
    );
    expect(screen.getByTestId('margin-shrinkage-movements-link')).toHaveAttribute(
      'href',
      '/inventory?view=movements'
    );

    fireEvent.click(screen.getByTestId('margin-export-shrinkage-csv'));
    expect(exportToCSVMock).toHaveBeenCalledTimes(1);
    expect(exportToCSVMock.mock.calls[0]?.[2]).toMatch(
      /^(rentabilidad-mermas|profitability-shrinkage)-/
    );
  });

  it('oculta la tabla de faltantes en traslados cuando transferShortages está vacío', () => {
    mockData = makeData({
      inventoryShrinkage: {
        totalCost: 10_000,
        totalMovements: 1,
        unvaluedMovementCount: 0,
        commercialGrossProfit: 100_000,
        commercialGrossMarginPct: 40,
        netMerchandiseProfit: 90_000,
        netMerchandiseMarginPct: 36,
        byReason: [
          {
            reason: 'shrinkage',
            movementCount: 1,
            unvaluedMovementCount: 0,
            quantity: 2,
            cost: 10_000,
          },
        ],
        topProducts: [],
        transferShortages: [],
      },
    });
    render(<ProfitMarginReportPage />);
    expect(screen.queryByTestId('margin-shrinkage-transfers')).not.toBeInTheDocument();
  });

  it('muestra el motivo de faltante en traslado, la tabla de ruta y costo sin valorar, y los incluye en el CSV', () => {
    const receivedValued = '2026-04-12T14:30:00.000Z';
    const receivedUnvalued = '2026-04-10T10:00:00.000Z';
    mockData = makeData({
      inventoryShrinkage: {
        totalCost: 12_000,
        totalMovements: 2,
        unvaluedMovementCount: 1,
        commercialGrossProfit: 200_000,
        commercialGrossMarginPct: 40,
        netMerchandiseProfit: 188_000,
        netMerchandiseMarginPct: 37.6,
        byReason: [
          {
            reason: 'transfer_shortage',
            movementCount: 2,
            unvaluedMovementCount: 1,
            quantity: 6,
            cost: 12_000,
          },
        ],
        topProducts: [
          {
            productId: 'p-arroz',
            name: 'Arroz blanco',
            sku: 'tr-arroz',
            unitAbbreviation: 'KG',
            movementCount: 2,
            unvaluedMovementCount: 1,
            quantity: 6,
            cost: 12_000,
            primaryReason: 'transfer_shortage',
          },
        ],
        transferShortages: [
          {
            transferItemId: 'ti-1',
            transferId: 'tr-1',
            receivedAt: receivedValued,
            fromSiteId: 's-1',
            fromSiteName: 'Sede Principal',
            toSiteId: 's-2',
            toSiteName: 'Sede Norte',
            productId: 'p-arroz',
            productName: 'Arroz blanco',
            productSku: 'tr-arroz',
            unitAbbreviation: 'KG',
            quantity: 4,
            cost: 12_000,
            unvalued: false,
          },
          {
            transferItemId: 'ti-2',
            transferId: 'tr-2',
            receivedAt: receivedUnvalued,
            fromSiteId: 's-2',
            fromSiteName: 'Sede Norte',
            toSiteId: 's-1',
            toSiteName: 'Sede Principal',
            productId: 'p-aceite',
            productName: 'Aceite vegetal',
            productSku: 'tr-aceite',
            unitAbbreviation: null,
            quantity: 2,
            cost: 0,
            unvalued: true,
          },
        ],
      },
    });
    render(<ProfitMarginReportPage />);

    expect(screen.getByTestId('margin-shrinkage-reasons')).toHaveTextContent(
      /Faltante en traslado|Transfer shortage/i
    );
    expect(screen.getByTestId('margin-shrinkage-products')).toHaveTextContent(
      /Faltante en traslado|Transfer shortage/i
    );

    const table = screen.getByTestId('margin-shrinkage-transfers');
    expect(table).toHaveTextContent('Sede Principal → Sede Norte');
    expect(table).toHaveTextContent('Sede Norte → Sede Principal');
    expect(table).toHaveTextContent('Arroz blanco');
    expect(table).toHaveTextContent('Aceite vegetal');
    expect(table).toHaveTextContent(formatDate(receivedValued));
    expect(table).toHaveTextContent(`${formatNumber(4)} KG`);
    expect(table).toHaveTextContent(/Sin costo|Unvalued/i);

    fireEvent.click(screen.getByTestId('margin-export-shrinkage-csv'));
    expect(exportToCSVMock).toHaveBeenCalledTimes(1);
    const csvRows = exportToCSVMock.mock.calls[0]?.[0] as Array<{
      section: string;
      label: string;
      movements: number | string;
      quantity: number | string;
      amount: number | string;
    }>;
    const valuedCsvRow = csvRows.find(
      r =>
        /Faltantes en traslados|Transfer shortages/i.test(r.section) &&
        r.label.includes('Arroz blanco (tr-arroz)')
    );
    const unvaluedCsvRow = csvRows.find(
      r =>
        /Faltantes en traslados|Transfer shortages/i.test(r.section) &&
        r.label.includes('Aceite vegetal (tr-aceite)')
    );
    expect(valuedCsvRow).toEqual(
      expect.objectContaining({
        movements: 1,
        amount: 12_000,
      })
    );
    expect(valuedCsvRow?.label).toContain(formatDate(receivedValued));
    expect(valuedCsvRow?.label).toContain('Sede Principal → Sede Norte');
    expect(unvaluedCsvRow).toEqual(
      expect.objectContaining({
        movements: 1,
        amount: expect.stringMatching(/Sin costo|Unvalued/i),
      })
    );
  });

  it('indica el recorte en el título y en el CSV cuando hay más faltantes en traslados que el límite mostrado', () => {
    mockData = makeData({
      inventoryShrinkage: {
        totalCost: 50_000,
        totalMovements: 25,
        unvaluedMovementCount: 0,
        commercialGrossProfit: 200_000,
        commercialGrossMarginPct: 40,
        netMerchandiseProfit: 150_000,
        netMerchandiseMarginPct: 30,
        byReason: [
          {
            reason: 'transfer_shortage',
            movementCount: 25,
            unvaluedMovementCount: 0,
            quantity: 25,
            cost: 50_000,
          },
        ],
        topProducts: [],
        transferShortages: [
          {
            transferItemId: 'ti-top',
            transferId: 'tr-top',
            receivedAt: '2026-04-12T14:30:00.000Z',
            fromSiteId: 's-1',
            fromSiteName: 'Sede Principal',
            toSiteId: 's-2',
            toSiteName: 'Sede Norte',
            productId: 'p-1',
            productName: 'Café molido',
            productSku: 'tr-cafe',
            unitAbbreviation: 'KG',
            quantity: 1,
            cost: 5_000,
            unvalued: false,
          },
        ],
      },
    });
    render(<ProfitMarginReportPage />);

    expect(screen.getByTestId('margin-inventory-shrinkage')).toHaveTextContent(
      /Faltantes en traslados \(1 de 25\)|Transfer shortages \(1 of 25\)/i
    );

    fireEvent.click(screen.getByTestId('margin-export-shrinkage-csv'));
    const csvRows = exportToCSVMock.mock.calls[0]?.[0] as Array<{
      section: string;
      label: string;
    }>;
    const transferRow = csvRows.find(r => r.label.includes('Café molido'));
    expect(transferRow?.section).toMatch(
      /Faltantes en traslados \(1 de 25\)|Transfer shortages \(1 of 25\)/i
    );
  });
});
