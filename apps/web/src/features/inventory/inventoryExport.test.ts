import { beforeEach, describe, expect, it } from 'vitest';
import i18n from '@/i18n';
import type { InitialInventoryEntry, InventoryMovement, InventoryStockItem } from '@/types';
import {
  getInventoryEntryExportColumns,
  getInventoryMovementExportColumns,
  getInventoryStockExportColumns,
} from './inventoryExport';

describe('inventoryExport', () => {
  beforeEach(async () => {
    await i18n.loadNamespaces('inventory');
    await i18n.changeLanguage('en');
  });

  it('localiza encabezados y etiquetas de movimientos, stock y entradas en español', async () => {
    await i18n.changeLanguage('es');
    const t = i18n.t.bind(i18n);

    const movementCols = getInventoryMovementExportColumns(t);
    expect(movementCols.map(c => c.header)).toEqual([
      'Fecha',
      'Tipo',
      'Producto',
      'SKU',
      'Categoría',
      'Sede',
      'Movimiento',
      'Stock anterior',
      'Stock después',
      'Referencia',
      'Notas',
    ]);
    expect(
      movementCols.find(c => c.key === 'productName')?.formatter?.('', {} as InventoryMovement)
    ).toBe('Producto desconocido');

    const stockCols = getInventoryStockExportColumns(t);
    expect(stockCols.map(c => c.header)).toEqual([
      'Producto',
      'SKU',
      'Categoría',
      'Stock',
      'Stock mín.',
      'Precio venta',
      'Valorización',
      'Actualizado',
      'Estado',
    ]);
    const stockStatus = stockCols.find(c => c.key === 'isLowStock')?.formatter;
    expect(stockStatus?.(true, {} as InventoryStockItem)).toBe('Stock bajo');
    expect(stockStatus?.(false, {} as InventoryStockItem)).toBe('Saludable');

    const entryCols = getInventoryEntryExportColumns(t);
    expect(entryCols.map(c => c.header)).toEqual([
      'Fecha',
      'Modo',
      'Producto',
      'SKU',
      'Unidad',
      'Cant. contada',
      'Normalizado',
      'Costo',
      'Stock anterior',
      'Stock después',
      'Notas',
    ]);
    expect(
      entryCols.find(c => c.key === 'productName')?.formatter?.('', {} as InitialInventoryEntry)
    ).toBe('Producto desconocido');
  });

  it('conserva encabezados y etiquetas en inglés cuando el idioma es inglés', () => {
    const t = i18n.t.bind(i18n);

    expect(getInventoryMovementExportColumns(t).map(c => c.header)).toContain('Previous Stock');
    expect(
      getInventoryStockExportColumns(t)
        .find(c => c.key === 'isLowStock')
        ?.formatter?.(true, {} as InventoryStockItem)
    ).toBe('Low stock');
    expect(getInventoryEntryExportColumns(t).map(c => c.header)).toContain('Normalized');
  });
});
