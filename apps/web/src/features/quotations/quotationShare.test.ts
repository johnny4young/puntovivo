import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { setActiveTenantLocale } from '@/lib/utils';
import {
  buildQuotationShareText,
  buildQuotationWhatsAppUrl,
  formatQuotationValidity,
  MAX_QUOTATION_WHATSAPP_ENCODED_CHARS,
  type QuotationShareLabels,
  type ShareableQuotation,
} from './quotationShare';

const ES_LABELS: QuotationShareLabels = {
  header: 'Cotización',
  customer: 'Cliente',
  unnamedItem: 'Producto',
  subtotal: 'Subtotal',
  discount: 'Descuento',
  tax: 'Impuestos',
  total: 'Total',
  validity: 'Válida hasta',
  openValidity: 'Sin fecha límite definida',
  disclaimer: 'Cotización informativa sujeta a vigencia; no constituye factura.',
  formatMoreLines: count => `… (+${count} líneas más)`,
};

function makeQuotation(overrides: Partial<ShareableQuotation> = {}): ShareableQuotation {
  return {
    quotationNumber: 'COT-000105',
    siteName: 'Sede Principal',
    customerName: 'Ferretería El Sol',
    subtotal: 100_000,
    discountAmount: 5_000,
    taxAmount: 18_050,
    total: 113_050,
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
        quantity: 2,
        unitPrice: 50_000,
        discount: 5,
        taxRate: 19,
        taxKind: 'iva',
        taxAmount: 18_050,
        total: 113_050,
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

  afterEach(() => {
    setActiveTenantLocale(null);
  });

  it('formats commercial lines, totals, validity, and non-fiscal disclaimer without leaking internal or stock data', () => {
    const quotationWithInternalFields = {
      ...makeQuotation(),
      notes: 'NOTA INTERNA CONFIDENCIAL: margen mínimo 28%',
      customerCreditLimit: 5_000_000,
      customerTaxId: '900555111-2',
    };
    const text = buildQuotationShareText(quotationWithInternalFields, ES_LABELS);

    expect(text).toContain('Cotización COT-000105 · Sede Principal');
    expect(text).toContain('Cliente: Ferretería El Sol');
    expect(text).toContain('Taladro percutor 1/2" 🔧 × 2 UND');
    expect(text).toContain('-5%');
    expect(text).toContain('Subtotal:');
    expect(text).toContain('Descuento: -');
    expect(text).toContain('Impuestos:');
    expect(text).toContain('Total:');
    expect(text).toContain('Válida hasta:');
    expect(text).toContain('Cotización informativa sujeta a vigencia; no constituye factura.');

    expect(text).not.toContain('CONFIDENCIAL');
    expect(text).not.toContain('margen');
    expect(text).not.toContain('5,000,000');
    expect(text).not.toContain('5.000.000');
    expect(text).not.toContain('900555111');
    expect(text).toContain('2026');
    expect(text).toContain('15');
    expect(text).not.toContain('37');
    expect(text).not.toContain('prod-1');
  });

  it('truncates oversized line lists safely for wa.me URLs without splitting UTF-16 surrogates', () => {
    const manyItems = Array.from({ length: 60 }, (_, index) => ({
      ...makeQuotation().items[0]!,
      id: `item-${index + 1}`,
      productName: `Producto industrial pesado con emoji 🧪🛠️ lote #${index + 1}`,
    }));
    const url = buildQuotationWhatsAppUrl(makeQuotation({ items: manyItems }), ES_LABELS, 900);
    expect(url.startsWith('https://wa.me/?text=')).toBe(true);
    const encoded = url.slice('https://wa.me/?text='.length);
    expect(encoded.length).toBeLessThanOrEqual(900);
    const decoded = decodeURIComponent(encoded);
    expect(decoded).toContain('Cotización COT-000105');
    expect(decoded).toContain('líneas más');
    expect(decoded).toContain('Total:');
  });

  it('keeps default wa.me URLs strictly within Windows shell.openExternal 2,081-character ceiling', () => {
    expect('https://wa.me/?text='.length + MAX_QUOTATION_WHATSAPP_ENCODED_CHARS).toBeLessThanOrEqual(
      2_081
    );
    const manyItems = Array.from({ length: 45 }, (_, index) => ({
      ...makeQuotation().items[0]!,
      id: `item-${index + 1}`,
      productName: `Tubería galvanizada pesada × tramo #${index + 1}`,
    }));
    const url = buildQuotationWhatsAppUrl(makeQuotation({ items: manyItems }), ES_LABELS);
    expect(url.length).toBeLessThanOrEqual(2_081);
  });

  it('formats calendar-day and zoned validity dates in America/Bogota and falls back cleanly on invalid or impossible dates', () => {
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
      ES_LABELS
    );
    expect(impossibleText).toContain(`Válida hasta: ${ES_LABELS.openValidity}`);

    const malformedText = buildQuotationShareText(
      makeQuotation({ validUntil: 'invalid' }),
      ES_LABELS
    );
    expect(malformedText).toContain(`Válida hasta: ${ES_LABELS.openValidity}`);
  });
});
