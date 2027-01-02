import { afterEach, describe, expect, it, vi } from 'vitest';
import { splitLineTax } from '@puntovivo/shared/tax-split';
import i18next from '@/i18n';
import { setActiveTenantLocale } from '@/lib/utils';
import type { QuotationDetail } from '@/types';
import {
  buildQuotationReceiptHtml,
  printQuotationReceipt,
  QuotationPrintError,
} from './quotationPrinter';

function parseDocument(html: string): Document {
  return new DOMParser().parseFromString(html, 'text/html');
}

function readCells(parsed: Document, selector: string): string[] {
  return Array.from(parsed.querySelectorAll(selector), cell => (cell.textContent ?? '').trim());
}

function parseLocaleMoney(formatted: string, decimalSeparator: '.' | ','): number {
  const cleaned = formatted.replace(/[^\d.,-]/g, '');
  const normalized =
    decimalSeparator === ','
      ? cleaned.replaceAll('.', '').replace(',', '.')
      : cleaned.replaceAll(',', '');
  return Number.parseFloat(normalized);
}

function readSummaryRows(
  parsed: Document
): Array<{ label: string; value: string; isTotal: boolean }> {
  return Array.from(parsed.querySelectorAll('section.summary .summary-row'), row => {
    const spans = row.querySelectorAll('span');
    return {
      label: (spans[0]?.textContent ?? '').trim(),
      value: (spans[1]?.textContent ?? '').trim(),
      isTotal: row.classList.contains('total-row'),
    };
  });
}

function buildSplitQuotation(
  options: {
    priceIncludesTax?: boolean;
    quantity?: number;
    unitPrice?: number;
    discount?: number;
    taxRate?: number;
    overrides?: Partial<QuotationDetail>;
  } = {}
): QuotationDetail {
  const {
    priceIncludesTax = true,
    quantity = 2,
    unitPrice = 50_000,
    discount = 10,
    taxRate = 19,
    overrides = {},
  } = options;
  const split = splitLineTax({
    unitPrice,
    quantity,
    discountPercent: discount,
    taxRate,
    priceIncludesTax,
  });

  return {
    id: 'q-1',
    quotationNumber: 'COT-000042',
    status: 'sent',
    customerId: 'c-1',
    customerName: 'Ana & Co',
    priceTier: 2,
    customerTaxId: null,
    customerEmail: null,
    customerPhone: null,
    customerCreditLimit: 2_000,
    siteId: 'site-1',
    siteName: 'Main <Site>',
    companyName: 'Ferretería <Andina> & Co',
    companyTaxId: '901.234.567-8',
    companyAddress: 'Cra 15 # 93-47, Bogotá',
    companyPhone: '+57 601 555 0199',
    companyEmail: 'ventas@andina.co',
    subtotal: split.lineBase,
    taxAmount: split.lineTax,
    discountAmount: split.discountAmount,
    total: split.lineTotal,
    validUntil: '2026-05-15T23:59:59.000Z',
    notes: 'NOTA INTERNA CONFIDENCIAL: margen mínimo 28%',
    createdAt: '2026-04-15T10:00:00.000Z',
    createdBy: 'user-1',
    createdByName: 'Administrator',
    statusChangedAt: '2026-04-15T10:05:00.000Z',
    statusChangedBy: 'user-1',
    statusChangedByName: 'Administrator',
    updatedAt: '2026-04-15T10:05:00.000Z',
    convertedSaleId: null,
    convertedSaleNumber: null,
    convertedAt: null,
    items: [
      {
        id: 'line-1',
        productId: 'product-1',
        productName: 'Coffee Beans',
        productSku: 'COF-001',
        unitId: 'unit-1',
        unitEquivalence: 1,
        unitName: 'Unit',
        unitAbbreviation: 'u',
        quantity,
        unitPrice,
        discount,
        taxRate,
        taxKind: 'iva',
        taxAmount: split.lineTax,
        taxComponents:
          taxRate > 0
            ? [
                {
                  componentKey: `iva:${taxRate}`,
                  vatRateId: 'iva-rate',
                  taxKind: 'iva',
                  taxRate,
                  taxableAmount: split.lineBase,
                  taxAmount: split.lineTax,
                  position: 0,
                },
              ]
            : [],
        total: split.lineTotal,
        availableStock: 50,
        tracksStock: true,
        tracksSerials: false,
        sellByFraction: false,
        fractionStep: null,
        fractionMinimum: null,
      },
    ],
    ...overrides,
  };
}

describe('quotationPrinter', () => {
  afterEach(async () => {
    vi.restoreAllMocks();
    delete window.electron;
    setActiveTenantLocale(null);
    await i18next.changeLanguage('en');
  });

  it('oculta notas internas y tarifa, escapa la identidad del negocio y nunca muestra Puntovivo', async () => {
    const html = await buildQuotationReceiptHtml(buildSplitQuotation());

    expect(html).toContain('COT-000042');
    expect(html).toContain('Ferretería &lt;Andina&gt; &amp; Co');
    expect(html).toContain('Tax ID 901.234.567-8');
    expect(html).toContain('Cra 15 # 93-47, Bogotá');
    expect(html).toContain('+57 601 555 0199');
    expect(html).toContain('ventas@andina.co');
    expect(html).toContain('Ana &amp; Co');
    expect(html).toContain('Main &lt;Site&gt;');
    expect(html).not.toContain('Puntovivo');
    expect(html).not.toContain('NOTA INTERNA');
    expect(html).not.toContain('CONFIDENCIAL');
    expect(html).not.toContain('Price tier');
    expect(html).not.toContain('Tier 2');
    expect(html).not.toContain('Tarifa 2');
  });

  it('usa el nombre de la sede cuando la empresa está vacía sin recurrir a Puntovivo', async () => {
    const html = await buildQuotationReceiptHtml(
      buildSplitQuotation({
        overrides: {
          companyName: '   ',
          companyTaxId: '   ',
          companyAddress: null,
          companyPhone: null,
          companyEmail: null,
        },
      })
    );

    expect(html).toContain('<div class="brand">Main &lt;Site&gt;</div>');
    expect(html).not.toContain('Puntovivo');
    expect(html).not.toContain('Tax ID');
  });

  it('mantiene suma exacta en los totales para precio con IVA incluido y sin IVA incluido con descuento por línea', async () => {
    for (const priceIncludesTax of [true, false]) {
      const quote = buildSplitQuotation({
        priceIncludesTax,
        quantity: 2,
        unitPrice: 50_000,
        discount: 10,
        taxRate: 19,
      });
      const html = await buildQuotationReceiptHtml(quote);
      const parsed = parseDocument(html);
      const rows = readSummaryRows(parsed);
      const totalRow = rows.find(row => row.isTotal);
      const componentRows = rows.filter(row => !row.isTotal);

      expect(rows.some(row => /discount|descuento/i.test(row.label))).toBe(false);
      expect(readCells(parsed, 'thead th.item-discount')).toEqual(['Disc.']);
      expect(readCells(parsed, 'tbody td.item-discount')).toEqual(['10%']);
      expect(html).toContain('max-width: 560px');

      const sum = componentRows.reduce((acc, row) => acc + parseLocaleMoney(row.value, '.'), 0);
      const printedTotal = parseLocaleMoney(totalRow!.value, '.');
      expect(Math.round(sum * 100)).toBe(Math.round(printedTotal * 100));
      expect(Math.round(printedTotal * 100)).toBe(Math.round(quote.total * 100));
    }
  });

  it('muestra 2 decimales en COP cuando el subtotal o impuesto tiene centavos y 0 decimales cuando todos son enteros', async () => {
    await i18next.changeLanguage('es');
    setActiveTenantLocale({
      locale: 'es-CO',
      currency: 'COP',
      displayDecimals: 0,
      timezone: 'America/Bogota',
      dateFormatShort: 'dd/MM/yyyy',
    });

    const fractionalQuote = buildSplitQuotation({
      priceIncludesTax: true,
      quantity: 1,
      unitPrice: 10_068,
      discount: 0,
      taxRate: 19,
    });
    const fractionalHtml = await buildQuotationReceiptHtml(fractionalQuote);
    const fractionalRows = readSummaryRows(parseDocument(fractionalHtml));
    const fractionalSum = fractionalRows
      .filter(row => !row.isTotal)
      .reduce((acc, row) => acc + parseLocaleMoney(row.value, ','), 0);
    const fractionalTotal = parseLocaleMoney(fractionalRows.find(row => row.isTotal)!.value, ',');
    expect(fractionalRows.every(row => /,\d{2}$/.test(row.value))).toBe(true);
    expect(Math.round(fractionalSum * 100)).toBe(Math.round(fractionalTotal * 100));
    expect(fractionalTotal).toBe(10_068);

    const wholeQuote = buildSplitQuotation({
      priceIncludesTax: false,
      quantity: 2,
      unitPrice: 50_000,
      discount: 10,
      taxRate: 19,
    });
    const wholeHtml = await buildQuotationReceiptHtml(wholeQuote);
    const wholeRows = readSummaryRows(parseDocument(wholeHtml));
    expect(wholeRows.every(row => !row.value.includes(','))).toBe(true);
    const wholeSum = wholeRows
      .filter(row => !row.isTotal)
      .reduce((acc, row) => acc + parseLocaleMoney(row.value, ','), 0);
    const wholeTotal = parseLocaleMoney(wholeRows.find(row => row.isTotal)!.value, ',');
    expect(wholeSum).toBe(wholeTotal);
    expect(wholeTotal).toBe(107_100);
  });

  it('mantiene coherencia entre totales de línea y total general en COP cuando las líneas tienen centavos', async () => {
    await i18next.changeLanguage('es');
    setActiveTenantLocale({
      locale: 'es-CO',
      currency: 'COP',
      displayDecimals: 0,
      timezone: 'America/Bogota',
      dateFormatShort: 'dd/MM/yyyy',
    });

    const base = buildSplitQuotation({
      priceIncludesTax: false,
      quantity: 1,
      unitPrice: 1_130.5,
      discount: 0,
      taxRate: 0,
    });
    const twoLineQuote: QuotationDetail = {
      ...base,
      subtotal: 2_261,
      taxAmount: 0,
      total: 2_261,
      items: [
        base.items[0]!,
        {
          ...base.items[0]!,
          id: 'line-2',
          productName: 'Tea Leaves',
        },
      ],
    };

    const html = await buildQuotationReceiptHtml(twoLineQuote);
    const parsed = parseDocument(html);
    const lineTotals = readCells(parsed, 'tbody td.item-total');
    const summaryRows = readSummaryRows(parsed);
    const totalRow = summaryRows.find(row => row.isTotal)!;

    expect(lineTotals.every(cell => /,\d{2}$/.test(cell))).toBe(true);
    expect(/,\d{2}$/.test(totalRow.value)).toBe(true);
    const sumOfLines = lineTotals.reduce((acc, cell) => acc + parseLocaleMoney(cell, ','), 0);
    expect(Math.round(sumOfLines * 100)).toBe(
      Math.round(parseLocaleMoney(totalRow.value, ',') * 100)
    );
  });

  it('omite la columna de descuento cuando ninguna línea tiene descuento', async () => {
    const html = await buildQuotationReceiptHtml(buildSplitQuotation({ discount: 0 }));
    const parsed = parseDocument(html);

    expect(parsed.querySelector('th.item-discount')).toBeNull();
    expect(parsed.querySelector('td.item-discount')).toBeNull();
    expect(html).toContain('max-width: 480px');
  });

  it('muestra filas de IVA e INC en orden determinista y cae a fila única cuando hay desfase de 1 centavo', async () => {
    const base = buildSplitQuotation({ discount: 0 });
    const mixedHtml = await buildQuotationReceiptHtml({
      ...base,
      subtotal: 100,
      taxAmount: 27,
      total: 127,
      items: [
        {
          ...base.items[0]!,
          taxRate: 27,
          taxAmount: 27,
          total: 127,
          taxComponents: [
            {
              componentKey: 'inc:8',
              vatRateId: 'inc-rate',
              taxKind: 'inc',
              taxRate: 8,
              taxableAmount: 100,
              taxAmount: 8,
              position: 1,
            },
            {
              componentKey: 'iva:19',
              vatRateId: 'iva-rate',
              taxKind: 'iva',
              taxRate: 19,
              taxableAmount: 100,
              taxAmount: 19,
              position: 0,
            },
          ],
        },
      ],
    });
    const mixedParsed = parseDocument(mixedHtml);
    expect(mixedHtml).toContain('IVA 19% + INC 8%');
    expect(readSummaryRows(mixedParsed).map(row => row.label)).toEqual([
      'Subtotal',
      'IVA',
      'INC',
      'Total',
    ]);

    const legacyFallbackHtml = await buildQuotationReceiptHtml({
      ...base,
      subtotal: 100,
      taxAmount: 8,
      total: 108,
      items: [
        {
          ...base.items[0]!,
          taxKind: 'inc',
          taxRate: 8,
          taxAmount: 8,
          taxComponents: [],
          total: 108,
        },
      ],
    });
    expect(readSummaryRows(parseDocument(legacyFallbackHtml)).map(row => row.label)).toEqual([
      'Subtotal',
      'INC',
      'Total',
    ]);

    const mismatchHtml = await buildQuotationReceiptHtml({
      ...base,
      subtotal: 100,
      taxAmount: 27.01,
      total: 127.01,
      items: [
        {
          ...base.items[0]!,
          taxRate: 27,
          taxAmount: 27,
          total: 127,
          taxComponents: [
            {
              componentKey: 'iva:19',
              vatRateId: 'iva-rate',
              taxKind: 'iva',
              taxRate: 19,
              taxableAmount: 100,
              taxAmount: 19,
              position: 0,
            },
            {
              componentKey: 'inc:8',
              vatRateId: 'inc-rate',
              taxKind: 'inc',
              taxRate: 8,
              taxableAmount: 100,
              taxAmount: 8,
              position: 1,
            },
          ],
        },
      ],
    });
    expect(readSummaryRows(parseDocument(mismatchHtml)).map(row => row.label)).toEqual([
      'Subtotal',
      'Tax',
      'Total',
    ]);
  });

  it('localiza etiquetas, estado, idioma HTML y pie de página en español con registro usted', async () => {
    await i18next.changeLanguage('es');
    const html = await buildQuotationReceiptHtml(
      buildSplitQuotation({ overrides: { validUntil: null } })
    );

    expect(html).toContain('<html lang="es">');
    expect(html).toContain('Cotización COT-000042');
    expect(html).toContain('Datos de la cotización');
    expect(html).toContain('Identificación tributaria 901.234.567-8');
    expect(html).toContain('Enviada');
    expect(html).toContain('Por favor confirme la vigencia con el vendedor.');
    expect(html).toContain('Cotización informativa; no es un documento fiscal.');
  });

  it('distingue vigencia nula de vigencia ilegible sin desbordar fechas imposibles', async () => {
    const nullValidityHtml = await buildQuotationReceiptHtml(
      buildSplitQuotation({ overrides: { validUntil: null } })
    );
    expect(nullValidityHtml).toContain('Validity</span>\n                <span>—');
    expect(nullValidityHtml).toContain('Please confirm validity with the vendor.');
    expect(nullValidityHtml).not.toContain('Valid until ');

    const impossibleValidityHtml = await buildQuotationReceiptHtml(
      buildSplitQuotation({ overrides: { validUntil: '2026-02-30' } })
    );
    expect(impossibleValidityHtml).toContain('Validity date unavailable');
    expect(impossibleValidityHtml).toContain('Please confirm validity with the vendor.');
    expect(impossibleValidityHtml).not.toMatch(/Mar|03\/02\/2026|02\/03\/2026/);
  });

  it('muestra em-dash en impuesto por línea cuando la tasa es cero y Mostrador sin cliente', async () => {
    const html = await buildQuotationReceiptHtml(
      buildSplitQuotation({
        unitPrice: 0,
        discount: 0,
        taxRate: 0,
        overrides: { customerName: null },
      })
    );

    expect(html).toContain('<td class="item-tax">—</td>');
    expect(html).not.toContain('<td class="item-tax">0%</td>');
    expect(html).toContain('Walk-in');
  });

  it('incluye el script de autoimpresión solo cuando autoPrint es verdadero', async () => {
    const withAutoPrint = await buildQuotationReceiptHtml(buildSplitQuotation(), {
      autoPrint: true,
    });
    const withoutAutoPrint = await buildQuotationReceiptHtml(buildSplitQuotation(), {
      autoPrint: false,
    });

    expect(withAutoPrint).toContain('window.print()');
    expect(withoutAutoPrint).not.toContain('window.print()');
  });

  it('abre window.open de forma síncrona con ancho 700 cuando el namespace está cargado y carga namespaces en frío cuando no', async () => {
    const openSpy = vi.spyOn(window, 'open').mockReturnValue({
      opener: null,
      location: { replace: vi.fn() },
      close: vi.fn(),
    } as unknown as Window);
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:quotation');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

    const syncPromise = printQuotationReceipt(buildSplitQuotation());
    expect(openSpy).toHaveBeenCalledTimes(1);
    expect(openSpy.mock.calls[0]?.[2]).toContain('width=700');
    await syncPromise;

    openSpy.mockClear();
    vi.spyOn(i18next, 'hasLoadedNamespace').mockReturnValue(false);
    const loadSpy = vi.spyOn(i18next, 'loadNamespaces').mockResolvedValue(undefined);
    const coldPromise = printQuotationReceipt(buildSplitQuotation());
    expect(openSpy).toHaveBeenCalledTimes(1);
    await coldPromise;
    expect(loadSpy).toHaveBeenCalledWith(['quotations', 'common']);
    expect(openSpy).toHaveBeenCalledTimes(1);
  });

  it('maneja ventana bloqueada, error de escritorio y cancelación silenciosa del diálogo nativo', async () => {
    vi.spyOn(window, 'open').mockReturnValue(null);
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:quotation');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

    await expect(printQuotationReceipt(buildSplitQuotation())).rejects.toMatchObject({
      name: 'QuotationPrintError',
      code: 'popupBlocked',
    } satisfies Partial<QuotationPrintError>);

    window.electron = {
      printReceipt: vi.fn(async () => ({
        success: false,
        error: 'printer offline',
      })),
    } as unknown as typeof window.electron;

    await expect(printQuotationReceipt(buildSplitQuotation())).rejects.toMatchObject({
      name: 'QuotationPrintError',
      code: 'desktopBridgeFailed',
    } satisfies Partial<QuotationPrintError>);

    window.electron = {
      printReceipt: vi.fn(async () => ({
        success: false,
        errorCode: 'PRINT_CANCELLED',
      })),
    } as unknown as typeof window.electron;

    await expect(printQuotationReceipt(buildSplitQuotation())).resolves.toBeUndefined();
  });
});
