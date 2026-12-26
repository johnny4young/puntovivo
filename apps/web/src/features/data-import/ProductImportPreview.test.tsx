import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';

import { render } from '@/test/utils';
import { ProductImportPreviewPanel } from './ProductImportPreview';
import type { ProductImportPreview } from './types';

const normalized = {
  name: 'Item',
  sku: 'SKU',
  description: null,
  barcode: null,
  unit: null,
  unitId: null,
  price: 1400,
  price2: 1300,
  price3: 1250,
  cost: 1000,
  stock: 0,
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
  previewHash: 'a'.repeat(64),
  summary: { total: 3, ready: 1, duplicates: 1, invalid: 1 },
  rows: [
    { rowNumber: 2, status: 'ready', normalized, issues: [] },
    {
      rowNumber: 3,
      status: 'duplicate',
      normalized,
      issues: [{ code: 'duplicate_file_sku', field: 'sku' }],
    },
    {
      rowNumber: 4,
      status: 'invalid',
      normalized,
      issues: [{ code: 'invalid_number', field: 'price2' }],
    },
  ],
} as ProductImportPreview;

describe('ProductImportPreviewPanel', () => {
  it('shows every price and filters to the rows with problems', async () => {
    render(
      <ProductImportPreviewPanel
        preview={preview}
        confirmedRealData={false}
        dataMode="real"
        importing={false}
        completed={false}
        onImport={vi.fn()}
        onDownloadIssues={vi.fn()}
        onConfirmRealData={vi.fn()}
      />
    );
    const table = screen.getByRole('table');
    expect(within(table).getByRole('columnheader', { name: 'Price 3' })).toBeInTheDocument();
    expect(screen.getByTestId('data-import-preview-row-2')).toHaveTextContent('1250');

    await userEvent.click(screen.getByLabelText('Show only rows with problems (2)'));
    expect(screen.queryByTestId('data-import-preview-row-2')).toBeNull();
    expect(screen.getByTestId('data-import-preview-row-3')).toBeInTheDocument();
    expect(screen.getByTestId('data-import-preview-row-4')).toHaveTextContent(
      'Price 2: Number format is not valid'
    );
  });

  it('muestra aviso de propuesta fraccionada, permite filtrar propuestos, paginar más de 100 filas y alternar filas', async () => {
    const onToggleSellByFraction = vi.fn();
    const onDisableInferredFractions = vi.fn();
    const rows = Array.from({ length: 105 }, (_, index) => {
      const rowNumber = index + 2;
      const isInferred = rowNumber === 2 || rowNumber === 104;
      const hasWarning = rowNumber === 3;
      return {
        rowNumber,
        status: 'ready' as const,
        normalized: {
          ...normalized,
          name: `Producto ${rowNumber}`,
          sku: `sku-${rowNumber}`,
          unit: isInferred ? 'KG' : 'UND',
          sellByFraction: isInferred,
          sellByFractionSource: isInferred ? ('inferred' as const) : ('default' as const),
          fractionStep: isInferred ? 0.001 : null,
          fractionMinimum: isInferred ? 0.001 : null,
        },
        issues: hasWarning
          ? [{ code: 'decimal_stock_whole_unit' as const, field: 'stock' as const }]
          : [],
      };
    });
    const bigPreview = {
      dataMode: 'real',
      previewHash: 'b'.repeat(64),
      summary: { total: 105, ready: 105, duplicates: 0, invalid: 0 },
      rows,
    } as ProductImportPreview;

    render(
      <ProductImportPreviewPanel
        preview={bigPreview}
        confirmedRealData={false}
        dataMode="real"
        importing={false}
        completed={false}
        onImport={vi.fn()}
        onDownloadIssues={vi.fn()}
        onConfirmRealData={vi.fn()}
        onToggleSellByFraction={onToggleSellByFraction}
        onDisableInferredFractions={onDisableInferredFractions}
      />
    );

    // Warning-only row is counted in onlyIssues
    expect(screen.getByLabelText('Show only rows with problems (1)')).toBeInTheDocument();

    // Proposal banner appears with bulk disable action
    expect(screen.getByTestId('data-import-fraction-proposal-banner')).toBeInTheDocument();
    await userEvent.click(screen.getByTestId('data-import-disable-inferred-fractions'));
    expect(onDisableInferredFractions).toHaveBeenCalledOnce();

    // Filter to proposed rows shows row 2 and row 104
    await userEvent.click(screen.getByTestId('data-import-only-inferred-fractions'));
    expect(screen.getByTestId('data-import-preview-row-2')).toBeInTheDocument();
    expect(screen.getByTestId('data-import-preview-row-104')).toBeInTheDocument();
    expect(screen.queryByTestId('data-import-preview-row-3')).toBeNull();

    // Unfilter and paginate to page 2 to toggle row 104
    await userEvent.click(screen.getByTestId('data-import-only-inferred-fractions'));
    expect(screen.queryByTestId('data-import-preview-row-104')).toBeNull();
    await userEvent.click(screen.getByTestId('data-import-preview-next-page'));
    const row104 = screen.getByTestId('data-import-preview-row-104');
    await userEvent.click(within(row104).getByRole('checkbox'));
    expect(onToggleSellByFraction).toHaveBeenCalledWith(104, false);
  });

  it('deshabilita controles durante updating sin cambiar el botón de importar a Importando', () => {
    render(
      <ProductImportPreviewPanel
        preview={preview}
        confirmedRealData
        dataMode="real"
        importing={false}
        updating
        completed={false}
        onImport={vi.fn()}
        onDownloadIssues={vi.fn()}
        onConfirmRealData={vi.fn()}
        onToggleSellByFraction={vi.fn()}
      />
    );

    const importBtn = screen.getByRole('button', { name: 'Import 1 ready row' });
    expect(importBtn).toBeDisabled();
    expect(screen.queryByRole('button', { name: /Importing/ })).toBeNull();
  });
});
