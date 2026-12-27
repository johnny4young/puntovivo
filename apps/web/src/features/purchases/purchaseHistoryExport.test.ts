import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { Purchase } from '@/types';
import { getPurchaseHistoryExportColumns } from './purchaseHistoryExport';

function findColumn(key: string) {
  const col = getPurchaseHistoryExportColumns(i18n.t.bind(i18n)).find(c => c.key === key);
  if (!col) throw new Error(`Column ${key} not found`);
  return col;
}

const fixtureRow: Purchase = {} as Purchase;

describe('getPurchaseHistoryExportColumns', () => {
  beforeEach(async () => {
    await i18n.loadNamespaces('purchases');
    await i18n.changeLanguage('en');
  });

  it('expone las columnas esperadas en el orden documentado', () => {
    expect(getPurchaseHistoryExportColumns(i18n.t.bind(i18n)).map(c => c.key)).toEqual([
      'purchaseNumber',
      'status',
      'createdAt',
      'providerName',
      'siteName',
      'subtotal',
      'total',
      'returnedAmount',
      'returnedAt',
      'latestReturnReason',
      'latestReturnCreatedByName',
      'notes',
    ]);
  });

  it('localiza los encabezados al cambiar el idioma a español', async () => {
    await i18n.changeLanguage('es');
    expect(getPurchaseHistoryExportColumns(i18n.t.bind(i18n)).map(c => c.header)).toEqual([
      'Recibo #',
      'Estado',
      'Fecha',
      'Proveedor',
      'Sede',
      'Subtotal',
      'Total',
      'Monto devuelto',
      'Última devolución',
      'Nota de última devolución',
      'Última devolución por',
      'Notas',
    ]);
  });

  it('reemplaza guiones bajos por espacios en el estado', () => {
    const fmt = findColumn('status').formatter!;
    expect(fmt('partially_returned', fixtureRow)).toBe('partially returned');
    expect(fmt('completed', fixtureRow)).toBe('completed');
    expect(fmt(null, fixtureRow)).toBe('');
    expect(fmt(undefined, fixtureRow)).toBe('');
  });

  it('usa "-" cuando falta proveedor o sede', () => {
    for (const key of ['providerName', 'siteName']) {
      const fmt = findColumn(key).formatter!;
      expect(fmt('Provider X', fixtureRow)).toBe('Provider X');
      expect(fmt('', fixtureRow)).toBe('-');
      expect(fmt(null, fixtureRow)).toBe('-');
      expect(fmt(undefined, fixtureRow)).toBe('-');
      expect(fmt(42 as unknown, fixtureRow)).toBe('-');
    }
  });

  it('formatea subtotal, total y monto devuelto como moneda', () => {
    for (const key of ['subtotal', 'total', 'returnedAmount']) {
      const fmt = findColumn(key).formatter!;
      const zero = fmt(null, fixtureRow);
      expect(zero).toMatch(/0/);
      expect(fmt(undefined, fixtureRow)).toBe(zero);
      expect(fmt(1500, fixtureRow)).toMatch(/1[,.]?500|1500/);
    }
  });

  it('formatea returnedAt solo cuando existe valor', () => {
    const fmt = findColumn('returnedAt').formatter!;
    expect(fmt(null, fixtureRow)).toBe('-');
    expect(fmt(undefined, fixtureRow)).toBe('-');
    expect(fmt('', fixtureRow)).toBe('-');
    const out = fmt('2026-04-25T12:00:00', fixtureRow);
    expect(typeof out).toBe('string');
    expect(out).not.toBe('-');
    expect(out.length).toBeGreaterThan(0);
  });

  it('usa "-" cuando faltan notas o datos de devolución', () => {
    for (const key of ['latestReturnReason', 'latestReturnCreatedByName', 'notes']) {
      const fmt = findColumn(key).formatter!;
      expect(fmt('something', fixtureRow)).toBe('something');
      expect(fmt('', fixtureRow)).toBe('-');
      expect(fmt(null, fixtureRow)).toBe('-');
      expect(fmt(undefined, fixtureRow)).toBe('-');
    }
  });
});
