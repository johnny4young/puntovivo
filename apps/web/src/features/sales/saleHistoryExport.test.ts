import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { Sale } from '@/types';
import { getSaleHistoryExportColumns } from './saleHistoryExport';

function findColumn(key: string) {
  const col = getSaleHistoryExportColumns(i18n.t.bind(i18n)).find(c => c.key === key);
  if (!col) throw new Error(`Column ${key} not found`);
  return col;
}

const fixtureRow: Sale = {} as Sale;

describe('getSaleHistoryExportColumns', () => {
  beforeEach(async () => {
    await i18n.loadNamespaces('sales');
    await i18n.changeLanguage('en');
  });

  it('expone las columnas esperadas en el orden documentado', () => {
    expect(getSaleHistoryExportColumns(i18n.t.bind(i18n)).map(c => c.key)).toEqual([
      'saleNumber',
      'createdAt',
      'customerName',
      'subtotal',
      'taxAmount',
      'total',
      'paymentMethod',
      'paymentStatus',
      'status',
    ]);
  });

  it('localiza encabezados y cliente ocasional al cambiar a español', async () => {
    await i18n.changeLanguage('es');
    const columns = getSaleHistoryExportColumns(i18n.t.bind(i18n));

    expect(columns.map(c => c.header)).toEqual([
      'Venta #',
      'Fecha',
      'Cliente',
      'Subtotal',
      'Impuestos',
      'Total',
      'Forma de pago',
      'Estado de pago',
      'Estado',
    ]);
    expect(findColumn('customerName').formatter?.('', fixtureRow)).toBe('Ocasional');
  });

  it('mantiene sin formateador los campos de texto crudo', () => {
    for (const key of ['saleNumber', 'paymentMethod', 'paymentStatus', 'status']) {
      expect(findColumn(key).formatter).toBeUndefined();
    }
  });

  it('usa "Walk-in" en inglés cuando falta el nombre del cliente', () => {
    const fmt = findColumn('customerName').formatter!;
    expect(fmt('Ana López', fixtureRow)).toBe('Ana López');
    expect(fmt('', fixtureRow)).toBe('Walk-in');
    expect(fmt(null, fixtureRow)).toBe('Walk-in');
    expect(fmt(undefined, fixtureRow)).toBe('Walk-in');
    expect(fmt(123 as unknown, fixtureRow)).toBe('Walk-in');
  });

  it('formatea subtotal, impuestos y total como moneda convirtiendo nulos en 0', () => {
    const subtotal = findColumn('subtotal').formatter!;
    const tax = findColumn('taxAmount').formatter!;
    const total = findColumn('total').formatter!;
    expect(subtotal(0, fixtureRow)).toMatch(/0/);
    expect(subtotal(null, fixtureRow)).toMatch(/0/);
    expect(subtotal(undefined, fixtureRow)).toMatch(/0/);
    expect(tax(150, fixtureRow)).toMatch(/150|150\.00/);
    expect(total(94000, fixtureRow)).toMatch(/94\D*000/);
  });

  it('formatea createdAt con formatDateTime sin fallar ante valores vacíos', () => {
    const fmt = findColumn('createdAt').formatter!;
    expect(typeof fmt(null, fixtureRow)).toBe('string');
    expect(typeof fmt('', fixtureRow)).toBe('string');
    const out = fmt('2026-04-25T15:30:45', fixtureRow);
    expect(typeof out).toBe('string');
    expect(out.length).toBeGreaterThan(0);
  });
});
