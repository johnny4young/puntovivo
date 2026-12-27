/** Product import column mapping and server-payload helpers. */
import type { ParsedImportFile } from './fileParser';
import { stripCurrencySymbol } from '@/lib/utils';
import { normalizeImportHeader } from './mappingUtils';

export const PRODUCT_IMPORT_FIELDS = [
  'name',
  'sku',
  'description',
  'barcode',
  'unit',
  'price',
  'price2',
  'price3',
  'cost',
  'stock',
  'minStock',
  'taxName',
  'taxRate',
  'tracksStock',
  'tracksLots',
] as const;

export type ProductImportField = (typeof PRODUCT_IMPORT_FIELDS)[number];
export type ProductImportMapping = Record<ProductImportField, string>;

const HEADER_ALIASES: Record<ProductImportField, readonly string[]> = {
  name: ['name', 'product name', 'nombre', 'nombre del producto', 'product', 'producto'],
  sku: ['sku', 'codigo', 'codigo interno', 'referencia', 'reference'],
  description: ['description', 'descripcion', 'detalle'],
  barcode: ['barcode', 'codigo de barras', 'ean', 'gtin'],
  unit: ['unit', 'unit of measure', 'unidad', 'unidad de medida', 'uom'],
  price: [
    'price',
    'precio',
    'precio venta',
    'precio de venta',
    'sale price',
    'price 1',
    'precio 1',
    'precio1',
    'tarifa 1',
    'tier 1',
    'p1',
  ],
  price2: ['price 2', 'price2', 'precio 2', 'precio2', 'tarifa 2', 'tier 2', 'p2'],
  price3: ['price 3', 'price3', 'precio 3', 'precio3', 'tarifa 3', 'tier 3', 'p3'],
  cost: ['cost', 'costo', 'precio compra', 'purchase price'],
  stock: ['stock', 'existencia', 'cantidad', 'opening stock', 'stock inicial', 'stock de apertura'],
  minStock: ['min stock', 'minimum stock', 'stock minimo', 'stock min', 'minimo'],
  taxName: ['tax name', 'nombre impuesto', 'nombre del impuesto'],
  taxRate: ['tax rate', 'vat', 'iva', 'impuesto', 'tasa impuesto', 'tasa de impuesto'],
  tracksStock: [
    'track stock',
    'tracks stock',
    'track inventory',
    'tracks inventory',
    'control de inventario',
    'controlar inventario',
    'maneja inventario',
  ],
  tracksLots: [
    'track lots',
    'track lots and expiry',
    'lot tracking',
    'tracks lots',
    'control de lotes',
    'controlar lotes',
    'controlar lotes y vencimientos',
    'lotes',
  ],
};

// Exports write money with the tenant's symbol, and the server rejects those with letters (S/, US$).
const MONEY_FIELDS: ReadonlySet<ProductImportField> = new Set([
  'price',
  'price2',
  'price3',
  'cost',
]);

export function autoMapProductHeaders(headers: string[]): ProductImportMapping {
  const byNormalized = new Map(headers.map(header => [normalizeImportHeader(header), header]));
  return Object.fromEntries(
    PRODUCT_IMPORT_FIELDS.map(field => {
      const header = HEADER_ALIASES[field]
        .map(alias => byNormalized.get(normalizeImportHeader(alias)))
        .find((value): value is string => Boolean(value));
      return [field, header ?? ''];
    })
  ) as ProductImportMapping;
}

export function mapProductImportRows(file: ParsedImportFile, mapping: ProductImportMapping) {
  return file.rows.map(row => ({
    rowNumber: row.rowNumber,
    values: Object.fromEntries(
      PRODUCT_IMPORT_FIELDS.flatMap(field => {
        const source = mapping[field];
        if (!source) return [];
        const value = row.values[source] ?? '';
        return [[field, MONEY_FIELDS.has(field) ? stripCurrencySymbol(value) : value]];
      })
    ) as Partial<Record<ProductImportField, string>>,
  }));
}

export function hasRequiredProductMapping(mapping: ProductImportMapping): boolean {
  return Boolean(mapping.name && mapping.sku);
}
