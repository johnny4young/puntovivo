import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18next from 'i18next';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { render } from '@/test/utils';
import { DataImportPage } from './DataImportPage';

const mocks = vi.hoisted(() => ({
  previewMutate: vi.fn(),
  importMutate: vi.fn(),
  previewReset: vi.fn(),
  importReset: vi.fn(),
  invalidateProducts: vi.fn(),
  invalidateStock: vi.fn(),
  invalidateEntries: vi.fn(),
  invalidateReadiness: vi.fn(),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
  exportToCSV: vi.fn(),
  previewPending: false,
  importPending: false,
  previewFailNext: false,
}));

const preview = {
  dataMode: 'real' as const,
  previewHash: 'preview-hash',
  summary: { total: 3, ready: 1, duplicates: 1, invalid: 1 },
  rows: [
    {
      rowNumber: 2,
      status: 'ready' as const,
      normalized: {
        name: 'Launch coffee',
        sku: 'IMP-001',
        description: null,
        barcode: null,
        unit: null,
        unitId: null,
        price: 12.5,
        price2: 0,
        price3: 0,
        cost: 8,
        stock: 4,
        minStock: 1,
        taxName: null,
        taxRate: 19,
        vatRateId: null,
        tracksStock: true,
        tracksLots: false,
        sellByFraction: false,
        sellByFractionSource: 'default' as const,
        fractionStep: null,
        fractionMinimum: null,
      },
      issues: [],
    },
    {
      rowNumber: 3,
      status: 'invalid' as const,
      normalized: {
        name: 'Missing SKU',
        sku: '',
        description: null,
        barcode: null,
        unit: null,
        unitId: null,
        price: 0,
        price2: 0,
        price3: 0,
        cost: 0,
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
      },
      issues: [{ code: 'required' as const, field: 'sku' as const }],
    },
    {
      rowNumber: 4,
      status: 'duplicate' as const,
      normalized: {
        name: 'Repeated product',
        sku: 'imp-001',
        description: null,
        barcode: null,
        unit: null,
        unitId: null,
        price: 10,
        price2: 0,
        price3: 0,
        cost: 6,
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
      },
      issues: [{ code: 'duplicate_file_sku' as const, field: 'sku' as const }],
    },
  ],
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      products: { list: { invalidate: mocks.invalidateProducts } },
      customers: { list: { invalidate: vi.fn() } },
      providers: { list: { invalidate: vi.fn() } },
      customerLedger: {
        list: { invalidate: vi.fn() },
        getBalance: { invalidate: vi.fn() },
      },
      cashSessions: { registerAssignments: { invalidate: vi.fn() } },
      fiscalSettings: { getByCountry: { invalidate: vi.fn() } },
      inventory: {
        listStock: { invalidate: mocks.invalidateStock },
        listEntries: { invalidate: mocks.invalidateEntries },
      },
      setupReadiness: {
        get: { invalidate: mocks.invalidateReadiness },
        checkout: { invalidate: vi.fn() },
      },
    }),
    launchMigration: {
      previewProducts: {
        useMutation: (options: {
          onSuccess: (result: typeof preview) => void;
          onError?: (error: unknown) => void;
        }) => ({
          mutate: (input: unknown) => {
            mocks.previewMutate(input);
            if (mocks.previewFailNext) {
              mocks.previewFailNext = false;
              options.onError?.(new Error('Preview failed'));
              return;
            }
            options.onSuccess(preview);
          },
          isPending: mocks.previewPending,
          reset: mocks.previewReset,
        }),
      },
      importProducts: {
        useMutation: (options: { onSuccess: (result: unknown) => Promise<void> }) => ({
          mutate: (input: unknown) => {
            mocks.importMutate(input);
            void options.onSuccess({
              dataMode: 'real',
              importId: 'import-1',
              completedAt: '2026-07-15T12:00:00.000Z',
              summary: {
                total: 3,
                imported: 1,
                stockInitialized: 1,
                skipped: 1,
                invalid: 1,
                failed: 0,
                warnings: 0,
              },
              importedRows: [
                {
                  rowNumber: 2,
                  productId: 'product-1',
                  stockInitialized: true,
                  issues: [],
                },
              ],
              skippedRows: [
                {
                  rowNumber: 4,
                  issues: [{ code: 'duplicate_file_sku', field: 'sku' }],
                },
              ],
              failedRows: [],
            });
          },
          isPending: mocks.importPending,
          reset: mocks.importReset,
        }),
      },
      previewCustomers: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      previewProviders: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      importCustomers: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      importProviders: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      previewCustomerBalances: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      importCustomerBalances: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      previewOpeningCash: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      importOpeningCash: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      previewFiscalProfiles: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
      importFiscalProfiles: {
        useMutation: () => ({ mutate: vi.fn(), isPending: false, reset: vi.fn() }),
      },
    },
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: mocks.toastSuccess,
    error: mocks.toastError,
  }),
}));

vi.mock('@/services/export/exportService', () => ({
  exportToCSV: mocks.exportToCSV,
}));

describe(' through  DataImportPage', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    mocks.previewPending = false;
    mocks.importPending = false;
    mocks.previewFailNext = false;
    for (const invalidate of [
      mocks.invalidateProducts,
      mocks.invalidateStock,
      mocks.invalidateEntries,
      mocks.invalidateReadiness,
    ]) {
      invalidate.mockResolvedValue(undefined);
    }
    await i18next.changeLanguage('en');
    await i18next.loadNamespaces('dataImport');
  });

  it('maps, previews, imports, and refreshes launch catalog state', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Real business data/ }));

    const file = new File(
      [
        'Name,SKU,Price,Cost,Opening stock,Minimum stock,Tax rate\n',
        'Launch coffee,IMP-001,12.50,8,4,1,19\n',
        'Missing SKU,,0,0,0,0,0\n',
        'Repeated product,imp-001,10,6,0,0,0\n',
      ],
      'launch-products.csv',
      { type: 'text/csv' }
    );
    await user.upload(screen.getByLabelText('Choose CSV or Excel'), file);

    expect(await screen.findByText('launch-products.csv')).toBeInTheDocument();
    expect(screen.getByLabelText(/Product name/)).toHaveValue('Name');
    expect(screen.getByLabelText(/SKU/)).toHaveValue('SKU');
    expect(screen.getByLabelText('Opening stock')).toHaveValue('Opening stock');

    await user.click(screen.getByRole('button', { name: 'Validate and preview' }));
    expect(mocks.previewMutate).toHaveBeenCalledWith({
      dataMode: 'real',
      sourceName: 'launch-products.csv',
      decimalFormat: 'auto',
      rows: [
        {
          rowNumber: 2,
          values: {
            name: 'Launch coffee',
            sku: 'IMP-001',
            price: '12.50',
            cost: '8',
            stock: '4',
            minStock: '1',
            taxRate: '19',
          },
        },
        {
          rowNumber: 3,
          values: {
            name: 'Missing SKU',
            sku: '',
            price: '0',
            cost: '0',
            stock: '0',
            minStock: '0',
            taxRate: '0',
          },
        },
        {
          rowNumber: 4,
          values: {
            name: 'Repeated product',
            sku: 'imp-001',
            price: '10',
            cost: '6',
            stock: '0',
            minStock: '0',
            taxRate: '0',
          },
        },
      ],
    });

    const summary = screen.getByLabelText('Import validation summary');
    expect(within(summary).getByTestId('data-import-summary-ready')).toHaveTextContent('1');
    expect(screen.getByTestId('data-import-preview-row-3')).toHaveTextContent(
      'Required value is missing'
    );

    const importButton = screen.getByRole('button', { name: 'Import 1 ready row' });
    expect(importButton).toBeDisabled();
    await user.click(screen.getByLabelText(/I confirm that this file contains real business data/));
    await user.click(importButton);
    expect(mocks.importMutate).toHaveBeenCalledWith(
      expect.objectContaining({
        confirmedRealData: true,
        dataMode: 'real',
        previewHash: 'preview-hash',
      })
    );
    expect(await screen.findByTestId('data-import-report')).toHaveTextContent('Import complete');
    expect(screen.getByRole('button', { name: 'Import completed' })).toBeDisabled();
    await waitFor(() => {
      expect(mocks.invalidateProducts).toHaveBeenCalledOnce();
      expect(mocks.invalidateStock).toHaveBeenCalledOnce();
      expect(mocks.invalidateEntries).toHaveBeenCalledOnce();
      expect(mocks.invalidateReadiness).toHaveBeenCalledOnce();
    });
    expect(mocks.toastSuccess).toHaveBeenCalledWith({ title: '1 product imported' });

    await user.click(screen.getByRole('button', { name: 'Download issues' }));
    expect(mocks.exportToCSV).toHaveBeenLastCalledWith(
      [
        expect.objectContaining({
          row: 3,
          status: 'Invalid',
          issue: 'Required value is missing',
        }),
        expect.objectContaining({
          row: 4,
          status: 'Skipped',
          issue: 'SKU is repeated in this file',
        }),
      ],
      expect.any(Array),
      'puntovivo-launch-import-issues',
      { includeTimestamp: true }
    );

    await user.click(screen.getByRole('button', { name: 'Download report' }));
    expect(mocks.exportToCSV).toHaveBeenCalledWith(
      [
        expect.objectContaining({
          row: 2,
          status: 'Imported',
          sku: 'IMP-001',
          productId: 'product-1',
          stockInitialized: 'Yes',
        }),
        expect.objectContaining({
          row: 3,
          status: 'Invalid',
          sku: '',
          field: 'SKU',
          issue: 'Required value is missing',
        }),
        expect.objectContaining({
          row: 4,
          status: 'Skipped',
          sku: 'imp-001',
          issue: 'SKU is repeated in this file',
        }),
      ],
      expect.any(Array),
      'puntovivo-launch-import-import-1',
      { includeTimestamp: true }
    );
  });

  it('switches between isolated launch-migration workflows', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);

    expect(screen.queryByLabelText('Choose CSV or Excel')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Products and stock/ })).toBeDisabled();
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    expect(screen.getByRole('button', { name: /Products and stock/ })).toHaveAttribute(
      'aria-pressed',
      'true'
    );
    await user.click(screen.getByRole('button', { name: /Customers/ }));
    expect(screen.getByTestId('data-import-customers-workflow')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Customers/ })).toHaveAttribute(
      'aria-pressed',
      'true'
    );
    expect(screen.queryByLabelText('Number format')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /Customer receivables/ }));
    expect(screen.getByTestId('data-import-customerBalances-workflow')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Customer receivables/ })).toHaveAttribute(
      'aria-pressed',
      'true'
    );
    await user.click(screen.getByRole('button', { name: /Register opening cash/ }));
    expect(screen.getByTestId('data-import-openingCash-workflow')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Register opening cash/ })).toHaveAttribute(
      'aria-pressed',
      'true'
    );
    await user.click(screen.getByRole('button', { name: /Fiscal profile/ }));
    expect(screen.getByTestId('data-import-fiscalProfiles-workflow')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Fiscal profile/ })).toHaveAttribute(
      'aria-pressed',
      'true'
    );
  });

  it('clears a rejected file so the same filename can be selected again', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Real business data/ }));
    const input = screen.getByLabelText('Choose CSV or Excel') as HTMLInputElement;

    await user.upload(
      input,
      new File(['Name,SKU\n"unfinished,IMP-001'], 'launch-products.csv', { type: 'text/csv' })
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The CSV contains an unfinished or invalid quoted value.'
    );
    expect(input.value).toBe('');

    await user.upload(
      input,
      new File(['Name,SKU\nLaunch coffee,IMP-001'], 'launch-products.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('launch-products.csv')).toBeInTheDocument();
  });

  it('prevents replacing or resetting the source while a request is pending', async () => {
    const user = userEvent.setup();
    const view = render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Real business data/ }));
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Name,SKU\nLaunch coffee,IMP-001'], 'launch-products.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('launch-products.csv')).toBeInTheDocument();

    mocks.previewPending = true;
    view.rerender(<DataImportPage />);

    expect(screen.getByLabelText('Choose CSV or Excel')).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Paste cells' })).toBeDisabled();
    expect(screen.getByText('Choose CSV or Excel').closest('label')).toHaveAttribute(
      'aria-disabled',
      'true'
    );
    expect(screen.getByRole('button', { name: 'Start over' })).toBeDisabled();
    expect(screen.getByLabelText(/Product name/)).toBeDisabled();
    expect(screen.getByLabelText(/SKU/)).toHaveAttribute('aria-required', 'true');
    expect(screen.getByRole('button', { name: 'Validate and preview' })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Customers/ })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Suppliers/ })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Customer receivables/ })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Register opening cash/ })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Fiscal profile/ })).toBeDisabled();
    expect(screen.getByRole('radio', { name: /Demo data/ })).toBeDisabled();
    expect(screen.getByRole('radio', { name: /Real business data/ })).toBeDisabled();
  });

  it('keeps demo previews server-bound and removes every commit affordance', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    expect(screen.getByTestId('data-import-demo-boundary')).toHaveTextContent(
      'Preview-only boundary'
    );

    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Name,SKU\nFixture coffee,FIXTURE-123C'], 'fixture.csv', { type: 'text/csv' })
    );
    await user.click(screen.getByRole('button', { name: 'Validate and preview' }));

    expect(mocks.previewMutate).toHaveBeenCalledWith(
      expect.objectContaining({ dataMode: 'demo', sourceName: 'fixture.csv' })
    );
    expect(screen.getByTestId('data-import-demo-preview-only')).toHaveTextContent(
      'no row can be saved'
    );
    expect(screen.queryByRole('button', { name: /Import 1 ready row/ })).not.toBeInTheDocument();
    expect(mocks.importMutate).not.toHaveBeenCalled();
  });

  it('parses spreadsheet cells pasted directly from the clipboard and feeds column mapping and preview', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Real business data/ }));
    // Uploading a CSV file, switching to pasted cells, and re-selecting the same CSV file still fires onChange.
    const sameCsv = new File(['Name,SKU\nCoffee,CAF-9\n'], 'repeat.csv', { type: 'text/csv' });
    await user.upload(screen.getByLabelText('Choose CSV or Excel'), sameCsv);
    expect(await screen.findByText('repeat.csv')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /Paste cells/i }));

    // Invalid paste (header only, 0 data rows) preserves pasted text for correction;
    // valid paste closes the panel and feeds column mapping + preview.
    const pasteArea = screen.getByLabelText(/Spreadsheet cells/i);
    await user.click(pasteArea);
    await user.paste('Name\tSKU\tPrice\r\n');
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.getByLabelText(/Spreadsheet cells/i)).toHaveValue('Name\tSKU\tPrice\n');

    // Selecting all (Ctrl+A) and pasting valid cells replaces and auto-submits directly.
    const populatedArea = screen.getByLabelText<HTMLTextAreaElement>(/Spreadsheet cells/i);
    populatedArea.setSelectionRange(0, populatedArea.value.length);
    await user.paste('Name\tSKU\tPrice\r\nTubería 1/2"\tIMP-001\t12.50\r\n');

    expect(await screen.findByText('pasted-cells.tsv')).toBeInTheDocument();
    expect(screen.queryByLabelText(/Spreadsheet cells/i)).not.toBeInTheDocument();
    // Closing the paste panel hands focus to the next primary action instead of dropping it on body.
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Validate and preview' })).toHaveFocus()
    );
    await user.click(screen.getByRole('button', { name: 'Validate and preview' }));

    expect(mocks.previewMutate).toHaveBeenCalledWith(
      expect.objectContaining({
        dataMode: 'real',
        sourceName: 'pasted-cells.tsv',
        rows: [
          {
            rowNumber: 2,
            values: expect.objectContaining({
              name: 'Tubería 1/2"',
              sku: 'IMP-001',
              price: '12.50',
            }),
          },
        ],
      })
    );

    await user.upload(screen.getByLabelText('Choose CSV or Excel'), sameCsv);
    expect(await screen.findByText('repeat.csv')).toBeInTheDocument();
  });

  it('reinicia la confirmación real al cambiar venta fraccionada y revierte el cambio si falla la nueva vista previa', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Real business data/ }));

    const file = new File(
      ['Name,SKU,Price\nLaunch coffee,IMP-001,12.50\n'],
      'fraction-toggle.csv',
      {
        type: 'text/csv',
      }
    );
    await user.upload(screen.getByLabelText('Choose CSV or Excel'), file);
    await user.click(screen.getByRole('button', { name: 'Validate and preview' }));

    const confirmCheckbox = screen.getByLabelText(
      /I confirm that this file contains real business data/
    );
    await user.click(confirmCheckbox);
    expect(confirmCheckbox).toBeChecked();

    // Failing re-preview rolls back overrides and resets confirmation
    mocks.previewFailNext = true;
    const row2Toggle = within(screen.getByTestId('data-import-preview-row-2')).getByRole(
      'checkbox'
    );
    await user.click(row2Toggle);
    expect(confirmCheckbox).not.toBeChecked();
    expect(mocks.toastError).toHaveBeenCalledOnce();

    // Confirming and importing after rollback must send the original un-overridden rows
    await user.click(confirmCheckbox);
    await user.click(screen.getByRole('button', { name: 'Import 1 ready row' }));
    expect(mocks.importMutate).toHaveBeenCalledWith(
      expect.objectContaining({
        rows: [
          {
            rowNumber: 2,
            values: { name: 'Launch coffee', sku: 'IMP-001', price: '12.50' },
          },
        ],
      })
    );
  });
});
