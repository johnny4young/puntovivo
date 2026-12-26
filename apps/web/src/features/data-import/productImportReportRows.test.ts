import { describe, expect, it } from 'vitest';

import { buildProductImportReportRows } from './productImportReportRows';
import type { ProductImportPreview, ProductImportReport } from './types';

describe(' product import report rows', () => {
  it('preserves imported, skipped, invalid, failed, and warning rows', () => {
    const normalized = {
      name: 'Product',
      sku: 'SKU',
      description: null,
      barcode: null,
      unit: null,
      unitId: null,
      price: 1,
      price2: 0,
      price3: 0,
      cost: 1,
      stock: 1,
      minStock: 0,
      taxName: null,
      taxRate: 0,
      vatRateId: null,
      tracksStock: true,
      tracksLots: false,
      sellByFraction: false,
      sellByFractionSource: 'default' as const,
      fractionStep: null,
      fractionMinimum: null,
    };
    const preview = {
      dataMode: 'real',
      previewHash: 'hash',
      summary: { total: 5, ready: 3, duplicates: 1, invalid: 1 },
      rows: [
        { rowNumber: 2, status: 'ready', normalized: { ...normalized, sku: 'OK' }, issues: [] },
        { rowNumber: 3, status: 'ready', normalized: { ...normalized, sku: 'WARN' }, issues: [] },
        {
          rowNumber: 4,
          status: 'duplicate',
          normalized: { ...normalized, sku: 'DUP' },
          issues: [{ code: 'duplicate_existing_sku', field: 'sku' }],
        },
        {
          rowNumber: 5,
          status: 'invalid',
          normalized: { ...normalized, sku: '' },
          issues: [{ code: 'required', field: 'sku' }],
        },
        { rowNumber: 6, status: 'ready', normalized: { ...normalized, sku: 'FAIL' }, issues: [] },
      ],
    } satisfies ProductImportPreview;
    const report = {
      dataMode: 'real',
      importId: 'import-1',
      completedAt: '2026-07-15T12:00:00.000Z',
      summary: {
        total: 5,
        imported: 2,
        stockInitialized: 1,
        skipped: 1,
        invalid: 1,
        failed: 1,
        warnings: 1,
      },
      importedRows: [
        { rowNumber: 2, productId: 'p-ok', stockInitialized: true, issues: [] },
        {
          rowNumber: 3,
          productId: 'p-warning',
          stockInitialized: false,
          issues: [{ code: 'stock_failed', field: 'stock' }],
        },
      ],
      skippedRows: [
        {
          rowNumber: 4,
          issues: [{ code: 'duplicate_existing_sku', field: 'sku' }],
        },
      ],
      failedRows: [{ rowNumber: 6, issues: [{ code: 'import_failed', field: 'sku' }] }],
    } satisfies ProductImportReport;

    expect(buildProductImportReportRows(preview, report)).toEqual([
      {
        rowNumber: 2,
        status: 'imported',
        sku: 'OK',
        productId: 'p-ok',
        stockInitialized: true,
        issue: null,
      },
      expect.objectContaining({ rowNumber: 3, status: 'importedWithWarnings' }),
      expect.objectContaining({ rowNumber: 4, status: 'skipped' }),
      expect.objectContaining({ rowNumber: 5, status: 'invalid' }),
      expect.objectContaining({ rowNumber: 6, status: 'failed' }),
    ]);
  });

  it('marca como importada con novedades las advertencias de stock decimal y fraccionada sin unidad', () => {
    const normalized = {
      name: 'Tomate',
      sku: 'tom-1',
      description: null,
      barcode: null,
      unit: null,
      unitId: null,
      price: 4500,
      price2: 0,
      price3: 0,
      cost: 3000,
      stock: 12.5,
      minStock: 0,
      taxName: null,
      taxRate: 0,
      vatRateId: null,
      tracksStock: true,
      tracksLots: false,
      sellByFraction: false,
      sellByFractionSource: 'default' as const,
      fractionStep: null,
      fractionMinimum: null,
    };
    const preview = {
      dataMode: 'real',
      previewHash: 'hash',
      summary: { total: 2, ready: 2, duplicates: 0, invalid: 0 },
      rows: [
        {
          rowNumber: 2,
          status: 'ready',
          normalized: { ...normalized, sku: 'arr-und' },
          issues: [{ code: 'decimal_stock_whole_unit', field: 'stock' }],
        },
        {
          rowNumber: 3,
          status: 'ready',
          normalized: {
            ...normalized,
            sku: 'loy-peso',
            sellByFraction: true,
            sellByFractionSource: 'explicit',
            fractionStep: 0.001,
            fractionMinimum: 0.001,
          },
          issues: [{ code: 'fractional_without_unit', field: 'unit' }],
        },
      ],
    } satisfies ProductImportPreview;
    const report = {
      dataMode: 'real',
      importId: 'import-warn',
      completedAt: '2026-07-15T12:00:00.000Z',
      summary: {
        total: 2,
        imported: 2,
        stockInitialized: 2,
        skipped: 0,
        invalid: 0,
        failed: 0,
        warnings: 2,
      },
      importedRows: [
        {
          rowNumber: 2,
          productId: 'p-arr',
          stockInitialized: true,
          issues: [{ code: 'decimal_stock_whole_unit', field: 'stock' }],
        },
        {
          rowNumber: 3,
          productId: 'p-loy',
          stockInitialized: true,
          issues: [{ code: 'fractional_without_unit', field: 'unit' }],
        },
      ],
      skippedRows: [],
      failedRows: [],
    } satisfies ProductImportReport;

    expect(buildProductImportReportRows(preview, report)).toEqual([
      expect.objectContaining({
        rowNumber: 2,
        status: 'importedWithWarnings',
        issue: { code: 'decimal_stock_whole_unit', field: 'stock' },
      }),
      expect.objectContaining({
        rowNumber: 3,
        status: 'importedWithWarnings',
        issue: { code: 'fractional_without_unit', field: 'unit' },
      }),
    ]);
  });
});
