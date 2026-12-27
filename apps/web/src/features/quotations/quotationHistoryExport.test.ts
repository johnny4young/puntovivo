import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { QuotationListEntry } from '@/types';
import { getQuotationHistoryExportColumns } from './quotationHistoryExport';

function findColumn(key: string) {
  const col = getQuotationHistoryExportColumns(i18n.t.bind(i18n)).find(c => c.key === key);
  if (!col) throw new Error(`Column ${key} not found`);
  return col;
}

const fixtureRow: QuotationListEntry = {} as QuotationListEntry;

describe('getQuotationHistoryExportColumns', () => {
  beforeEach(async () => {
    await i18n.loadNamespaces('quotations');
    await i18n.changeLanguage('en');
  });

  it('expone las columnas esperadas en el orden documentado', () => {
    expect(getQuotationHistoryExportColumns(i18n.t.bind(i18n)).map(c => c.key)).toEqual([
      'quotationNumber',
      'createdAt',
      'customerName',
      'siteName',
      'itemCount',
      'subtotal',
      'taxAmount',
      'total',
      'validUntil',
      'status',
    ]);
  });

  it('localiza encabezados y cliente de mostrador al cambiar a español', async () => {
    await i18n.changeLanguage('es');
    expect(getQuotationHistoryExportColumns(i18n.t.bind(i18n)).map(c => c.header)).toEqual([
      'Número',
      'Creada',
      'Cliente',
      'Sede',
      'Ítems',
      'Subtotal',
      'Impuestos',
      'Total',
      'Válida hasta',
      'Estado',
    ]);
    expect(findColumn('customerName').formatter?.('', fixtureRow)).toBe('Mostrador');
  });

  it('mantiene sin formateador los campos de texto crudo', () => {
    for (const key of ['quotationNumber', 'siteName', 'itemCount', 'status']) {
      expect(findColumn(key).formatter).toBeUndefined();
    }
  });

  it('usa "Walk-in" en inglés cuando falta el cliente', () => {
    const fmt = findColumn('customerName').formatter!;
    expect(fmt('Juan', fixtureRow)).toBe('Juan');
    expect(fmt('', fixtureRow)).toBe('Walk-in');
    expect(fmt(null, fixtureRow)).toBe('Walk-in');
    expect(fmt(undefined, fixtureRow)).toBe('Walk-in');
    expect(fmt(0 as unknown, fixtureRow)).toBe('Walk-in');
  });

  it('formatea subtotal, impuestos y total como moneda', () => {
    for (const key of ['subtotal', 'taxAmount', 'total']) {
      const fmt = findColumn(key).formatter!;
      expect(fmt(null, fixtureRow)).toMatch(/0/);
      expect(fmt(undefined, fixtureRow)).toMatch(/0/);
      expect(fmt(2500, fixtureRow)).toMatch(/2[,.]?500|2500/);
    }
  });

  it('emite guion largo cuando validUntil no está definido', () => {
    const fmt = findColumn('validUntil').formatter!;
    expect(fmt(null, fixtureRow)).toBe('—');
    expect(fmt(undefined, fixtureRow)).toBe('—');
    expect(fmt('', fixtureRow)).toBe('—');
    const out = fmt('2026-05-15', fixtureRow);
    expect(typeof out).toBe('string');
    expect(out).not.toBe('—');
    expect(out.length).toBeGreaterThan(0);
  });

  it('formatea createdAt como texto ante cualquier entrada', () => {
    const fmt = findColumn('createdAt').formatter!;
    expect(typeof fmt(null, fixtureRow)).toBe('string');
    expect(typeof fmt('2026-04-25T15:30:45', fixtureRow)).toBe('string');
  });
});
