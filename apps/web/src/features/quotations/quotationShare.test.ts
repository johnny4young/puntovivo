import { afterEach, beforeEach, describe, expect, it } from 'vitest';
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
  discount: 'Descuento',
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

function makeQuotation(overrides: Partial<ShareableQuotation> = {}): ShareableQuotation {
  return {
    quotationNumber: 'COT-000105',
    status: 'sent',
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
    const text = buildQuotationShareText(quotationWithInternalFields, ES_LABELS, CONTEXT);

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
  });

  it('keeps default wa.me URLs strictly within Windows shell.openExternal 2,081-character ceiling', () => {
    expect(
      'https://wa.me/?text='.length + MAX_QUOTATION_WHATSAPP_ENCODED_CHARS
    ).toBeLessThanOrEqual(2_081);
    const manyItems = Array.from({ length: 45 }, (_, index) => ({
      ...makeQuotation().items[0]!,
      id: `item-${index + 1}`,
      productName: `Tubería galvanizada pesada × tramo #${index + 1}`,
    }));
    const url = buildQuotationWhatsAppUrl(makeQuotation({ items: manyItems }), ES_LABELS, CONTEXT);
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
      ES_LABELS,
      CONTEXT
    );
    expect(impossibleText).toContain(`Válida hasta: ${ES_LABELS.unreadableValidity}`);
    expect(impossibleText).not.toContain(ES_LABELS.openValidity);
    expect(impossibleText).not.toContain(ES_LABELS.expired);

    const malformedText = buildQuotationShareText(
      makeQuotation({ validUntil: 'invalid' }),
      ES_LABELS,
      CONTEXT
    );
    expect(malformedText).toContain(`Válida hasta: ${ES_LABELS.unreadableValidity}`);
    expect(malformedText).not.toContain(ES_LABELS.openValidity);

    const openText = buildQuotationShareText(
      makeQuotation({ validUntil: null }),
      ES_LABELS,
      CONTEXT
    );
    expect(openText).toContain(`Válida hasta: ${ES_LABELS.openValidity}`);
  });

  it('classifies validity by calendar day in the business time zone', () => {
    expect(resolveQuotationValidity(null, CONTEXT).kind).toBe('none');
    expect(resolveQuotationValidity('  ', CONTEXT).kind).toBe('none');
    expect(resolveQuotationValidity('2026-02-30', CONTEXT).kind).toBe('unreadable');
    expect(resolveQuotationValidity('invalid', CONTEXT).kind).toBe('unreadable');
    expect(resolveQuotationValidity('2026-12-09', CONTEXT).kind).toBe('past');
    expect(resolveQuotationValidity('2026-12-10', CONTEXT).kind).toBe('active');
    expect(resolveQuotationValidity('2026-12-11T23:59:59.000Z', CONTEXT).kind).toBe('active');
    // 2026-12-10T04:59:59Z is still Dec 9 in Bogota (UTC-5), so it is already past on Dec 10.
    expect(resolveQuotationValidity('2026-12-10T04:59:59.000Z', CONTEXT).kind).toBe('past');
    expect(resolveQuotationValidity('2026-12-11T04:59:59.000Z', CONTEXT).kind).toBe('active');
  });

  it('shares every status except rejected and converted', () => {
    expect(isQuotationShareable('draft')).toBe(true);
    expect(isQuotationShareable('sent')).toBe(true);
    expect(isQuotationShareable('accepted')).toBe(true);
    expect(isQuotationShareable('expired')).toBe(true);
    expect(isQuotationShareable('rejected')).toBe(false);
    expect(isQuotationShareable('converted')).toBe(false);
  });

  it('states that the quotation is expired for the expired status or a past validity, and only then', () => {
    const expiredStatus = buildQuotationShareText(
      makeQuotation({ status: 'expired', validUntil: '2026-12-31' }),
      ES_LABELS,
      CONTEXT
    );
    expect(expiredStatus).toContain(ES_LABELS.expired);

    const pastValidity = buildQuotationShareText(
      makeQuotation({ status: 'sent', validUntil: '2026-12-01' }),
      ES_LABELS,
      CONTEXT
    );
    expect(pastValidity).toContain(ES_LABELS.expired);
    expect(pastValidity).toContain(`Válida hasta: ${formatQuotationValidity('2026-12-01')}`);

    for (const validUntil of ['2026-12-10', '2026-12-15', null, '2026-02-30']) {
      const active = buildQuotationShareText(makeQuotation({ validUntil }), ES_LABELS, CONTEXT);
      expect(active).not.toContain(ES_LABELS.expired);
    }
    expect(isQuotationExpired(makeQuotation({ status: 'expired' }), CONTEXT)).toBe(true);
    expect(isQuotationExpired(makeQuotation({ validUntil: '2026-12-09' }), CONTEXT)).toBe(true);
    expect(isQuotationExpired(makeQuotation({ validUntil: '2026-12-10' }), CONTEXT)).toBe(false);
  });

  it('keeps the expired notice when line items are dropped to fit the WhatsApp budget', () => {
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
