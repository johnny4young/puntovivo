import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import { getProductExportColumns } from './productExport';

describe('getProductExportColumns', () => {
  beforeEach(async () => {
    await i18n.loadNamespaces('products');
    await i18n.changeLanguage('en');
  });

  it('exporta la columna de control de inventario para conservar servicios al reimportar', () => {
    const column = getProductExportColumns(i18n.t.bind(i18n)).find(
      candidate => candidate.key === 'tracksStock'
    );

    expect(column?.header).toBe('Tracks stock');
    expect(column?.formatter?.(false, {} as never)).toBe('No');
    expect(column?.formatter?.(true, {} as never)).toBe('Yes');
    expect(column?.formatter?.(undefined, {} as never)).toBe('Yes');
  });

  it('localiza los encabezados y valores booleanos al cambiar el idioma a español', async () => {
    await i18n.changeLanguage('es');
    const columns = getProductExportColumns(i18n.t.bind(i18n));

    expect(columns.map(column => column.header)).toEqual([
      'Producto',
      'SKU',
      'Categoría',
      'Proveedor',
      'Ubicación',
      'Tarifa 1',
      'Tarifa 2',
      'Tarifa 3',
      'Stock',
      'Stock mínimo',
      'Maneja inventario',
      'Estado',
    ]);
    const tracksStock = columns.find(column => column.key === 'tracksStock');
    const status = columns.find(column => column.key === 'isActive');
    expect(tracksStock?.formatter?.(true, {} as never)).toBe('Sí');
    expect(tracksStock?.formatter?.(false, {} as never)).toBe('No');
    expect(status?.formatter?.(true, {} as never)).toBe('Activo');
    expect(status?.formatter?.(false, {} as never)).toBe('Inactivo');
  });
});
