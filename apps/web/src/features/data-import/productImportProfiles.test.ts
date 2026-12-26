import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

import { parseImportFile } from './fileParser';
import { mapProductImportRows } from './productImportMapping';
import {
  buildProductImportProfileMapping,
  detectProductImportProfile,
  detectProductImportProfileDetailed,
  toSavedFormatSelection,
  type ProductImportProfileId,
  type SavedProductImportFormat,
} from './productImportProfiles';

const CASES: Array<{
  fixture: string;
  profileId: ProductImportProfileId;
  expected: Record<string, string>;
}> = [
  {
    fixture: 'loyverse-items-en-v1.csv',
    profileId: 'loyverse-items-en-v1',
    expected: {
      name: 'Coffee beans',
      sku: 'LOY-001',
      barcode: '7701234000011',
      price: '25000',
      cost: '16000',
      stock: '18',
      minStock: '4',
      tracksStock: 'Y',
    },
  },
  {
    fixture: 'alegra-inventory-es-v1.csv',
    profileId: 'alegra-inventory-es-v1',
    expected: {
      name: 'Café molido',
      sku: 'ALG-001',
      description: 'Café de prueba',
      barcode: '7701234000028',
      unit: 'UND',
      price: '18000',
      cost: '11000',
      stock: '12',
      minStock: '3',
      taxName: 'IVA 19%',
      taxRate: '19',
    },
  },
  {
    fixture: 'siigo-products-es-v1.csv',
    profileId: 'siigo-products-es-v1',
    expected: {
      name: 'Chocolate',
      sku: 'SII-001',
      description: 'Cacao de prueba',
      barcode: '7701234000035',
      unit: 'UND',
      price: '9500',
      cost: '5800',
      stock: '20',
      minStock: '5',
      taxName: 'IVA 19%',
      taxRate: '19',
    },
  },
  {
    fixture: 'world-office-inventory-es-v1.csv',
    profileId: 'world-office-inventory-es-v1',
    expected: {
      name: 'Azúcar a granel',
      sku: 'WOF-001',
      barcode: '7701234000004',
      unit: 'KG',
      price: '5200',
      cost: '3600',
      stock: '30',
      minStock: '6',
      taxRate: '19',
    },
  },
  {
    fixture: 'monica-inventory-es-v1.csv',
    profileId: 'monica-inventory-es-v1',
    expected: {
      name: 'Piña en almíbar',
      sku: 'MON-001',
      cost: '2.100',
      price: '3.000',
      price2: '2.800',
      price3: '2.650,50',
    },
  },
];

function fixtureFile(name: string): File {
  const contents = readFileSync(
    resolve(process.cwd(), 'src/features/data-import/fixtures', name),
    'utf8'
  );
  return new File([contents], name, { type: 'text/csv' });
}

describe('product import source profiles', () => {
  it.each(CASES)('detects and maps the tested $fixture shape', async testCase => {
    const parsed = await parseImportFile(fixtureFile(testCase.fixture));
    expect(detectProductImportProfile(parsed.headers)).toBe(testCase.profileId);

    const mapping = buildProductImportProfileMapping(parsed.headers, testCase.profileId);
    expect(mapProductImportRows(parsed, mapping)[0]?.values).toMatchObject(testCase.expected);
  });

  it('fails closed when a known export changes a signature header', async () => {
    const parsed = await parseImportFile(fixtureFile('loyverse-items-en-v1.csv'));
    const changedHeaders = parsed.headers.map(header => (header === 'Name' ? 'Item name' : header));

    expect(detectProductImportProfile(changedHeaders)).toBe('generic');
    expect(buildProductImportProfileMapping(changedHeaders, 'generic').name).toBe('');
  });

  it('fails closed when one file matches more than one vendor signature', async () => {
    const loyverse = await parseImportFile(fixtureFile('loyverse-items-en-v1.csv'));
    const siigo = await parseImportFile(fixtureFile('siigo-products-es-v1.csv'));

    expect(detectProductImportProfile([...loyverse.headers, ...siigo.headers])).toBe('generic');
  });

  it('allows an explicit override while mapping only headers that are still present', async () => {
    const parsed = await parseImportFile(fixtureFile('loyverse-items-en-v1.csv'));
    const changedHeaders = parsed.headers.filter(header => header !== 'Handle');

    expect(detectProductImportProfile(changedHeaders)).toBe('generic');
    expect(buildProductImportProfileMapping(changedHeaders, 'loyverse-items-en-v1')).toMatchObject({
      name: 'Name',
      sku: 'SKU',
      price: 'Price',
    });
  });

  it('detecta formatos guardados, falla en cerrado ante conflictos y protege columnas con puntuación o #', () => {
    const custom: SavedProductImportFormat = {
      id: 'fmt-custom',
      name: 'Tienda centro',
      signature: ['#', 'Artículo', 'Ref interna', 'Precio', 'Precio ($)'],
      mapping: {
        name: 'Artículo',
        sku: 'Ref interna',
        price: 'Precio',
        price2: 'Precio ($)',
      },
      decimalFormat: 'comma',
      version: 0,
      createdAt: '2026-08-01T00:00:00.000Z',
      updatedAt: '2026-08-01T00:00:00.000Z',
    };

    expect(
      detectProductImportProfileDetailed(
        ['#', 'Artículo', 'Ref interna', 'Precio', 'Precio ($)', 'Extra'],
        [custom]
      )
    ).toEqual({
      selection: toSavedFormatSelection('fmt-custom'),
      status: 'matched',
      matchedIds: [toSavedFormatSelection('fmt-custom')],
    });

    // Missing 'Precio ($)' -> must not silently map 'Precio ($)' to 'Precio'
    expect(
      detectProductImportProfileDetailed(['#', 'Artículo', 'Ref interna', 'Precio'], [custom])
    ).toEqual({
      selection: 'generic',
      status: 'none',
      matchedIds: [],
    });

    // '%' does not match '#'
    expect(
      detectProductImportProfileDetailed(
        ['%', 'Artículo', 'Ref interna', 'Precio', 'Precio ($)'],
        [custom]
      ).status
    ).toBe('none');

    // Built-in + saved collision fails closed
    const monicaSaved: SavedProductImportFormat = {
      id: 'fmt-monica',
      name: 'Mi Mónica',
      signature: ['Código', 'Nombre del producto', 'Costo', 'Precio 1', 'Precio 2', 'Precio 3'],
      mapping: { name: 'Nombre del producto', sku: 'Código', price: 'Precio 1' },
      decimalFormat: 'comma',
      version: 0,
      createdAt: '2026-08-01T00:00:00.000Z',
      updatedAt: '2026-08-01T00:00:00.000Z',
    };
    expect(
      detectProductImportProfileDetailed(
        ['Código', 'Nombre del producto', 'Costo', 'Precio 1', 'Precio 2', 'Precio 3'],
        [monicaSaved]
      )
    ).toEqual({
      selection: 'generic',
      status: 'ambiguous',
      matchedIds: ['monica-inventory-es-v1', toSavedFormatSelection('fmt-monica')],
    });

    // Explicit override on partial file maps only exact/unambiguous present columns
    expect(
      buildProductImportProfileMapping(
        ['Artículo', 'Ref interna', 'Precio'],
        toSavedFormatSelection('fmt-custom'),
        [custom]
      )
    ).toMatchObject({
      name: 'Artículo',
      sku: 'Ref interna',
      price: 'Precio',
      price2: '',
    });
  });
});
