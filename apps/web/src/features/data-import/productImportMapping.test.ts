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

  it.each(['en', 'es'])(
    'reconoce los encabezados de la exportación de productos en %s',
    async language => {
      await i18n.loadNamespaces('products');
      await i18n.changeLanguage(language);
      const columns = getProductExportColumns(i18n.t.bind(i18n));
      const headers = Object.fromEntries(columns.map(column => [column.key, column.header]));
      const { name, sku, price, price2, price3, stock, minStock, tracksStock } = headers;

      expect(autoMapProductHeaders(Object.values(headers))).toMatchObject({
        name,
        sku,
        price,
        price2,
        price3,
        stock,
        minStock,
        tracksStock,
      });
    }
  );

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
