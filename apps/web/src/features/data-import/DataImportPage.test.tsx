import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18next from 'i18next';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { render } from '@/test/utils';
import { DataImportPage } from './DataImportPage';
import type { SavedProductImportFormat } from './productImportProfiles';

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
  deleteFormatPending: false,
  savedFormats: [] as SavedProductImportFormat[],
  formatsQueryError: false,
  fetchSavedFormats: vi.fn(),
  setSavedFormatsData: vi.fn(),
  invalidateSavedFormats: vi.fn(),
  createFormatMutate: vi.fn(),
  updateFormatMutate: vi.fn(),
  deleteFormatMutate: vi.fn(),
  createFormatHandler: null as
    | null
    | ((
        input: unknown,
        options: { onSuccess?: (r: unknown) => void; onError?: (e: unknown) => void }
      ) => void),
  updateFormatHandler: null as
    | null
    | ((
        input: unknown,
        options: { onSuccess?: (r: unknown) => void; onError?: (e: unknown) => void }
      ) => void),
  deleteFormatHandler: null as
    | null
    | ((
        input: unknown,
        options: { onSuccess?: (r: unknown) => void; onError?: (e: unknown) => void }
      ) => void),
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
        price: 12.5,
        cost: 8,
        stock: 4,
        minStock: 1,
        taxRate: 19,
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
        price: 0,
        cost: 0,
        stock: 0,
        minStock: 0,
        taxRate: 0,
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
        price: 10,
        cost: 6,
        stock: 0,
        minStock: 0,
        taxRate: 0,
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
      launchMigration: {
        listProductImportFormats: {
          fetch: mocks.fetchSavedFormats,
          setData: (
            key: unknown,
            updater: (prev: { items: SavedProductImportFormat[] } | undefined) => {
              items: SavedProductImportFormat[];
            }
          ) => {
            mocks.setSavedFormatsData(key, updater);
            const next = updater({ items: mocks.savedFormats });
            mocks.savedFormats = next.items;
          },
          invalidate: mocks.invalidateSavedFormats,
        },
      },
    }),
    launchMigration: {
      listProductImportFormats: {
        useQuery: () => ({
          data: mocks.formatsQueryError ? undefined : { items: mocks.savedFormats },
          isSuccess: !mocks.formatsQueryError,
          isError: mocks.formatsQueryError,
          isLoading: false,
        }),
      },
      createProductImportFormat: {
        useMutation: (options: {
          onSuccess?: (result: unknown) => void;
          onError?: (error: unknown) => void;
        }) => ({
          mutate: (input: Record<string, unknown>) => {
            mocks.createFormatMutate(input);
            if (mocks.createFormatHandler) {
              mocks.createFormatHandler(input, options);
              return;
            }
            const format: SavedProductImportFormat = {
              id: `saved-${mocks.savedFormats.length + 1}`,
              name: String(input.name),
              signature: input.headers as string[],
              mapping: input.mapping as SavedProductImportFormat['mapping'],
              decimalFormat:
                (input.decimalFormat as SavedProductImportFormat['decimalFormat']) ?? 'auto',
              version: 0,
              createdAt: '2026-08-01T00:00:00.000Z',
              updatedAt: '2026-08-01T00:00:00.000Z',
            };
            options.onSuccess?.({ format, signatureConflicts: [] });
          },
          isPending: false,
          reset: vi.fn(),
        }),
      },
      updateProductImportFormat: {
        useMutation: (options: {
          onSuccess?: (result: unknown) => void;
          onError?: (error: unknown) => void;
        }) => ({
          mutate: (input: Record<string, unknown>) => {
            mocks.updateFormatMutate(input);
            if (mocks.updateFormatHandler) {
              mocks.updateFormatHandler(input, options);
              return;
            }
            const existing = mocks.savedFormats.find(item => item.id === input.id);
            if (!existing) return;
            const updated: SavedProductImportFormat = {
              ...existing,
              name: typeof input.name === 'string' ? input.name : existing.name,
              signature: Array.isArray(input.headers)
                ? (input.headers as string[])
                : existing.signature,
              mapping: (input.mapping as SavedProductImportFormat['mapping']) ?? existing.mapping,
              decimalFormat:
                (input.decimalFormat as SavedProductImportFormat['decimalFormat']) ??
                existing.decimalFormat,
              version: Number(input.version) + 1,
            };
            mocks.savedFormats = mocks.savedFormats.map(item =>
              item.id === updated.id ? updated : item
            );
            options.onSuccess?.({ format: updated, signatureConflicts: [] });
          },
          isPending: false,
          reset: vi.fn(),
        }),
      },
      deleteProductImportFormat: {
        useMutation: (options: {
          onSuccess?: (result: unknown) => void;
          onError?: (error: unknown) => void;
        }) => ({
          mutate: (input: { id: string }) => {
            mocks.deleteFormatMutate(input);
            if (mocks.deleteFormatHandler) {
              mocks.deleteFormatHandler(input, options);
              return;
            }
            mocks.savedFormats = mocks.savedFormats.filter(item => item.id !== input.id);
            options.onSuccess?.({ deleted: true, id: input.id });
          },
          isPending: mocks.deleteFormatPending,
          reset: vi.fn(),
        }),
      },
      previewProducts: {
        useMutation: (options: { onSuccess: (result: typeof preview) => void }) => ({
          mutate: (input: unknown) => {
            mocks.previewMutate(input);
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
    mocks.deleteFormatPending = false;
    mocks.savedFormats = [];
    mocks.formatsQueryError = false;
    mocks.createFormatHandler = null;
    mocks.updateFormatHandler = null;
    mocks.deleteFormatHandler = null;
    mocks.fetchSavedFormats.mockImplementation(() =>
      Promise.resolve({ items: mocks.savedFormats })
    );
    mocks.invalidateSavedFormats.mockResolvedValue(undefined);
    for (const invalidate of [
      mocks.invalidateProducts,
      mocks.invalidateStock,
      mocks.invalidateEntries,
      mocks.invalidateReadiness,
    ]) {
      invalidate.mockResolvedValue(undefined);
    }
    await i18next.changeLanguage('en');
    await i18next.loadNamespaces(['dataImport', 'dataImportFormats']);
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
    expect(await screen.findByTestId('data-import-openingCash-workflow')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Register opening cash/ })).toHaveAttribute(
      'aria-pressed',
      'true'
    );
    await user.click(screen.getByRole('button', { name: /Fiscal profile/ }));
    expect(await screen.findByTestId('data-import-fiscalProfiles-workflow')).toBeInTheDocument();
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

  it('guarda una asignación manual como formato, conserva vista previa y la autodetecta en el siguiente archivo', async () => {
    const user = userEvent.setup();
    const view = render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Real business data/ }));

    const customCsv = new File(
      [
        'Artículo;Ref interna;Precio público;Precio mayorista\n',
        'Café especial;REF-01;15000,50;13500,00\n',
      ],
      'custom.csv',
      { type: 'text/csv' }
    );
    await user.upload(screen.getByLabelText('Choose CSV or Excel'), customCsv);
    expect(await screen.findByText('custom.csv')).toBeInTheDocument();
    expect(mocks.fetchSavedFormats).toHaveBeenCalledWith(undefined, { staleTime: 0 });

    await user.selectOptions(screen.getByLabelText(/Product name/), 'Artículo');
    await user.selectOptions(screen.getByLabelText(/SKU/), 'Ref interna');
    await user.selectOptions(screen.getByLabelText('Sale price'), 'Precio público');
    await user.selectOptions(screen.getByLabelText('Price 2'), 'Precio mayorista');
    await user.selectOptions(screen.getByLabelText('Number format'), 'comma');

    // Run preview first and verify saving format keeps preview intact
    await user.click(screen.getByRole('button', { name: 'Validate and preview' }));
    expect(screen.getByTestId('data-import-summary-ready')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Save as format' }));
    await user.type(await screen.findByLabelText('Format name'), 'Tienda centro');
    await user.click(screen.getByRole('button', { name: 'Save format' }));

    expect(mocks.createFormatMutate).toHaveBeenCalledWith({
      name: 'Tienda centro',
      headers: ['Artículo', 'Ref interna', 'Precio público', 'Precio mayorista'],
      mapping: {
        name: 'Artículo',
        sku: 'Ref interna',
        price: 'Precio público',
        price2: 'Precio mayorista',
      },
      decimalFormat: 'comma',
    });
    expect(mocks.setSavedFormatsData).toHaveBeenCalled();
    view.rerender(<DataImportPage />);
    expect(screen.getByLabelText('Source format')).toHaveValue('saved:saved-1');
    expect(screen.getByTestId('data-import-summary-ready')).toBeInTheDocument();

    // Reset clears decimalFormat back to auto; uploading second file auto-detects saved format + comma
    await user.click(screen.getByRole('button', { name: 'Start over' }));
    const nextCsv = new File(
      [
        'ARTICULO;REF INTERNA;PRECIO PUBLICO;PRECIO MAYORISTA\n',
        'Té verde;REF-02;9000,00;8000,00\n',
      ],
      'next.csv',
      { type: 'text/csv' }
    );
    await user.upload(screen.getByLabelText('Choose CSV or Excel'), nextCsv);
    expect(await screen.findByText('next.csv')).toBeInTheDocument();
    expect(screen.getByLabelText('Source format')).toHaveValue('saved:saved-1');
    expect(screen.getByLabelText('Number format')).toHaveValue('comma');
    // Normalized casing ('ARTICULO' vs 'Artículo') keeps detected badge and does not mark dirty
    expect(screen.getByText('Saved format detected')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Update format' })).not.toBeInTheDocument();

    // Switching back to a built-in profile resets decimalFormat to auto
    await user.selectOptions(screen.getByLabelText('Source format'), 'generic');
    expect(screen.getByLabelText('Number format')).toHaveValue('auto');
  });

  it('falla en cerrado a genérico con aviso cuando falla la carga de formatos guardados', async () => {
    const user = userEvent.setup();
    mocks.fetchSavedFormats.mockRejectedValueOnce(new Error('network error'));
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));

    // Even a Mónica file must NOT auto-detect built-in when saved formats could not be loaded
    const monicaFile = new File(
      ['Código;Nombre del producto;Costo;Precio 1;Precio 2;Precio 3\nM-1;Café;100;200;180;160\n'],
      'monica.csv',
      { type: 'text/csv' }
    );
    await user.upload(screen.getByLabelText('Choose CSV or Excel'), monicaFile);
    expect(await screen.findByText('monica.csv')).toBeInTheDocument();
    expect(screen.getByLabelText('Source format')).toHaveValue('generic');
    expect(screen.getByTestId('data-import-mapping-warnings')).toHaveTextContent(
      'Saved formats could not be loaded'
    );
  });

  it('conserva versión base ante STALE_VERSION y no sobrescribe en un segundo intento', async () => {
    const user = userEvent.setup();
    mocks.savedFormats = [
      {
        id: 'fmt-stale',
        name: 'Sucursal Norte',
        signature: ['Artículo', 'Ref', 'Precio'],
        mapping: { name: 'Artículo', sku: 'Ref', price: 'Precio' },
        decimalFormat: 'auto',
        version: 2,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];
    mocks.updateFormatHandler = (_input, options) => {
      // Simulate another admin updated the mapping on server -> version bumped to 3
      mocks.savedFormats = [
        {
          ...mocks.savedFormats[0]!,
          mapping: { name: 'Artículo', sku: 'Ref', cost: 'Precio' },
          version: 3,
        },
      ];
      options.onError?.({ data: { errorCode: 'STALE_VERSION' }, message: 'Stale version' });
    };

    const view = render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Artículo;Ref;Precio\nCafé;R-1;5000\n'], 'norte.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('norte.csv')).toBeInTheDocument();

    await user.selectOptions(screen.getByLabelText('Number format'), 'dot');
    await user.click(screen.getByRole('button', { name: 'Update format' }));
    expect(mocks.updateFormatMutate).toHaveBeenNthCalledWith(
      1,
      expect.objectContaining({ id: 'fmt-stale', version: 2, decimalFormat: 'dot' })
    );

    // After invalidation updates cached version to 3 with changed mapping, second click STILL sends baseline version 2
    view.rerender(<DataImportPage />);
    await user.click(screen.getByRole('button', { name: 'Update format' }));
    expect(mocks.updateFormatMutate).toHaveBeenNthCalledWith(
      2,
      expect.objectContaining({ id: 'fmt-stale', version: 2, decimalFormat: 'dot' })
    );
  });

  it('conserva el archivo al cambiar a Formatos guardados, permite renombrar y deriva genérico al eliminar', async () => {
    const user = userEvent.setup();
    mocks.savedFormats = [
      {
        id: 'fmt-tab',
        name: 'Proveedor Sur',
        signature: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Ref' },
        decimalFormat: 'comma',
        version: 0,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];

    const view = render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Artículo;Ref\nCafé;S-1\n'], 'sur.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('sur.csv')).toBeInTheDocument();
    expect(screen.getByLabelText('Source format')).toHaveValue('saved:fmt-tab');

    // Switch to Saved formats tab and rename
    await user.click(screen.getByTestId('data-import-tab-formats'));
    expect(await screen.findByTestId('saved-import-formats-panel')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Rename' }));
    const renameInput = screen.getByLabelText('Format name');
    await user.clear(renameInput);
    await user.type(renameInput, 'Proveedor Sur v2');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(mocks.updateFormatMutate).toHaveBeenCalledWith({
      id: 'fmt-tab',
      version: 0,
      name: 'Proveedor Sur v2',
    });

    // Delete the currently selected format via ConfirmModal
    view.rerender(<DataImportPage />);
    await user.click(screen.getByRole('button', { name: 'Delete' }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }));
    expect(mocks.deleteFormatMutate).toHaveBeenCalledWith({ id: 'fmt-tab' });

    // Switch back to Import file tab: file and mapping stay intact, selection derived as generic
    view.rerender(<DataImportPage />);
    await user.click(screen.getByTestId('data-import-tab-import'));
    expect(screen.getByText('sur.csv')).toBeInTheDocument();
    expect(screen.getByLabelText('Source format')).toHaveValue('generic');
    expect(screen.getByLabelText(/Product name/)).toHaveValue('Artículo');
    expect(screen.getByLabelText(/SKU/)).toHaveValue('Ref');
  });

  it('recalcula la detección al eliminar un formato en conflicto y al eliminar el formato detectado estando en genérico', async () => {
    const user = userEvent.setup();
    mocks.savedFormats = [
      {
        id: 'fmt-a',
        name: 'Formato A',
        signature: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Ref' },
        decimalFormat: 'auto',
        version: 0,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
      {
        id: 'fmt-b',
        name: 'Formato B',
        signature: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Ref' },
        decimalFormat: 'auto',
        version: 0,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];

    const view = render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Artículo;Ref\nCafé;S-1\n'], 'ambiguous.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('ambiguous.csv')).toBeInTheDocument();
    expect(screen.getByLabelText('Source format')).toHaveValue('generic');
    expect(screen.getByTestId('data-import-mapping-warnings')).toHaveTextContent(
      'Formato A, Formato B'
    );

    // Delete Formato B in Saved formats tab -> ambiguity resolves cleanly without leaking saved:<id>
    await user.click(screen.getByTestId('data-import-tab-formats'));
    const formatBCard = await screen.findByTestId('saved-import-format-item-fmt-b');
    await user.click(within(formatBCard).getByRole('button', { name: 'Delete' }));
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }));

    view.rerender(<DataImportPage />);
    await user.click(screen.getByTestId('data-import-tab-import'));
    const warningsAfterFirstDelete = screen.queryByTestId('data-import-mapping-warnings');
    expect(warningsAfterFirstDelete?.textContent ?? '').not.toContain('saved:');
    expect(warningsAfterFirstDelete?.textContent ?? '').not.toContain('more than one format');

    // Delete remaining Formato A while profileId is still 'generic' -> unknownFormat warning appears
    await user.click(screen.getByTestId('data-import-tab-formats'));
    const formatACard = await screen.findByTestId('saved-import-format-item-fmt-a');
    await user.click(within(formatACard).getByRole('button', { name: 'Delete' }));
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }));

    view.rerender(<DataImportPage />);
    await user.click(screen.getByTestId('data-import-tab-import'));
    expect(screen.getByTestId('data-import-mapping-warnings')).toHaveTextContent(
      'We did not recognize the file format'
    );
  });

  it('invalida la lista y cierra los modales en SavedImportFormatsPanel ante STALE_VERSION, NOT_FOUND y cierre durante borrado', async () => {
    const user = userEvent.setup();
    mocks.savedFormats = [
      {
        id: 'fmt-panel',
        name: 'Sucursal Este',
        signature: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Ref' },
        decimalFormat: 'auto',
        version: 1,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];
    mocks.updateFormatHandler = (_input, options) => {
      options.onError?.({ data: { errorCode: 'STALE_VERSION' }, message: 'Stale version' });
    };

    const view = render(<DataImportPage />);
    await user.click(screen.getByTestId('data-import-tab-formats'));
    expect(await screen.findByTestId('saved-import-formats-panel')).toBeInTheDocument();

    // Rename fails with STALE_VERSION -> invalidates query and closes modal
    await user.click(screen.getByRole('button', { name: 'Rename' }));
    const renameInput = screen.getByLabelText('Format name');
    await user.clear(renameInput);
    await user.type(renameInput, 'Sucursal Este v2');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(mocks.invalidateSavedFormats).toHaveBeenCalledTimes(1);
    expect(screen.queryByLabelText('Format name')).not.toBeInTheDocument();

    // Delete fails with PRODUCT_IMPORT_FORMAT_NOT_FOUND -> invalidates query and closes modal
    mocks.deleteFormatHandler = (_input, options) => {
      options.onError?.({
        data: { errorCode: 'PRODUCT_IMPORT_FORMAT_NOT_FOUND' },
        message: 'Not found',
      });
    };
    await user.click(screen.getByRole('button', { name: 'Delete' }));
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }));
    expect(mocks.invalidateSavedFormats).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    // Pending delete blocks closing ConfirmModal and preserves the format name in the success toast
    let resolvePendingDelete: (() => Promise<void>) | null = null;
    mocks.deleteFormatHandler = (input, options) => {
      mocks.deleteFormatPending = true;
      resolvePendingDelete = async () => {
        mocks.deleteFormatPending = false;
        mocks.savedFormats = [];
        await options.onSuccess?.({ deleted: true, id: (input as { id: string }).id });
      };
    };

    await user.click(screen.getByRole('button', { name: 'Delete' }));
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }));
    view.rerender(<DataImportPage />);

    // Attempt to dismiss via Escape while pending -> dialog stays open
    await user.keyboard('{Escape}');
    expect(screen.getByRole('dialog')).toBeInTheDocument();

    await act(async () => {
      await resolvePendingDelete!();
    });
    view.rerender(<DataImportPage />);
    expect(mocks.toastSuccess).toHaveBeenCalledWith({
      title: 'Format “Sucursal Este” deleted',
    });
  });

  it('muestra el aviso de conflicto al actualizar un formato con encabezados solapados', async () => {
    const user = userEvent.setup();
    mocks.savedFormats = [
      {
        id: 'fmt-conflict-upd',
        name: 'Sucursal Oeste',
        signature: ['Artículo', 'Ref', 'Precio'],
        mapping: { name: 'Artículo', sku: 'Ref', price: 'Precio' },
        decimalFormat: 'auto',
        version: 0,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];
    mocks.updateFormatHandler = (input, options) => {
      const payload = input as {
        id: string;
        version: number;
        decimalFormat?: 'auto' | 'dot' | 'comma';
      };
      const updated: SavedProductImportFormat = {
        ...mocks.savedFormats[0]!,
        decimalFormat: payload.decimalFormat ?? 'auto',
        version: payload.version + 1,
      };
      mocks.savedFormats = [updated];
      options.onSuccess?.({
        format: updated,
        signatureConflicts: [{ kind: 'saved', id: 'other-fmt', name: 'Otro formato' }],
      });
    };

    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Artículo;Ref;Precio\nCafé;O-1;5000\n'], 'oeste.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('oeste.csv')).toBeInTheDocument();

    await user.selectOptions(screen.getByLabelText('Number format'), 'dot');
    await user.click(screen.getByRole('button', { name: 'Update format' }));

    expect(mocks.toastSuccess).toHaveBeenCalledWith({
      title:
        'Format “Sucursal Oeste” updated. Its headers overlap another format; review files matching both.',
    });
  });

  it('muestra error localizado y bloquea el guardado cuando se asigna una columna solo de símbolos o encabezados de más de 500 caracteres', async () => {
    const user = userEvent.setup();
    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));

    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Nombre,SKU,%\nCafe,S1,19\n'], 'symbols.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('symbols.csv')).toBeInTheDocument();

    // Open mapping selectors and map Tax rate to symbol-only column '%'
    await user.click(screen.getByRole('button', { name: 'Review mapping' }));
    await user.selectOptions(screen.getByLabelText('Tax rate'), '%');

    await user.click(screen.getByRole('button', { name: 'Save as format' }));
    const dialog = await screen.findByRole('dialog');
    const alert = within(dialog).getByRole('alert');
    expect(alert).toHaveTextContent(
      'Mapped columns must include at least one letter or number to save a format (%).'
    );
    expect(alert.textContent).not.toContain('Mapped headers must include');

    await user.type(within(dialog).getByLabelText('Format name'), 'Con porcentaje');
    expect(within(dialog).getByRole('button', { name: 'Save format' })).toBeDisabled();
    expect(mocks.createFormatMutate).not.toHaveBeenCalled();

    // Close modal and verify >500-char header is also blocked cleanly with localized message
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await user.click(screen.getByRole('button', { name: 'Start over' }));
    const longHeader = 'A'.repeat(501);
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File([`Nombre,SKU,${longHeader}\nCafe,S1,1\n`], 'long-header.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('long-header.csv')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Save as format' }));
    const longDialog = await screen.findByRole('dialog');
    expect(within(longDialog).getByRole('alert')).toHaveTextContent(
      'File headers cannot exceed 500 characters when saving a format.'
    );
    expect(within(longDialog).getByRole('button', { name: 'Save format' })).toBeDisabled();
    expect(mocks.createFormatMutate).not.toHaveBeenCalled();

    // Update format also blocks symbol-only mapped header with localized error toast
    await user.click(within(longDialog).getByRole('button', { name: 'Cancel' }));
    await user.click(screen.getByRole('button', { name: 'Start over' }));
    mocks.savedFormats = [
      {
        id: 'fmt-sym-upd',
        name: 'Formato con símbolo',
        signature: ['Nombre', 'SKU', '%'],
        mapping: { name: 'Nombre', sku: 'SKU' },
        decimalFormat: 'auto',
        version: 0,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Nombre,SKU,%\nCafe,S1,19\n'], 'symbols-upd.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('symbols-upd.csv')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Review mapping' }));
    await user.selectOptions(screen.getByLabelText('Tax rate'), '%');
    await user.click(screen.getByRole('button', { name: 'Update format' }));
    expect(mocks.updateFormatMutate).not.toHaveBeenCalled();
    expect(mocks.toastError).toHaveBeenCalledWith(
      expect.objectContaining({
        title: 'Could not update format',
        description:
          'Mapped columns must include at least one letter or number to save a format (%). Rename or unmap those columns before saving.',
      })
    );
  });

  it('invalida la lista de formatos guardados cuando actualizar desde el flujo falla con PRODUCT_IMPORT_FORMAT_NOT_FOUND', async () => {
    const user = userEvent.setup();
    mocks.savedFormats = [
      {
        id: 'fmt-deleted-remote',
        name: 'Sucursal Norte',
        signature: ['Artículo', 'Ref', 'Precio'],
        mapping: { name: 'Artículo', sku: 'Ref', price: 'Precio' },
        decimalFormat: 'auto',
        version: 1,
        createdAt: '2026-08-01T00:00:00.000Z',
        updatedAt: '2026-08-01T00:00:00.000Z',
      },
    ];
    mocks.updateFormatHandler = (_input, options) => {
      options.onError?.({
        data: { errorCode: 'PRODUCT_IMPORT_FORMAT_NOT_FOUND' },
        message: 'Not found',
      });
    };

    render(<DataImportPage />);
    await user.click(screen.getByRole('radio', { name: /Demo data/ }));
    await user.upload(
      screen.getByLabelText('Choose CSV or Excel'),
      new File(['Artículo;Ref;Precio\nCafé;N-1;5000\n'], 'norte.csv', { type: 'text/csv' })
    );
    expect(await screen.findByText('norte.csv')).toBeInTheDocument();

    await user.selectOptions(screen.getByLabelText('Number format'), 'dot');
    await user.click(screen.getByRole('button', { name: 'Update format' }));
    expect(mocks.invalidateSavedFormats).toHaveBeenCalledTimes(1);
  });
});
