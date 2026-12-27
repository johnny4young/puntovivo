import { describe, expect, it } from 'vitest';

import {
  autoMapProductHeaders,
  hasRequiredProductMapping,
  mapProductImportRows,
} from './productImportMapping';
import i18n from '@/i18n';
import { getProductExportColumns } from '@/features/products/productExport';

describe(' product import mapping', () => {
  it('auto-maps neutral English and accented Spanish aliases', () => {
    const mapping = autoMapProductHeaders([
      'Nombre',
      'Código interno',
      'Código de barras',
      'Precio venta',
      'Costo',
      'Stock inicial',
      'IVA',
      'Maneja inventario',
      'Control de lotes',
    ]);
    expect(mapping).toMatchObject({
      name: 'Nombre',
      sku: 'Código interno',
      barcode: 'Código de barras',
      price: 'Precio venta',
      cost: 'Costo',
      stock: 'Stock inicial',
      taxRate: 'IVA',
      tracksStock: 'Maneja inventario',
      tracksLots: 'Control de lotes',
    });
    expect(hasRequiredProductMapping(mapping)).toBe(true);
  });

  it('auto-maps a Mónica export with three price tiers', () => {
    expect(
      autoMapProductHeaders([
        'Código',
        'Nombre del producto',
        'Costo',
        'Precio 1',
        'Precio 2',
        'Precio 3',
      ])
    ).toMatchObject({
      sku: 'Código',
      name: 'Nombre del producto',
      cost: 'Costo',
      price: 'Precio 1',
      price2: 'Precio 2',
      price3: 'Precio 3',
      stock: '',
    });
  });

  it('auto-maps the localized headers emitted by the downloadable templates', () => {
    expect(
      autoMapProductHeaders([
        'Product name',
        'SKU',
        'Sale price',
        'Opening stock',
        'Minimum stock',
        'Tax rate',
        'Tracks inventory',
        'Track lots and expiry',
      ])
    ).toMatchObject({
      name: 'Product name',
      sku: 'SKU',
      price: 'Sale price',
      stock: 'Opening stock',
      minStock: 'Minimum stock',
      taxRate: 'Tax rate',
      tracksStock: 'Tracks inventory',
      tracksLots: 'Track lots and expiry',
    });
    expect(
      autoMapProductHeaders([
        'Nombre del producto',
        'SKU',
        'Precio de venta',
        'Stock de apertura',
        'Stock mínimo',
        'Tasa de impuesto',
        'Maneja inventario',
        'Controlar lotes y vencimientos',
      ])
    ).toMatchObject({
      name: 'Nombre del producto',
      sku: 'SKU',
      price: 'Precio de venta',
      stock: 'Stock de apertura',
      minStock: 'Stock mínimo',
      taxRate: 'Tasa de impuesto',
      tracksStock: 'Maneja inventario',
      tracksLots: 'Controlar lotes y vencimientos',
    });
  });

  it('mapea las columnas de exportación de productos tanto en inglés como en español', async () => {
    await i18n.loadNamespaces('products');
    for (const language of ['en', 'es'] as const) {
      await i18n.changeLanguage(language);
      const columns = getProductExportColumns(i18n.t.bind(i18n));
      const nameColumn = columns.find(column => column.key === 'name');
      const skuColumn = columns.find(column => column.key === 'sku');
      const priceColumn = columns.find(column => column.key === 'price');
      const price2Column = columns.find(column => column.key === 'price2');
      const price3Column = columns.find(column => column.key === 'price3');
      const tracksStockColumn = columns.find(column => column.key === 'tracksStock');
      expect(
        nameColumn && skuColumn && priceColumn && price2Column && price3Column && tracksStockColumn
      ).toBeTruthy();

      const service = { name: 'Installation', sku: 'SVC-1', tracksStock: false };
      const file = {
        sourceName: `products-${language}.csv`,
        headers: [
          nameColumn!.header,
          skuColumn!.header,
          priceColumn!.header,
          price2Column!.header,
          price3Column!.header,
          tracksStockColumn!.header,
        ],
        rows: [
          {
            rowNumber: 2,
            values: {
              [nameColumn!.header]: service.name,
              [skuColumn!.header]: service.sku,
              [priceColumn!.header]: '15000',
              [price2Column!.header]: '14000',
              [price3Column!.header]: '13000',
              [tracksStockColumn!.header]: tracksStockColumn!.formatter!(
                service.tracksStock,
                service as never
              ),
            },
          },
        ],
      };
      const mapping = autoMapProductHeaders(file.headers);

      expect(mapping.name).toBe(nameColumn!.header);
      expect(mapping.price).toBe(priceColumn!.header);
      expect(mapping.price2).toBe(price2Column!.header);
      expect(mapping.price3).toBe(price3Column!.header);
      expect(mapping.tracksStock).toBe(tracksStockColumn!.header);
      expect(mapProductImportRows(file, mapping)[0]?.values.tracksStock).toBe('No');
    }
  });

  it('maps only selected columns and preserves spreadsheet row numbers', () => {
    const file = {
      sourceName: 'products.csv',
      headers: ['Product', 'Reference', 'Ignored'],
      rows: [
        {
          rowNumber: 8,
          values: { Product: 'Coffee', Reference: 'COF-1', Ignored: 'secret' },
        },
      ],
    };
    const mapping = autoMapProductHeaders(file.headers);
    expect(mapProductImportRows(file, mapping)).toEqual([
      { rowNumber: 8, values: { name: 'Coffee', sku: 'COF-1' } },
    ]);
  });
});
