import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { splitLineTax } from '@puntovivo/shared/tax-split';
import i18n from '@/i18n';
import { setActiveTenantLocale } from '@/lib/utils';
import {
  buildQuotationShareText,
  buildQuotationWhatsAppUrl,
  formatQuotationValidity,
  isQuotationExpired,
  isQuotationShareable,
  MAX_QUOTATION_WHATSAPP_ENCODED_CHARS,
  resolveQuotationValidity,
  type QuotationShareLabels,
  type ShareableQuotation,
} from './quotationShare';

const ES_LABELS: QuotationShareLabels = {
  header: 'Cotización',
  customer: 'Cliente',
  unnamedItem: 'Producto',
  subtotal: 'Subtotal',
  tax: 'Impuestos',
  total: 'Total',
  validity: 'Válida hasta',
  openValidity: 'Sin fecha límite definida',
  unreadableValidity: 'Fecha de vigencia no disponible',
  expired: 'Esta cotización está vencida.',
  disclaimer: 'Cotización informativa sujeta a vigencia; no constituye factura.',
  formatMoreLines: count => `… (+${count} líneas más)`,
};

const CONTEXT = { timeZone: 'America/Bogota', now: new Date('2026-12-10T15:00:00.000Z') };

function parseLocaleMoney(formatted: string, decimalSeparator: '.' | ','): number {
  const cleaned = formatted.replace(/[^\d.,-]/g, '');
  const normalized =
    decimalSeparator === ','
      ? cleaned.replaceAll('.', '').replace(',', '.')
      : cleaned.replaceAll(',', '');
  return Number.parseFloat(normalized);
}

function makeQuotation(
  overrides: Partial<ShareableQuotation> = {},
  pricing: {
    priceIncludesTax?: boolean;
    quantity?: number;
    unitPrice?: number;
    discount?: number;
    taxRate?: number;
  } = {}
): ShareableQuotation {
  const {
    priceIncludesTax = true,
    quantity = 2,
    unitPrice = 50_000,
    discount = 10,
    taxRate = 19,
  } = pricing;
  const split = splitLineTax({
    unitPrice,
    quantity,
    discountPercent: discount,
    taxRate,
    priceIncludesTax,
  });

  return {
    quotationNumber: 'COT-000105',
    status: 'sent',
    companyName: 'Ferretería Andina S.A.S.',
    siteName: 'Sede Principal',
    customerName: 'Ferretería El Sol',
    subtotal: split.lineBase,
    discountAmount: split.discountAmount,
    taxAmount: split.lineTax,
    total: split.lineTotal,
    validUntil: '2026-12-15',
    items: [
      {
        id: 'item-1',
        productId: 'prod-1',
        productName: 'Taladro percutor 1/2" 🔧',
        productSku: 'TAL-500',
        unitId: 'u-1',
        unitEquivalence: 1,
        unitName: 'Unidad',
        unitAbbreviation: 'UND',
        quantity,
        unitPrice,
        discount,
        taxRate,
        taxKind: 'iva',
        taxAmount: split.lineTax,
        total: split.lineTotal,
        availableStock: 37,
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

describe('quotationShare', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('es');
  });

  afterEach(async () => {
    setActiveTenantLocale(null);
    await i18n.changeLanguage('en');
  });

  it('muestra empresa, líneas con descuento y totales aditivos sin duplicar descuento ni filtrar datos internos', () => {
    const quotationWithInternalFields = {
      ...makeQuotation(),
      notes: 'NOTA INTERNA CONFIDENCIAL: margen mínimo 28%',
      priceTier: 2,
      customerCreditLimit: 5_000_000,
      customerTaxId: '900555111-2',
    };
    const text = buildQuotationShareText(quotationWithInternalFields, ES_LABELS, CONTEXT);

    expect(text).toContain('Cotización COT-000105 · Ferretería Andina S.A.S. · Sede Principal');
    expect(text).toContain('Cliente: Ferretería El Sol');
    expect(text).toContain('Taladro percutor 1/2" 🔧 × 2 UND');
    expect(text).toContain('-10%');
    expect(text).toContain('Subtotal:');
    expect(text).not.toContain('Descuento: -');
    expect(text).not.toContain('Discount: -');
    expect(text).toContain('Impuestos:');
    expect(text).toContain('Total:');
    expect(text).toContain('Válida hasta:');
    expect(text).toContain('Cotización informativa sujeta a vigencia; no constituye factura.');

    expect(text).not.toContain('CONFIDENCIAL');
    expect(text).not.toContain('margen');
    expect(text).not.toContain('Tarifa 2');
    expect(text).not.toContain('5,000,000');
    expect(text).not.toContain('5.000.000');
    expect(text).not.toContain('900555111');
    expect(text).not.toContain('37');
    expect(text).not.toContain('prod-1');
  });

  it('deduplica empresa y sede cuando coinciden ignorando espacios y mayúsculas', () => {
    const text = buildQuotationShareText(
      makeQuotation({ companyName: '  sede principal ', siteName: 'Sede Principal' }),
      ES_LABELS,
      CONTEXT
    );
    const firstLine = text.split('\n')[0];
    expect(firstLine).toBe('Cotización COT-000105 · sede principal');
  });

  it('mantiene Subtotal + Impuestos === Total en ambos modos de impuesto y en COP con centavos', () => {
    setActiveTenantLocale({
      locale: 'es-CO',
      currency: 'COP',
      displayDecimals: 0,
      timezone: 'America/Bogota',
      dateFormatShort: 'dd/MM/yyyy',
    });

    for (const [label, pricing] of [
      [
        'inclusive',
        { priceIncludesTax: true, quantity: 2, unitPrice: 50_000, discount: 10, taxRate: 19 },
      ],
      [
        'exclusive',
        { priceIncludesTax: false, quantity: 2, unitPrice: 50_000, discount: 10, taxRate: 19 },
      ],
      [
        'cop-rounding',
        { priceIncludesTax: true, quantity: 1, unitPrice: 10_068, discount: 0, taxRate: 19 },
      ],
    ] as const) {
      const quote = makeQuotation({}, pricing);
      const text = buildQuotationShareText(quote, ES_LABELS, CONTEXT);
      const subtotalLine = text.split('\n').find(line => line.startsWith('Subtotal: '))!;
      const taxLine = text.split('\n').find(line => line.startsWith('Impuestos: '))!;
      const totalLine = text.split('\n').find(line => line.startsWith('Total: '))!;

      const subtotalVal = parseLocaleMoney(subtotalLine.slice('Subtotal: '.length), ',');
      const taxVal = parseLocaleMoney(taxLine.slice('Impuestos: '.length), ',');
      const totalVal = parseLocaleMoney(totalLine.slice('Total: '.length), ',');

      expect(Math.round((subtotalVal + taxVal) * 100), label).toBe(Math.round(totalVal * 100));
      expect(Math.round(totalVal * 100), label).toBe(Math.round(quote.total * 100));
    }
  });

  it('mantiene coherencia entre líneas con centavos y Total en COP incluso cuando el impuesto es cero', () => {
    setActiveTenantLocale({
      locale: 'es-CO',
      currency: 'COP',
      displayDecimals: 0,
      timezone: 'America/Bogota',
      dateFormatShort: 'dd/MM/yyyy',
    });

    const base = makeQuotation({}, { quantity: 1, unitPrice: 1_130.5, discount: 0, taxRate: 0 });
    const quote: ShareableQuotation = {
      ...base,
      subtotal: 2_261,
      taxAmount: 0,
      total: 2_261,
      items: [
        base.items[0]!,
        {
          ...base.items[0]!,
          id: 'item-2',
          productName: 'Broca 1/2"',
        },
      ],
    };

    const text = buildQuotationShareText(quote, ES_LABELS, CONTEXT);
    const itemTotals = text
      .split('\n')
      .filter(line => line.startsWith('• '))
      .map(line => line.split(' — ')[1]!);
    const totalValue = text
      .split('\n')
      .find(line => line.startsWith('Total: '))!
      .slice('Total: '.length);

    expect(itemTotals.every(amount => /,\d{2}$/.test(amount))).toBe(true);
    expect(/,\d{2}$/.test(totalValue)).toBe(true);
    const sumOfLines = itemTotals.reduce((acc, amount) => acc + parseLocaleMoney(amount, ','), 0);
    expect(Math.round(sumOfLines * 100)).toBe(Math.round(parseLocaleMoney(totalValue, ',') * 100));
  });

  it('omite Subtotal e Impuestos redundantes cuando el impuesto es cero pero conserva el descuento en la línea', () => {
    const text = buildQuotationShareText(
      makeQuotation({}, { taxRate: 0, discount: 10 }),
      ES_LABELS,
      CONTEXT
    );
    expect(text).toContain('-10%');
    expect(text).not.toContain('Subtotal:');
    expect(text).not.toContain('Impuestos:');
    expect(text).toContain('Total:');
  });

  it('trunca listas largas y nombres de empresa patológicos dentro del límite de 2,081 caracteres de wa.me', () => {
    expect(
      'https://wa.me/?text='.length + MAX_QUOTATION_WHATSAPP_ENCODED_CHARS
    ).toBeLessThanOrEqual(2_081);

    const manyItems = Array.from({ length: 60 }, (_, index) => ({
      ...makeQuotation().items[0]!,
      id: `item-${index + 1}`,
      productName: `Producto industrial pesado con emoji 🧪🛠️ lote #${index + 1}`,
    }));
    const url = buildQuotationWhatsAppUrl(
      makeQuotation({ items: manyItems }),
      ES_LABELS,
      CONTEXT,
      900
    );
    expect(url.startsWith('https://wa.me/?text=')).toBe(true);
    const encoded = url.slice('https://wa.me/?text='.length);
    expect(encoded.length).toBeLessThanOrEqual(900);
    const decoded = decodeURIComponent(encoded);
    expect(decoded).toContain('Cotización COT-000105');
    expect(decoded).toContain('líneas más');
    expect(decoded).toContain('Total:');

    const longCompanyUrl = buildQuotationWhatsAppUrl(
      makeQuotation({ companyName: 'Empresa '.repeat(400) }),
      ES_LABELS,
      CONTEXT
    );
    expect(longCompanyUrl.length).toBeLessThanOrEqual(2_081);
    const decodedLong = decodeURIComponent(longCompanyUrl.slice('https://wa.me/?text='.length));
    expect(decodedLong).toContain('Total:');
  });

  it('formatea fechas de vigencia en America/Bogota y maneja fechas imposibles o inválidas', () => {
    setActiveTenantLocale({
      locale: 'es-CO',
      currency: 'COP',
      displayDecimals: 0,
      timezone: 'America/Bogota',
      dateFormatShort: 'dd/MM/yyyy',
    });

    expect(formatQuotationValidity('2026-12-15')).toBe('15/12/2026');
    expect(formatQuotationValidity('2026-12-15T00:00:00.000Z')).toBe('15/12/2026');
    expect(formatQuotationValidity('2026-12-15T23:59:59.000Z')).toBe('15/12/2026');
    expect(formatQuotationValidity('2026-12-16T04:59:59.000Z')).toBe('15/12/2026');

    expect(formatQuotationValidity('2026-02-30')).toBe('');
    expect(formatQuotationValidity('2026-02-30T23:59:59.000Z')).toBe('');
    expect(formatQuotationValidity('invalid')).toBe('');

    const impossibleText = buildQuotationShareText(
      makeQuotation({ validUntil: '2026-02-30' }),
      ES_LABELS,
      CONTEXT
    );
    expect(impossibleText).toContain(`Válida hasta: ${ES_LABELS.unreadableValidity}`);
    expect(impossibleText).not.toContain(ES_LABELS.openValidity);
    expect(impossibleText).not.toContain(ES_LABELS.expired);

    const openText = buildQuotationShareText(
      makeQuotation({ validUntil: null }),
      ES_LABELS,
      CONTEXT
    );
    expect(openText).toContain(`Válida hasta: ${ES_LABELS.openValidity}`);
  });

  it('clasifica la vigencia por día calendario y comparte todos los estados excepto rechazada y convertida', () => {
    expect(resolveQuotationValidity(null, CONTEXT).kind).toBe('none');
    expect(resolveQuotationValidity('  ', CONTEXT).kind).toBe('none');
    expect(resolveQuotationValidity('2026-02-30', CONTEXT).kind).toBe('unreadable');
    expect(resolveQuotationValidity('2026-12-09', CONTEXT).kind).toBe('past');
    expect(resolveQuotationValidity('2026-12-10', CONTEXT).kind).toBe('active');
    expect(resolveQuotationValidity('2026-12-10T04:59:59.000Z', CONTEXT).kind).toBe('past');

    expect(isQuotationShareable('draft')).toBe(true);
    expect(isQuotationShareable('sent')).toBe(true);
    expect(isQuotationShareable('accepted')).toBe(true);
    expect(isQuotationShareable('expired')).toBe(true);
    expect(isQuotationShareable('rejected')).toBe(false);
    expect(isQuotationShareable('converted')).toBe(false);

    expect(isQuotationExpired(makeQuotation({ status: 'expired' }), CONTEXT)).toBe(true);
    expect(isQuotationExpired(makeQuotation({ validUntil: '2026-12-09' }), CONTEXT)).toBe(true);
    expect(isQuotationExpired(makeQuotation({ validUntil: '2026-12-10' }), CONTEXT)).toBe(false);
  });

  it('conserva el aviso de vencimiento cuando recorta líneas para cumplir el límite de WhatsApp', () => {
    const manyItems = Array.from({ length: 60 }, (_, index) => ({
      ...makeQuotation().items[0]!,
      id: `item-${index + 1}`,
      productName: `Producto industrial pesado lote #${index + 1}`,
    }));
    const url = buildQuotationWhatsAppUrl(
      makeQuotation({ status: 'expired', items: manyItems }),
      ES_LABELS,
      CONTEXT,
      900
    );
    const decoded = decodeURIComponent(url.slice('https://wa.me/?text='.length));
    expect(decoded).toContain('líneas más');
    expect(decoded).toContain(ES_LABELS.expired);
  });
});
