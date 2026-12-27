import { afterEach, describe, expect, it } from 'vitest';

import {
  autoMapProductHeaders,
  hasRequiredProductMapping,
  mapProductImportRows,
} from './productImportMapping';
import { parseImportFile } from './fileParser';
import i18n from '@/i18n';
import { getInventoryStockExportColumns } from '@/features/inventory/inventoryExport';
import { getProductExportColumns } from '@/features/products/productExport';
import { setActiveTenantLocale } from '@/lib/utils';
import { buildCSVBlob } from '@/services/export/exportService/csv';
import type { Product } from '@/types';

afterEach(() => setActiveTenantLocale(null));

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

  it.each([
    ['en', 'es-CO', 'COP', 0, ['12.500', '9.800', '0']],
    ['es', 'es-CO', 'COP', 0, ['12.500', '9.800', '0']],
    ['es', 'es-PE', 'PEN', 2, ['12,500.00', '9,800.00', '0.00']],
    ['es', 'es-CO', 'USD', 2, ['12.500,00', '9.800,00', '0,00']],
    ['es', 'es-PY', 'PYG', 0, ['12.500', '9.800', '0']],
  ] as const)(
    'reimporta el CSV de productos exportado en %s con %s y %s',
    async (language, locale, currency, displayDecimals, [price, price2, price3]) => {
      await i18n.loadNamespaces('products');
      await i18n.changeLanguage(language);
      setActiveTenantLocale({
        locale,
        currency,
        displayDecimals,
        timezone: 'America/Bogota',
        dateFormatShort: 'dd/MM/yyyy',
      });
      const product = {
        name: 'Instalación',
        sku: 'SVC-1',
        price: 12500,
        price2: 9800,
        price3: 0,
        stock: 0,
        minStock: 3,
        tracksStock: false,
        isActive: true,
      } as Product;
      const csv = buildCSVBlob([product], getProductExportColumns(i18n.t.bind(i18n)));
      const file = await parseImportFile(new File([csv], 'products.csv', { type: 'text/csv' }));

      expect(mapProductImportRows(file, autoMapProductHeaders(file.headers))[0]?.values).toEqual({
        name: 'Instalación',
        sku: 'SVC-1',
        price,
        price2,
        price3,
        stock: '0',
        minStock: '3',
        tracksStock: 'No',
      });
    }
  );

  it.each(['en', 'es'])('reconoce el stock mínimo de la exportación en %s', async language => {
    await i18n.loadNamespaces('inventory');
    await i18n.changeLanguage(language);
    const columns = getInventoryStockExportColumns(i18n.t.bind(i18n));
    const minStock = columns.find(column => column.key === 'minStock')?.header;

    expect(minStock).toBeTruthy();
    expect(autoMapProductHeaders(columns.map(column => column.header)).minStock).toBe(minStock);
  });

  it('no altera importes con texto o símbolos que no son la moneda del negocio', () => {
    setActiveTenantLocale({
      locale: 'es-MX',
      currency: 'MXN',
      displayDecimals: 2,
      timezone: 'America/Mexico_City',
      dateFormatShort: 'dd/MM/yyyy',
    });
    const headers = ['Precio 1', 'Precio 2', 'Precio 3', 'Costo'];
    const values = { 'Precio 1': 'abc12', 'Precio 2': '=1+1', 'Precio 3': '$$5', Costo: 'S/ 12' };
    const file = { sourceName: 'p.csv', headers, rows: [{ rowNumber: 2, values }] };

    expect(mapProductImportRows(file, autoMapProductHeaders(headers))[0]?.values).toEqual({
      price: 'abc12',
      price2: '=1+1',
      price3: '$$5',
      cost: 'S/ 12',
    });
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
