import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildProductImportMappingFromSelection,
  detectProductImportProfile,
  detectProductImportProfileDetailed,
  findProductImportSignatureConflicts,
  foldImportHeaderKey,
  matchesProductImportProfileSignature,
  MAX_IMPORT_COLUMNS,
  MAX_IMPORT_HEADER_LENGTH,
  normalizeImportHeader,
  normalizeProductImportFormatName,
  parseSavedFormatSelection,
  PRODUCT_IMPORT_FIELDS,
  PRODUCT_IMPORT_PROFILES,
  resolveSignatureHeaders,
  sanitizeProductImportMapping,
  toSavedFormatSelection,
  validateProductImportFormatForSave,
  type SavedProductImportFormat,
} from './product-import.ts';

function makeSavedFormat(
  overrides: Partial<SavedProductImportFormat> & {
    id: string;
    name: string;
    signature: string[];
  }
): SavedProductImportFormat {
  return {
    mapping: { name: overrides.signature[0] ?? 'Nombre', sku: overrides.signature[1] ?? 'SKU' },
    decimalFormat: 'auto',
    version: 0,
    createdAt: '2026-08-01T00:00:00.000Z',
    updatedAt: '2026-08-01T00:00:00.000Z',
    ...overrides,
  };
}

test('normalizeProductImportFormatName normaliza NFC/NFD, espacios y mayúsculas', () => {
  const nfc = 'Mónica centro';
  const nfd = 'Mo\u0301nica   CENTRO  ';
  assert.equal(normalizeProductImportFormatName(nfc), 'mónica centro');
  assert.equal(normalizeProductImportFormatName(nfd), 'mónica centro');
  assert.equal(normalizeProductImportFormatName('  Tienda\t\n Norte  '), 'tienda norte');
});

test('toSavedFormatSelection y parseSavedFormatSelection usan el prefijo saved:', () => {
  const selection = toSavedFormatSelection('fmt-123');
  assert.equal(selection, 'saved:fmt-123');
  assert.equal(parseSavedFormatSelection(selection), 'fmt-123');
  assert.equal(parseSavedFormatSelection('generic'), null);
  assert.equal(parseSavedFormatSelection('monica-inventory-es-v1'), null);
  assert.equal(parseSavedFormatSelection('saved:'), null);
});

test('sanitizeProductImportMapping elimina claves vacías o indefinidas y recorta encabezados', () => {
  const sanitized = sanitizeProductImportMapping({
    name: '  Artículo  ',
    sku: 'Ref',
    price: '   ',
    cost: undefined,
    barcode: 'EAN',
  });
  assert.deepEqual(sanitized, {
    name: 'Artículo',
    sku: 'Ref',
    barcode: 'EAN',
  });
  assert.equal(MAX_IMPORT_COLUMNS, 50);
  assert.equal(PRODUCT_IMPORT_FIELDS.length, 15);
  assert.equal(foldImportHeaderKey(' Código '), 'codigo');
  assert.equal(normalizeImportHeader('Precio ($)'), 'precio');
});

test('resolveSignatureHeaders prioriza coincidencia exacta y resuelve colisiones de puntuación con seguridad', () => {
  const sig = ['Artículo', 'Ref', 'Precio', 'Precio ($)'];

  // Both orders with both headers present -> exact match succeeds
  const order1 = resolveSignatureHeaders(['Artículo', 'Ref', 'Precio', 'Precio ($)'], sig);
  assert.ok(order1);
  assert.equal(order1.get('Precio'), 'Precio');
  assert.equal(order1.get('Precio ($)'), 'Precio ($)');

  const order2 = resolveSignatureHeaders(['Precio ($)', 'Precio', 'Ref', 'Artículo'], sig);
  assert.ok(order2);
  assert.equal(order2.get('Precio'), 'Precio');
  assert.equal(order2.get('Precio ($)'), 'Precio ($)');

  // Missing 'Precio ($)' -> refuses to match 'Precio ($)' to 'Precio'
  assert.equal(resolveSignatureHeaders(['Artículo', 'Ref', 'Precio'], sig), null);

  // Missing 'Precio' -> refuses to match 'Precio' to 'Precio ($)'
  assert.equal(resolveSignatureHeaders(['Artículo', 'Ref', 'Precio ($)'], sig), null);

  // 0 exact, 2 normalized collisions in file -> fails closed
  assert.equal(
    resolveSignatureHeaders(
      ['Artículo', 'Ref', 'Precio ($)', 'Precio!'],
      ['Artículo', 'Ref', 'Precio']
    ),
    null
  );

  // Accent/case normalized unique match succeeds
  const normMatch = resolveSignatureHeaders(
    ['ARTICULO', 'ref', 'PRECIO'],
    ['Artículo', 'Ref', 'Precio']
  );
  assert.ok(normMatch);
  assert.equal(normMatch.get('Artículo'), 'ARTICULO');
  assert.equal(normMatch.get('Ref'), 'ref');
  assert.equal(normMatch.get('Precio'), 'PRECIO');
});

test('resolveSignatureHeaders exige coincidencia exacta para encabezados solo de símbolos como #', () => {
  const sig = ['Artículo', 'Ref', '#'];
  const exact = resolveSignatureHeaders(['Artículo', 'Ref', '#', 'Extra'], sig);
  assert.ok(exact);
  assert.equal(exact.get('#'), '#');

  // '%' also normalizes to '' and must never match '#'
  assert.equal(resolveSignatureHeaders(['Artículo', 'Ref', '%'], sig), null);
  assert.equal(resolveSignatureHeaders(['Artículo', 'Ref'], sig), null);
});

test('detectProductImportProfileDetailed detecta un formato guardado único y falla en cerrado ante ambigüedades', () => {
  const customA = makeSavedFormat({
    id: 'fmt-a',
    name: 'Tienda centro',
    signature: ['Artículo', 'Ref interna', 'Precio público', 'Precio mayorista'],
    mapping: {
      name: 'Artículo',
      sku: 'Ref interna',
      price: 'Precio público',
      price2: 'Precio mayorista',
    },
  });

  // Unique saved match (with extra column in file)
  const unique = detectProductImportProfileDetailed(
    ['Artículo', 'Ref interna', 'Precio público', 'Precio mayorista', 'Notas'],
    [customA]
  );
  assert.deepEqual(unique, {
    selection: 'saved:fmt-a',
    status: 'matched',
    matchedIds: ['saved:fmt-a'],
  });
  assert.equal(
    detectProductImportProfile(
      ['Artículo', 'Ref interna', 'Precio público', 'Precio mayorista'],
      [customA]
    ),
    'saved:fmt-a'
  );
  assert.equal(
    matchesProductImportProfileSignature(
      ['ARTICULO', 'Ref interna', 'Precio público', 'Precio mayorista'],
      'saved:fmt-a',
      [customA]
    ),
    true
  );

  // Built-in + saved with same headers -> fails closed (never silently overrides built-in)
  const monica = PRODUCT_IMPORT_PROFILES.find(p => p.id === 'monica-inventory-es-v1')!;
  const savedMonica = makeSavedFormat({
    id: 'fmt-monica',
    name: 'Mi Mónica',
    signature: [...monica.signature],
    mapping: { ...monica.mapping },
  });
  const builtInConflict = detectProductImportProfileDetailed([...monica.signature], [savedMonica]);
  assert.deepEqual(builtInConflict, {
    selection: 'generic',
    status: 'ambiguous',
    matchedIds: ['monica-inventory-es-v1', 'saved:fmt-monica'],
  });

  // Subset + superset saved formats
  const subset = makeSavedFormat({
    id: 'fmt-sub',
    name: 'Formato corto',
    signature: ['Artículo', 'Ref'],
  });
  const superset = makeSavedFormat({
    id: 'fmt-super',
    name: 'Formato largo',
    signature: ['Artículo', 'Ref', 'Precio mayorista'],
  });
  assert.deepEqual(
    detectProductImportProfileDetailed(['Artículo', 'Ref', 'Precio mayorista'], [subset, superset]),
    {
      selection: 'generic',
      status: 'ambiguous',
      matchedIds: ['saved:fmt-sub', 'saved:fmt-super'],
    }
  );
  assert.deepEqual(detectProductImportProfileDetailed(['Artículo', 'Ref'], [subset, superset]), {
    selection: 'saved:fmt-sub',
    status: 'matched',
    matchedIds: ['saved:fmt-sub'],
  });

  // Two non-subset formats colliding on a union CSV
  const branch1 = makeSavedFormat({
    id: 'fmt-1',
    name: 'Sucursal 1',
    signature: ['Artículo', 'Ref', 'Precio 1'],
  });
  const branch2 = makeSavedFormat({
    id: 'fmt-2',
    name: 'Sucursal 2',
    signature: ['Artículo', 'Ref', 'Costo'],
  });
  assert.deepEqual(
    detectProductImportProfileDetailed(
      ['Artículo', 'Ref', 'Precio 1', 'Costo'],
      [branch1, branch2]
    ),
    {
      selection: 'generic',
      status: 'ambiguous',
      matchedIds: ['saved:fmt-1', 'saved:fmt-2'],
    }
  );
});

test('buildProductImportMappingFromSelection soporta dos campos en la misma columna y selección manual parcial', () => {
  const sharedColFormat = makeSavedFormat({
    id: 'fmt-shared',
    name: 'Código compartido',
    signature: ['Artículo', 'Código', 'Precio', 'Precio ($)'],
    mapping: {
      name: 'Artículo',
      sku: 'Código',
      barcode: 'Código',
      price: 'Precio',
      price2: 'Precio ($)',
    },
  });

  // Full match with different casing on Código
  const full = buildProductImportMappingFromSelection(
    ['Artículo', 'CODIGO', 'Precio', 'Precio ($)'],
    'saved:fmt-shared',
    [sharedColFormat]
  );
  assert.equal(full.sku, 'CODIGO');
  assert.equal(full.barcode, 'CODIGO');
  assert.equal(full.price, 'Precio');
  assert.equal(full.price2, 'Precio ($)');

  // Partial file where 'Precio ($)' was dropped -> exact 'Precio' maps, 'Precio ($)' stays empty
  const partial = buildProductImportMappingFromSelection(
    ['Artículo', 'CODIGO', 'Precio'],
    'saved:fmt-shared',
    [sharedColFormat]
  );
  assert.equal(partial.sku, 'CODIGO');
  assert.equal(partial.barcode, 'CODIGO');
  assert.equal(partial.price, 'Precio');
  assert.equal(partial.price2, '');
});

test('findProductImportSignatureConflicts detecta conflictos bidireccionales con perfiles integrados y guardados', () => {
  const monica = PRODUCT_IMPORT_PROFILES.find(p => p.id === 'monica-inventory-es-v1')!;
  const existing = makeSavedFormat({
    id: 'fmt-existing',
    name: 'Proveedor A',
    signature: ['Artículo', 'Ref', 'Precio'],
  });

  // Exact/superset conflict with Mónica
  const builtInConflicts = findProductImportSignatureConflicts(
    [...monica.signature, 'Extra'],
    [existing]
  );
  assert.deepEqual(builtInConflicts, [{ kind: 'builtin', id: 'monica-inventory-es-v1' }]);

  // Subset conflict with saved format (candidate is subset of existing)
  const subsetConflicts = findProductImportSignatureConflicts(['Artículo', 'Ref'], [existing]);
  assert.deepEqual(subsetConflicts, [{ kind: 'saved', id: 'fmt-existing', name: 'Proveedor A' }]);

  // Excluded ID is ignored (e.g. during update)
  assert.deepEqual(
    findProductImportSignatureConflicts(['Artículo', 'Ref'], [existing], 'fmt-existing'),
    []
  );

  // Disjoint extra column avoids conflict with Alegra
  assert.deepEqual(
    findProductImportSignatureConflicts(['Artículo', 'Ref', 'Extra A'], [existing]),
    []
  );
});

test('validateProductImportFormatForSave marca encabezados >500 caracteres y columnas asignadas solo de símbolos', () => {
  // Unmapped symbol-only header '#' is allowed
  assert.deepEqual(
    validateProductImportFormatForSave(['#', 'Nombre', 'SKU'], { name: 'Nombre', sku: 'SKU' }),
    []
  );

  // Mapped symbol-only header '%' is rejected
  assert.deepEqual(
    validateProductImportFormatForSave(['Nombre', 'SKU', '%'], {
      name: 'Nombre',
      sku: 'SKU',
      taxRate: '%',
    }),
    [{ code: 'symbol_only_mapped_header', headers: ['%'] }]
  );

  // Any header over MAX_IMPORT_HEADER_LENGTH is rejected
  const overLimit = 'A'.repeat(MAX_IMPORT_HEADER_LENGTH + 1);
  assert.deepEqual(
    validateProductImportFormatForSave(['Nombre', 'SKU', overLimit], {
      name: 'Nombre',
      sku: 'SKU',
    }),
    [{ code: 'header_too_long', headers: [overLimit] }]
  );
});
