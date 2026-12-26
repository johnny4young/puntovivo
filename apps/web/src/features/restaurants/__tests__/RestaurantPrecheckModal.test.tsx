import { fireEvent, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from '@/test/utils';
import i18n from '@/i18n';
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
  beforeEach(async () => {
    vi.clearAllMocks();
    await i18n.changeLanguage('es');
    await i18n.loadNamespaces('restaurants');
    h.getPrecheck.mockImplementation((input: { tipPercent?: number }) => {
      const tipPercent = input?.tipPercent ?? 10;
      const baseTotal = 50000;
      const suggestedTipAmount = (baseTotal * tipPercent) / 100;
      return {
        isLoading: false,
        isError: false,
        data: {
          isFiscalDocument: false,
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
          voluntaryTipNoticeEs:
            'PROPINA VOLUNTARIA (Ley 1935 de 2018): Usted puede aceptarla, modificarla o rechazarla.',
          voluntaryTipNoticeEn:
            'VOLUNTARY TIP (Law 1935 of 2018): You may accept, adjust, or decline it.',
          escposDocument: { lines: [] },
        },
      };
    });
  });

  it('renders non-fiscal precheck with Law 1935/2018 notice, editable tip presets, and print trigger', () => {
    render(<RestaurantPrecheckModal tableId="t-1" tableName="Mesa 1" onClose={vi.fn()} />);

    expect(screen.getByTestId('precheck-modal')).toHaveTextContent('No es factura de venta');
    expect(screen.getByTestId('precheck-legal-notice')).toHaveTextContent('Ley 1935 de 2018');
    expect(screen.getByTestId('precheck-tip-input')).toHaveValue(10);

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

  it('muestra el ahorro informativo por promociones por artículo y en el resumen e impresión sin restarlo dos veces', async () => {
    await i18n.changeLanguage('es');
    h.getPrecheck.mockReturnValue({
      isLoading: false,
      isError: false,
      data: {
        isFiscalDocument: false,
        tenantName: 'Restaurante Demo',
        siteName: 'Sede Norte',
        tableId: 't-1',
        tableName: 'Mesa 4',
        checkId: 'c-1',
        checkLabel: null,
        saleNumbers: ['POS-021'],
        waiterName: 'Mesero',
        currencyCode: 'COP',
        generatedAt: '2026-11-26T20:00:00.000Z',
        items: [
          {
            saleItemId: 'si-1',
            productName: 'Cerveza Artesanal',
            quantity: 1,
            unitPrice: 8000,
            total: 4000,
            promotionDiscountAmount: 4000,
            promotions: [{ promotionId: 'promo-1', name: 'Cerveza 2x1', discountAmount: 4000 }],
            seatNumber: 1,
            modifiers: [],
            notes: null,
          },
          {
            saleItemId: 'si-2',
            productName: 'Cerveza Artesanal',
            quantity: 1,
            unitPrice: 8000,
            total: 4000,
            promotionDiscountAmount: 4000,
            promotions: [{ promotionId: 'promo-1', name: 'Cerveza 2x1', discountAmount: 4000 }],
            seatNumber: 1,
            modifiers: [],
            notes: null,
          },
        ],
        subtotal: 8000,
        taxAmount: 0,
        promotionDiscountAmount: 8000,
        discountAmount: 0,
        serviceChargeAmount: 0,
        baseTotal: 8000,
        tipPercent: 10,
        suggestedTipAmount: 800,
        totalWithTip: 8800,
        voluntaryTipNoticeEs: 'PROPINA VOLUNTARIA (Ley 1935 de 2018)',
        voluntaryTipNoticeEn: 'VOLUNTARY TIP (Law 1935 of 2018)',
        escposDocument: { lines: [] },
      },
    });

    render(<RestaurantPrecheckModal tableId="t-1" tableName="Mesa 4" onClose={vi.fn()} />);

    expect(screen.getByTestId('precheck-items')).toHaveTextContent('Promo: Cerveza 2x1');
    expect(screen.getByTestId('precheck-promotion-savings')).toHaveTextContent(
      'Ahorro por promociones (ya incluido)'
    );
    expect(screen.getByTestId('precheck-base-total')).toHaveTextContent(/8[.,]?000/);
    expect(screen.getByTestId('precheck-tip-amount')).toHaveTextContent(/800/);

    const currentData = h.getPrecheck.mock.results[0]!.value.data;
    await h.printOptions.onSuccess?.({
      precheck: currentData,
      printedVia: 'browser',
      outboxId: null,
    });
    const [opts] = h.printHtmlDocument.mock.calls[0] as [
      { buildHtml: (o: { autoPrint: boolean }) => string },
    ];
    const html = opts.buildHtml({ autoPrint: false });
    expect(html).toContain('Promo: Cerveza 2x1');
    expect(html).toContain('Ahorro por promociones (ya incluido)');
  });

  it('usa promotionId como clave React cuando dos promociones combinables tienen el mismo nombre', async () => {
    await i18n.changeLanguage('es');
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      h.getPrecheck.mockReturnValue({
        isLoading: false,
        isError: false,
        data: {
          isFiscalDocument: false,
          tenantName: 'Restaurante Demo',
          siteName: 'Sede Norte',
          tableId: 't-1',
          tableName: 'Mesa 5',
          checkId: 'c-1',
          checkLabel: null,
          saleNumbers: ['POS-022'],
          waiterName: 'Mesero',
          currencyCode: 'COP',
          generatedAt: '2026-11-26T20:00:00.000Z',
          items: [
            {
              saleItemId: 'si-1',
              productName: 'Bandeja',
              quantity: 1,
              unitPrice: 10000,
              total: 8550,
              promotionDiscountAmount: 1450,
              promotions: [
                { promotionId: 'promo-a', name: 'Descuento Especial', discountAmount: 1000 },
                { promotionId: 'promo-b', name: 'Descuento Especial', discountAmount: 450 },
              ],
              seatNumber: 1,
              modifiers: [],
              notes: null,
            },
          ],
          subtotal: 8550,
          taxAmount: 0,
          promotionDiscountAmount: 1450,
          discountAmount: 0,
          serviceChargeAmount: 0,
          baseTotal: 8550,
          tipPercent: 10,
          suggestedTipAmount: 855,
          totalWithTip: 9405,
          voluntaryTipNoticeEs: 'PROPINA VOLUNTARIA (Ley 1935 de 2018)',
          voluntaryTipNoticeEn: 'VOLUNTARY TIP (Law 1935 of 2018)',
          escposDocument: { lines: [] },
        },
      });

      render(<RestaurantPrecheckModal tableId="t-1" tableName="Mesa 5" onClose={vi.fn()} />);

      const promoRows = screen.getAllByText(/Promo: Descuento Especial/);
      expect(promoRows).toHaveLength(2);
      const duplicateKeyCalls = errorSpy.mock.calls.filter(args =>
        args.some(arg => typeof arg === 'string' && arg.includes('same key'))
      );
      expect(duplicateKeyCalls).toHaveLength(0);
    } finally {
      errorSpy.mockRestore();
    }
  });
});
