import { describe, expect, it } from 'vitest';

import {
  CLIPBOARD_IMPORT_MIME,
  decodeCsvBytes,
  ImportFileError,
  MAX_IMPORT_FILE_BYTES,
  MAX_IMPORT_ROWS,
  MAX_PRODUCT_IMPORT_ROWS,
  parseClipboardTableText,
  parseCsvText,
  parseImportFile,
} from './fileParser';

describe(' import file parser', () => {
  it('parses BOM, semicolon CSV, escaped quotes, CRLF, and skips empty rows', () => {
    const parsed = parseCsvText(
      '\uFEFFNombre;SKU;Precio\r\n"Café ""Origen""";CAF-1;12,50\r\n;;\r\nPan;PAN-1;4,20\r\n',
      'catalogo.csv'
    );
    expect(parsed).toEqual({
      sourceName: 'catalogo.csv',
      headers: ['Nombre', 'SKU', 'Precio'],
      rows: [
        {
          rowNumber: 2,
          values: { Nombre: 'Café "Origen"', SKU: 'CAF-1', Precio: '12,50' },
        },
        { rowNumber: 4, values: { Nombre: 'Pan', SKU: 'PAN-1', Precio: '4,20' } },
      ],
    });
  });

  it('reads Windows-1252 CSV exports when the bytes are not valid UTF-8', async () => {
    // "Código;Nombre\r\nA-1;Piña" encoded as Windows-1252.
    const bytes = new Uint8Array([
      0x43, 0xf3, 0x64, 0x69, 0x67, 0x6f, 0x3b, 0x4e, 0x6f, 0x6d, 0x62, 0x72, 0x65, 0x0d, 0x0a,
      0x41, 0x2d, 0x31, 0x3b, 0x50, 0x69, 0xf1, 0x61,
    ]);
    expect(decodeCsvBytes(bytes.buffer)).toBe('Código;Nombre\r\nA-1;Piña');
    expect(decodeCsvBytes(new TextEncoder().encode('Código;Piña').buffer)).toBe('Código;Piña');
    const parsed = await parseImportFile(new File([bytes], 'monica.csv', { type: 'text/csv' }));
    expect(parsed.rows[0]?.values).toEqual({ Código: 'A-1', Nombre: 'Piña' });
  });

  it('applies the default row limit unless the caller raises it', () => {
    const csv = (rows: number) =>
      [
        'name,sku',
        ...Array.from({ length: rows }, (_, index) => `Item ${index},SKU-${index}`),
      ].join('\n');
    expect(() => parseCsvText(csv(MAX_IMPORT_ROWS + 1))).toThrowError(
      expect.objectContaining<Partial<ImportFileError>>({ code: 'too_many_rows' })
    );
    expect(
      parseCsvText(csv(MAX_PRODUCT_IMPORT_ROWS), 'catalog.csv', {
        maxRows: MAX_PRODUCT_IMPORT_ROWS,
      }).rows
    ).toHaveLength(MAX_PRODUCT_IMPORT_ROWS);
    expect(() =>
      parseCsvText(csv(MAX_PRODUCT_IMPORT_ROWS + 1), 'catalog.csv', {
        maxRows: MAX_PRODUCT_IMPORT_ROWS,
      })
    ).toThrowError(expect.objectContaining<Partial<ImportFileError>>({ code: 'too_many_rows' }));
  });

  it('rejects malformed, duplicate-header, unsupported, and oversized files', async () => {
    expect(() => parseCsvText('name,name\nA,B')).toThrowError(
      expect.objectContaining<Partial<ImportFileError>>({ code: 'duplicate_header' })
    );
    expect(() => parseCsvText('Código,codigo\nA,B')).toThrowError(
      expect.objectContaining<Partial<ImportFileError>>({ code: 'duplicate_header' })
    );
    expect(() => parseCsvText('name,sku\n"unfinished,A')).toThrowError(
      expect.objectContaining<Partial<ImportFileError>>({ code: 'malformed_csv' })
    );
    expect(() => parseCsvText('name,sku\n"closed"tail,A')).toThrowError(
      expect.objectContaining<Partial<ImportFileError>>({ code: 'malformed_csv' })
    );
    expect(() => parseCsvText('name,sku\nA,B,unexpected')).toThrowError(
      expect.objectContaining<Partial<ImportFileError>>({ code: 'row_too_wide' })
    );
    await expect(parseImportFile(new File(['x'], 'catalog.txt'))).rejects.toMatchObject({
      code: 'unsupported_file',
    });
    const oversized = new File([new Uint8Array(MAX_IMPORT_FILE_BYTES + 1)], 'catalog.csv');
    await expect(parseImportFile(oversized)).rejects.toMatchObject({ code: 'file_too_large' });
  });

  it('reads the first Excel worksheet and uses cached formula results without evaluation', async () => {
    const { default: ExcelJS } = await import('exceljs/dist/exceljs.bare.min.js');
    const workbook = new ExcelJS.Workbook();
    const sheet = workbook.addWorksheet('Products');
    sheet.addRow(['Nombre', 'SKU', 'Precio']);
    sheet.getRow(4).values = ['Chocolate', 'CHO-1', { formula: '10+5', result: 15 }];
    const buffer = await workbook.xlsx.writeBuffer();
    const parsed = await parseImportFile(
      new File([buffer as BlobPart], 'productos.xlsx', {
        type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
      })
    );
    expect(parsed.headers).toEqual(['Nombre', 'SKU', 'Precio']);
    expect(parsed.rows[0]).toEqual({
      rowNumber: 4,
      values: { Nombre: 'Chocolate', SKU: 'CHO-1', Precio: '15' },
    });
  });

  it('rejects non-empty Excel cells beyond the supported column boundary', async () => {
    const { default: ExcelJS } = await import('exceljs/dist/exceljs.bare.min.js');
    const workbook = new ExcelJS.Workbook();
    const sheet = workbook.addWorksheet('Products');
    sheet.addRow(['Nombre', 'SKU']);
    sheet.getCell('A2').value = 'Chocolate';
    sheet.getCell('B2').value = 'CHO-1';
    sheet.getCell('CV2').value = 'must not be silently discarded';
    const buffer = await workbook.xlsx.writeBuffer();

    await expect(
      parseImportFile(
        new File([buffer as BlobPart], 'productos.xlsx', {
          type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
        })
      )
    ).rejects.toMatchObject({ code: 'row_too_wide' });
  });

  it('parses spreadsheet TSV clipboard text with unquoted inch marks, quoted multiline cells, and trailing empty header columns', async () => {
    const tsv =
      'Nombre\tSKU\tPrecio\t\r\n' +
      'Tubería PVC 1/2"\tTUB-01\t8500\t\r\n' +
      '"Especial" 500g\tESP-01\t12000\t\r\n' +
      '"Kit ""Pro""\r\n2 piezas"\tKIT-02\t24000\t\r\n';
    const parsed = parseClipboardTableText(tsv, 'celdas-pegadas.tsv', {
      maxRows: MAX_PRODUCT_IMPORT_ROWS,
    });
    expect(parsed).toEqual({
      sourceName: 'celdas-pegadas.tsv',
      headers: ['Nombre', 'SKU', 'Precio'],
      rows: [
        {
          rowNumber: 2,
          values: { Nombre: 'Tubería PVC 1/2"', SKU: 'TUB-01', Precio: '8500' },
        },
        {
          rowNumber: 3,
          values: { Nombre: '"Especial" 500g', SKU: 'ESP-01', Precio: '12000' },
        },
        {
          rowNumber: 4,
          values: { Nombre: 'Kit "Pro"\n2 piezas', SKU: 'KIT-02', Precio: '24000' },
        },
      ],
    });

    const viaFile = await parseImportFile(
      new File([tsv], 'celdas-pegadas.tsv', { type: 'text/tab-separated-values' }),
      { maxRows: MAX_PRODUCT_IMPORT_ROWS }
    );
    expect(viaFile).toEqual(parsed);

    // Header inch marks, standalone CR inside quoted cells, and 1-column TSV with commas.
    const inchHeaderTsv = 'Medida 1/2"\tSKU\r\n"Línea 1\rLínea 2"\tTUB-02\r\n';
    expect(parseClipboardTableText(inchHeaderTsv, 'medidas.tsv')).toEqual({
      sourceName: 'medidas.tsv',
      headers: ['Medida 1/2"', 'SKU'],
      rows: [{ rowNumber: 2, values: { 'Medida 1/2"': 'Línea 1\nLínea 2', SKU: 'TUB-02' } }],
    });
    const singleColTsv = await parseImportFile(
      new File(['Nombre\r\nCafé, 500g\r\n'], 'unacolumna.tsv', {
        type: 'text/tab-separated-values',
      })
    );
    expect(singleColTsv).toEqual({
      sourceName: 'unacolumna.tsv',
      headers: ['Nombre'],
      rows: [{ rowNumber: 2, values: { Nombre: 'Café, 500g' } }],
    });

    // Valid multiline quoted CSV headers and TSV headers containing `,"` parse without cross-mode confusion.
    expect(
      parseClipboardTableText('"Precio\nde venta",SKU,Nombre\n12500,CAF-1,Café', 'pasted.tsv')
    ).toEqual({
      sourceName: 'pasted.tsv',
      headers: ['Precio\nde venta', 'SKU', 'Nombre'],
      rows: [
        { rowNumber: 2, values: { 'Precio\nde venta': '12500', SKU: 'CAF-1', Nombre: 'Café' } },
      ],
    });
    expect(
      parseClipboardTableText('Medida,"pulgada\tSKU\r\nTubo\tTUB-01\r\n', 'medidas.tsv', {
        allowCsvFallback: false,
      })
    ).toEqual({
      sourceName: 'medidas.tsv',
      headers: ['Medida,"pulgada', 'SKU'],
      rows: [{ rowNumber: 2, values: { 'Medida,"pulgada': 'Tubo', SKU: 'TUB-01' } }],
    });
    expect(parseClipboardTableText('Col1,"A\tCol2\r\nVal1\tVal2"\r\n', 'tabla.tsv')).toEqual({
      sourceName: 'tabla.tsv',
      headers: ['Col1,"A', 'Col2'],
      rows: [{ rowNumber: 2, values: { 'Col1,"A': 'Val1', Col2: 'Val2"' } }],
    });

    // Non-empty cell under a trimmed trailing empty header must still fail closed.
    expect(() =>
      parseClipboardTableText('Nombre\tSKU\t\r\nTubería\tTUB-01\textra\r\n', 'celdas-pegadas.tsv')
    ).toThrowError(expect.objectContaining<Partial<ImportFileError>>({ code: 'row_too_wide' }));
    // Unclosed multiline quote in TSV must still fail closed.
    expect(() =>
      parseClipboardTableText('Nombre\tSKU\r\n"Kit sin cerrar\r\nOTRA\tSKU-2\r\n', 'celdas.tsv')
    ).toThrowError(expect.objectContaining<Partial<ImportFileError>>({ code: 'malformed_csv' }));
  });

  it('falls back to CSV for pasted text only when every data row carries the delimiter', async () => {
    // One column whose header holds a comma or semicolon stays a single column.
    expect(parseClipboardTableText('Nombre, marca\r\nCafé\r\nTé\r\n', 'pegado.tsv')).toEqual({
      sourceName: 'pegado.tsv',
      headers: ['Nombre, marca'],
      rows: [
        { rowNumber: 2, values: { 'Nombre, marca': 'Café' } },
        { rowNumber: 3, values: { 'Nombre, marca': 'Té' } },
      ],
    });
    expect(parseClipboardTableText('Nombre; marca\nCafé\n', 'pegado.tsv')).toEqual({
      sourceName: 'pegado.tsv',
      headers: ['Nombre; marca'],
      rows: [{ rowNumber: 2, values: { 'Nombre; marca': 'Café' } }],
    });
    const viaPasteFile = await parseImportFile(
      new File(['Nombre, marca\nCafé\n'], 'pegado.tsv', { type: CLIPBOARD_IMPORT_MIME }),
      { maxRows: MAX_PRODUCT_IMPORT_ROWS }
    );
    expect(viaPasteFile.headers).toEqual(['Nombre, marca']);

    // Real CSV text still parses as CSV, including quoted delimiters and trailing blank headers.
    expect(parseClipboardTableText('Name,SKU\nCoffee,CAF-9\n', 'pasted.tsv')).toEqual({
      sourceName: 'pasted.tsv',
      headers: ['Name', 'SKU'],
      rows: [{ rowNumber: 2, values: { Name: 'Coffee', SKU: 'CAF-9' } }],
    });
    expect(parseClipboardTableText('Nombre;SKU;\n"Café, 500g";CAF-1;\n', 'pegado.tsv')).toEqual({
      sourceName: 'pegado.tsv',
      headers: ['Nombre', 'SKU'],
      rows: [{ rowNumber: 2, values: { Nombre: 'Café, 500g', SKU: 'CAF-1' } }],
    });
  });
});
