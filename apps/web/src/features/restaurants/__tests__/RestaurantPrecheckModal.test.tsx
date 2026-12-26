import { cleanup, fireEvent, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from '@/test/utils';
import i18n from '@/i18n';
import { __localeStoreForTests } from '@/features/locale/LocaleProvider';
import { RestaurantPrecheckModal } from '../RestaurantPrecheckModal';

const h = vi.hoisted(() => ({
  getPrecheck: vi.fn(),
  printMutate: vi.fn(),
  printOptions: {} as { onSuccess?: (result: unknown) => Promise<void> | void },
  printHtmlDocument: vi.fn().mockResolvedValue(undefined),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
  invalidate: vi.fn(),
}));

vi.mock('@/lib/receiptDocumentPrint', () => ({
  printHtmlDocument: (opts: unknown) => h.printHtmlDocument(opts),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: h.toastSuccess, error: h.toastError }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (_path: string, opts: typeof h.printOptions) => {
    h.printOptions = opts;
    return { mutate: h.printMutate, isPending: false };
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      restaurantTables: { listSummary: { invalidate: h.invalidate } },
      restaurantServices: { getTableState: { invalidate: h.invalidate } },
    }),
    restaurantServices: {
      getPrecheck: { useQuery: h.getPrecheck },
    },
  },
}));

describe('RestaurantPrecheckModal', () => {
  const setTestCountry = (countryCode: string) => {
    const current = __localeStoreForTests.getState().resolved;
    __localeStoreForTests.getState().setResolved({
      ...current,
      countryCode,
      isFallback: false,
    });
  };

  afterEach(() => {
    cleanup();
    __localeStoreForTests.getState().reset();
  });

  beforeEach(async () => {
    vi.clearAllMocks();
    setTestCountry('CO');
    await i18n.changeLanguage('es');
    await i18n.loadNamespaces('restaurants');
    h.getPrecheck.mockImplementation((input: { tipPercent?: number }) => {
      const tipPercent = input?.tipPercent ?? 10;
      const countryCode = __localeStoreForTests.getState().resolved.countryCode;
      const isColombia = countryCode === 'CO';
      const baseTotal = 50000;
      const suggestedTipAmount = (baseTotal * tipPercent) / 100;
      return {
        isLoading: false,
        isError: false,
        data: {
          isFiscalDocument: false,
          countryCode,
          maxSuggestedTipPercent: isColombia ? 10 : 100,
          tenantName: 'Restaurante Demo',
          siteName: 'Sede Norte',
          tableId: 't-1',
          tableName: 'Mesa 1',
          checkId: 'c-1',
          checkLabel: null,
          saleNumbers: ['POS-001'],
          waiterName: 'Mesero',
          currencyCode: 'COP',
          generatedAt: '2026-11-26T20:00:00.000Z',
          items: [
            {
              saleItemId: 'si-1',
              productName: 'Ajiaco',
              quantity: 2,
              unitPrice: 25000,
              total: 50000,
              seatNumber: 1,
              modifiers: [],
              notes: null,
            },
          ],
          subtotal: 50000,
          taxAmount: 0,
          discountAmount: 0,
          serviceChargeAmount: 0,
          baseTotal,
          tipPercent,
          suggestedTipAmount,
          totalWithTip: baseTotal + suggestedTipAmount,
          voluntaryTipNoticeEs: isColombia
            ? `PROPINA VOLUNTARIA (Ley 1935 de 2018): Se sugiere una propina voluntaria del ${tipPercent}%. Usted puede aceptarla, modificarla o rechazarla.`
            : `PROPINA VOLUNTARIA: Se sugiere una propina voluntaria del ${tipPercent}%. Usted puede aceptarla, modificarla o rechazarla.`,
          voluntaryTipNoticeEn: isColombia
            ? `VOLUNTARY TIP (Law 1935 of 2018): A suggested voluntary tip of ${tipPercent}% is shown. You may accept, adjust, or decline it.`
            : `VOLUNTARY TIP: A suggested voluntary tip of ${tipPercent}% is shown. You may accept, adjust, or decline it.`,
          escposDocument: { lines: [] },
        },
      };
    });
  });

  it('limita en Colombia los presets a 0 % y 10 %, topa el campo en 10 y cita la Ley 1935 de 2018', () => {
    render(<RestaurantPrecheckModal tableId="t-1" tableName="Mesa 1" onClose={vi.fn()} />);

    expect(screen.getByTestId('precheck-modal')).toHaveTextContent('No es factura de venta');
    expect(screen.getByTestId('precheck-legal-notice')).toHaveTextContent('Ley 1935 de 2018');
    expect(screen.getByTestId('precheck-tip-preset-0')).toBeInTheDocument();
    expect(screen.getByTestId('precheck-tip-preset-10')).toBeInTheDocument();
    expect(screen.queryByTestId('precheck-tip-preset-15')).not.toBeInTheDocument();

    const tipInput = screen.getByTestId('precheck-tip-input');
    expect(tipInput).toHaveValue(10);
    expect(tipInput).toHaveAttribute('max', '10');

    fireEvent.change(tipInput, { target: { value: '15' } });
    expect(tipInput).toHaveValue(10);

    fireEvent.change(tipInput, { target: { value: '40' } });
    expect(tipInput).toHaveValue(10);

    fireEvent.click(screen.getByTestId('precheck-print-cta'));
    expect(h.printMutate).toHaveBeenCalledWith({
      tableId: 't-1',
      tipPercent: 10,
      markBillRequested: true,
    });

    fireEvent.click(screen.getByTestId('precheck-tip-preset-0'));
    expect(tipInput).toHaveValue(0);
    fireEvent.click(screen.getByTestId('precheck-print-cta'));
    expect(h.printMutate).toHaveBeenLastCalledWith({
      tableId: 't-1',
      tipPercent: 0,
      markBillRequested: true,
    });
  });

  it('mantiene 0 %, 10 % y 15 % con tope del 100 % y sin cita a la Ley 1935 fuera de Colombia', () => {
    setTestCountry('CL');
    render(<RestaurantPrecheckModal tableId="t-1" tableName="Mesa 1" onClose={vi.fn()} />);

    expect(screen.getByTestId('precheck-tip-preset-0')).toBeInTheDocument();
    expect(screen.getByTestId('precheck-tip-preset-10')).toBeInTheDocument();
    expect(screen.getByTestId('precheck-tip-preset-15')).toBeInTheDocument();
    expect(screen.getByTestId('precheck-tip-input')).toHaveAttribute('max', '100');
    expect(screen.getByTestId('precheck-legal-notice')).not.toHaveTextContent('1935');

    fireEvent.click(screen.getByTestId('precheck-tip-preset-15'));
    expect(screen.getByTestId('precheck-tip-input')).toHaveValue(15);

    fireEvent.click(screen.getByTestId('precheck-print-cta'));
    expect(h.printMutate).toHaveBeenCalledWith({
      tableId: 't-1',
      tipPercent: 15,
      markBillRequested: true,
    });
  });

  it('delegates browser fallback printing to printHtmlDocument with unclipped items, modifier quantities, and localized without prefix', async () => {
    await i18n.changeLanguage('en');
    h.getPrecheck.mockReturnValue({
      isLoading: false,
      isError: false,
      data: {
        isFiscalDocument: false,
        tenantName: 'Demo',
        siteName: 'North',
        tableId: 't-1',
        tableName: 'Table 1',
        checkId: 'c-1',
        checkLabel: null,
        saleNumbers: ['POS-009'],
        waiterName: 'Alex',
        currencyCode: 'COP',
        generatedAt: '2026-11-26T20:00:00.000Z',
        items: [
          {
            saleItemId: 'si-1',
            productName: 'Burger',
            quantity: 1,
            unitPrice: 28000,
            total: 28000,
            seatNumber: 1,
            modifiers: [
              { name: 'Cheese', quantity: 2, unitPriceDelta: 3000, groupKind: 'extra' },
              { name: 'Onion', quantity: 1, unitPriceDelta: 0, groupKind: 'without' },
            ],
            notes: null,
          },
        ],
        subtotal: 28000,
        taxAmount: 0,
        discountAmount: 0,
        serviceChargeAmount: 0,
        baseTotal: 28000,
        tipPercent: 10,
        suggestedTipAmount: 2800,
        totalWithTip: 30800,
        voluntaryTipNoticeEs: 'ES notice',
        voluntaryTipNoticeEn: 'EN notice',
        escposDocument: { lines: [] },
      },
    });

    render(<RestaurantPrecheckModal tableId="t-1" tableName="Table 1" onClose={vi.fn()} />);
    expect(screen.getByTestId('precheck-items')).toHaveTextContent('+ 2× Cheese');
    expect(screen.getByTestId('precheck-items')).toHaveTextContent('no Onion');

    const currentData = h.getPrecheck.mock.results[0]!.value.data;
    await h.printOptions.onSuccess?.({
      precheck: currentData,
      printedVia: 'browser',
      outboxId: null,
    });
    expect(h.printHtmlDocument).toHaveBeenCalledTimes(1);
  });

  it('prints the service charge row in the browser fallback so the base total adds up', async () => {
    await i18n.changeLanguage('en');
    render(<RestaurantPrecheckModal tableId="t-1" tableName="Mesa 1" onClose={vi.fn()} />);
    const data = h.getPrecheck.mock.results[0]!.value.data;
    await h.printOptions.onSuccess?.({
      precheck: { ...data, serviceChargeAmount: 5000, baseTotal: 55000 },
      printedVia: 'browser',
      outboxId: null,
    });
    const [opts] = h.printHtmlDocument.mock.calls[0] as [
      { buildHtml: (o: { autoPrint: boolean }) => string },
    ];
    expect(opts.buildHtml({ autoPrint: false })).toContain('Service charge');
  });
});
