import { FileSpreadsheet, LoaderCircle } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useToast } from '@/components/feedback/ToastProvider';
import { exportToCSV, type ExportColumn } from '@/services/export/exportService';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import {
  parseImportFile,
  ImportFileError,
  type ParsedImportFile,
  MAX_PRODUCT_IMPORT_ROWS,
} from './fileParser';
import { ImportSourcePanel } from './ImportSourcePanel';
import {
  hasRequiredProductMapping,
  mapProductImportRows,
  type ProductImportField,
  type ProductImportMapping,
} from './productImportMapping';
import {
  buildProductImportProfileMapping,
  detectProductImportProfile,
  type ProductImportProfileId,
} from './productImportProfiles';
import { ProductImportMappingPanel } from './ProductImportMappingPanel';
import { ProductImportPreviewPanel } from './ProductImportPreview';
import { ProductImportReportPanel } from './ProductImportReport';
import { buildProductImportReportRows } from './productImportReportRows';
import type { LaunchImportDataMode, ProductImportPreview, ProductImportReport } from './types';
import { Button } from '@/components/ui';
type DecimalFormat = 'auto' | 'dot' | 'comma';
interface IssueExportRow {
  row: number;
  status: string;
  sku: string;
  field: string;
  issue: string;
}
interface ReportExportRow {
  productId: string;
  stockInitialized: string;
}
const TEMPLATE_KEYS = [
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
  'sellByFraction',
] as const;

type MappedProductRow = ReturnType<typeof mapProductImportRows>[number];

function applyFractionOverrides(
  rows: MappedProductRow[],
  overrides: Record<number, boolean>
): MappedProductRow[] {
  if (Object.keys(overrides).length === 0) return rows;
  return rows.map(row => {
    const override = overrides[row.rowNumber];
    if (override === undefined) return row;
    return {
      ...row,
      values: {
        ...row.values,
        sellByFraction: override ? 'true' : 'false',
      },
    };
  });
}
interface ProductImportWorkflowProps {
  dataMode: LaunchImportDataMode;
  onBusyChange?: (busy: boolean) => void;
}
export function ProductImportWorkflow({ dataMode, onBusyChange }: ProductImportWorkflowProps) {
  const { t, i18n } = useTranslation(['dataImport', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<ParsedImportFile | null>(null);
  const [mapping, setMapping] = useState<ProductImportMapping | null>(null);
  const [profileId, setProfileId] = useState<ProductImportProfileId>('generic');
  const [detectedProfileId, setDetectedProfileId] = useState<ProductImportProfileId>('generic');
  const [decimalFormat, setDecimalFormat] = useState<DecimalFormat>('auto');
  const [preview, setPreview] = useState<ProductImportPreview | null>(null);
  const [report, setReport] = useState<ProductImportReport | null>(null);
  const [isParsing, setIsParsing] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [confirmedRealData, setConfirmedRealData] = useState(false);
  const [sellByFractionOverrides, setSellByFractionOverrides] = useState<Record<number, boolean>>(
    {}
  );
  const previousOverridesRef = useRef<Record<number, boolean> | null>(null);
  const mappedRows = useMemo(
    () => (file && mapping ? mapProductImportRows(file, mapping) : []),
    [file, mapping]
  );
  const effectiveRows = useMemo(
    () => applyFractionOverrides(mappedRows, sellByFractionOverrides),
    [mappedRows, sellByFractionOverrides]
  );
  const showPreviewError = onErrorToast(toast, t, {
    titleKey: 'dataImport:toast.previewError',
  });
  const previewMutation = trpc.launchMigration.previewProducts.useMutation({
    onSuccess: result => {
      previousOverridesRef.current = null;
      setPreview(result);
      setReport(null);
    },
    onError: error => {
      if (previousOverridesRef.current !== null) {
        setSellByFractionOverrides(previousOverridesRef.current);
        previousOverridesRef.current = null;
      }
      showPreviewError(error);
    },
  });
  const importMutation = trpc.launchMigration.importProducts.useMutation({
    onSuccess: async result => {
      setReport(result);
      await Promise.all([
        utils.products.list.invalidate(),
        utils.inventory.listStock.invalidate(),
        utils.inventory.listEntries.invalidate(),
        utils.setupReadiness.get.invalidate(),
      ]);
      toast.success({
        title: t('dataImport:toast.imported', {
          count: result.summary.imported,
        }),
      });
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'dataImport:toast.importError',
    }),
  });
  const isBusy = isParsing || previewMutation.isPending || importMutation.isPending;
  useEffect(() => {
    onBusyChange?.(isBusy);
    return () => onBusyChange?.(false);
  }, [isBusy, onBusyChange]);
  const invalidatePreview = () => {
    setPreview(null);
    setReport(null);
    setConfirmedRealData(false);
    setSellByFractionOverrides({});
    previousOverridesRef.current = null;
    previewMutation.reset();
    importMutation.reset();
  };
  const handleFile = async (selected: File) => {
    if (isBusy) return;
    setIsParsing(true);
    setFileError(null);
    invalidatePreview();
    try {
      const parsed = await parseImportFile(selected, { maxRows: MAX_PRODUCT_IMPORT_ROWS });
      const detected = detectProductImportProfile(parsed.headers);
      setFile(parsed);
      setDetectedProfileId(detected);
      setProfileId(detected);
      setMapping(buildProductImportProfileMapping(parsed.headers, detected));
    } catch (error) {
      setFile(null);
      setMapping(null);
      setProfileId('generic');
      setDetectedProfileId('generic');
      if (fileInputRef.current) fileInputRef.current.value = '';
      const code = error instanceof ImportFileError ? error.code : 'unsupported_file';
      setFileError(
        t(`dataImport:fileErrors.${code}`, {
          max: MAX_PRODUCT_IMPORT_ROWS.toLocaleString(i18n.language),
        })
      );
    } finally {
      setIsParsing(false);
    }
  };
  const handlePreview = () => {
    if (!file || !mapping || !hasRequiredProductMapping(mapping)) return;
    previousOverridesRef.current = null;
    previewMutation.mutate({
      dataMode,
      sourceName: file.sourceName,
      decimalFormat,
      rows: effectiveRows,
    });
  };
  const submitFractionOverrides = (nextOverrides: Record<number, boolean>) => {
    if (!file || !mapping || !hasRequiredProductMapping(mapping) || isBusy) return;
    previousOverridesRef.current = sellByFractionOverrides;
    setSellByFractionOverrides(nextOverrides);
    setConfirmedRealData(false);
    previewMutation.mutate({
      dataMode,
      sourceName: file.sourceName,
      decimalFormat,
      rows: applyFractionOverrides(mappedRows, nextOverrides),
    });
  };
  const handleToggleSellByFraction = (rowNumber: number, sellByFraction: boolean) => {
    submitFractionOverrides({ ...sellByFractionOverrides, [rowNumber]: sellByFraction });
  };
  const handleDisableInferredFractions = () => {
    if (!preview) return;
    const nextOverrides: Record<number, boolean> = { ...sellByFractionOverrides };
    for (const row of preview.rows) {
      if (row.normalized.sellByFraction && row.normalized.sellByFractionSource === 'inferred') {
        nextOverrides[row.rowNumber] = false;
      }
    }
    submitFractionOverrides(nextOverrides);
  };
  const handleImport = () => {
    if (!file || !preview || dataMode !== 'real' || !confirmedRealData) return;
    importMutation.mutate({
      confirmedRealData: true,
      dataMode,
      sourceName: file.sourceName,
      decimalFormat,
      rows: effectiveRows,
      previewHash: preview.previewHash,
    });
  };
  const buildIssueRows = (): IssueExportRow[] => {
    if (!preview) return [];
    if (report) {
      return buildProductImportReportRows(preview, report)
        .filter(row => row.issue !== null)
        .map(row => ({
          row: row.rowNumber,
          status: t(`dataImport:report.statuses.${row.status}`),
          sku: row.sku,
          field: t(`dataImport:fields.${row.issue!.field}`),
          issue: t(`dataImport:issues.${row.issue!.code}`),
        }));
    }
    const rows = preview.rows.flatMap(row =>
      row.issues.map(issue => ({
        row: row.rowNumber,
        status: t(`dataImport:statuses.${row.status}`),
        sku: row.normalized.sku,
        field: t(`dataImport:fields.${issue.field}`),
        issue: t(`dataImport:issues.${issue.code}`),
      }))
    );
    return rows;
  };
  const handleDownloadIssues = () => {
    const columns: ExportColumn<IssueExportRow>[] = [
      {
        key: 'row',
        header: t('dataImport:table.row'),
      },
      {
        key: 'status',
        header: t('dataImport:table.status'),
      },
      {
        key: 'sku',
        header: t('dataImport:fields.sku'),
      },
      {
        key: 'field',
        header: t('dataImport:table.field'),
      },
      {
        key: 'issue',
        header: t('dataImport:table.issues'),
      },
    ];
    exportToCSV(buildIssueRows(), columns, 'puntovivo-launch-import-issues', {
      includeTimestamp: true,
    });
  };
  const handleDownloadReport = () => {
    if (!preview || !report) return;
    const rows: Array<IssueExportRow & ReportExportRow> = buildProductImportReportRows(
      preview,
      report
    ).map(row => ({
      row: row.rowNumber,
      status: t(`dataImport:report.statuses.${row.status}`),
      sku: row.sku,
      productId: row.productId,
      stockInitialized:
        row.stockInitialized === null
          ? ''
          : t(`dataImport:report.boolean.${row.stockInitialized ? 'yes' : 'no'}`),
      field: row.issue ? t(`dataImport:fields.${row.issue.field}`) : '',
      issue: row.issue ? t(`dataImport:issues.${row.issue.code}`) : '',
    }));
    const columns: ExportColumn<IssueExportRow & ReportExportRow>[] = [
      {
        key: 'row',
        header: t('dataImport:table.row'),
      },
      {
        key: 'status',
        header: t('dataImport:table.status'),
      },
      {
        key: 'sku',
        header: t('dataImport:fields.sku'),
      },
      {
        key: 'productId',
        header: t('dataImport:report.productId'),
      },
      {
        key: 'stockInitialized',
        header: t('dataImport:report.stockRecorded'),
      },
      {
        key: 'field',
        header: t('dataImport:table.field'),
      },
      {
        key: 'issue',
        header: t('dataImport:table.issues'),
      },
    ];
    exportToCSV(rows, columns, `puntovivo-launch-import-${report.importId}`, {
      includeTimestamp: true,
    });
  };
  const handleDownloadTemplate = () => {
    const columns: ExportColumn<Record<string, string>>[] = TEMPLATE_KEYS.map(key => ({
      key,
      header: t(`dataImport:fields.${key}`),
    }));
    exportToCSV(
      [
        {
          name: t('dataImport:template.sampleName'),
          sku: 'SKU-001',
          description: t('dataImport:template.sampleDescription'),
          barcode: '7701234567897',
          price: '12500',
          price2: '11800',
          price3: '11000',
          cost: '8000',
          unit: 'UND',
          stock: '24',
          minStock: '5',
          taxName: 'IVA 19%',
          taxRate: '19',
          tracksStock: t('dataImport:boolean.yes'),
          tracksLots: t('dataImport:boolean.no'),
          sellByFraction: t('dataImport:boolean.no'),
        },
      ],
      columns,
      'puntovivo-products-template',
      {
        includeTimestamp: false,
      }
    );
  };
  const handleReset = () => {
    if (isBusy) return;
    setFile(null);
    setMapping(null);
    setProfileId('generic');
    setDetectedProfileId('generic');
    setFileError(null);
    invalidatePreview();
    if (fileInputRef.current) fileInputRef.current.value = '';
  };
  const canPreview = Boolean(file && mapping && hasRequiredProductMapping(mapping));
  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-end gap-3">
        <p className="text-sm text-secondary-600">{t('dataImport:template.hint')}</p>
        <Button type="button" onClick={handleDownloadTemplate} variant="outline">
          <FileSpreadsheet className="h-4 w-4" aria-hidden="true" />
          {t('dataImport:actions.downloadTemplate')}
        </Button>
      </div>

      <ImportSourcePanel
        file={file}
        fileError={fileError}
        inputRef={fileInputRef}
        isBusy={isBusy}
        isParsing={isParsing}
        onFile={selected => void handleFile(selected)}
        onReset={handleReset}
        maxRows={MAX_PRODUCT_IMPORT_ROWS}
      />

      {file && mapping ? (
        <>
          <ProductImportMappingPanel
            key={`${file.sourceName}:${file.headers.join('|')}`}
            headers={file.headers}
            mapping={mapping}
            decimalFormat={decimalFormat}
            profileId={profileId}
            detectedProfileId={detectedProfileId}
            disabled={isBusy}
            onMappingChange={(field: ProductImportField, source: string) => {
              setMapping(current =>
                current
                  ? {
                      ...current,
                      [field]: source,
                    }
                  : current
              );
              invalidatePreview();
            }}
            onDecimalFormatChange={value => {
              setDecimalFormat(value);
              invalidatePreview();
            }}
            onProfileChange={value => {
              setProfileId(value);
              setMapping(buildProductImportProfileMapping(file.headers, value));
              invalidatePreview();
            }}
          />
          <div className="flex justify-end">
            <Button
              type="button"
              disabled={!canPreview || isBusy}
              onClick={handlePreview}
              variant="primary"
              data-import-primary-action
            >
              {previewMutation.isPending ? (
                <LoaderCircle className="h-4 w-4 animate-spin" aria-hidden="true" />
              ) : null}
              {t('dataImport:actions.preview')}
            </Button>
          </div>
        </>
      ) : null}

      {preview ? (
        <ProductImportPreviewPanel
          preview={preview}
          confirmedRealData={confirmedRealData}
          dataMode={dataMode}
          importing={importMutation.isPending}
          updating={previewMutation.isPending}
          completed={Boolean(report)}
          onImport={handleImport}
          onDownloadIssues={handleDownloadIssues}
          onConfirmRealData={setConfirmedRealData}
          onToggleSellByFraction={handleToggleSellByFraction}
          onDisableInferredFractions={handleDisableInferredFractions}
        />
      ) : null}

      {report ? (
        <ProductImportReportPanel report={report} onDownloadReport={handleDownloadReport} />
      ) : null}
    </div>
  );
}
