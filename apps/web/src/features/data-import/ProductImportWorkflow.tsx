import {
  MAX_IMPORT_HEADER_LENGTH,
  normalizeProductImportFormatName,
  sanitizeProductImportMapping,
  validateProductImportFormatForSave,
  type PartialProductImportMapping,
} from '@puntovivo/shared/product-import';
import { FileSpreadsheet, LoaderCircle } from 'lucide-react';
import { lazy, Suspense, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';

import { useToast } from '@/components/feedback/ToastProvider';
import { ConfirmModal } from '@/components/form-controls/Modal';
import { Button } from '@/components/ui';
import { onErrorToast } from '@/lib/mutationHelpers';
import { extractServerErrorCode } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { exportToCSV, type ExportColumn } from '@/services/export/exportService';
import {
  ImportFileError,
  MAX_PRODUCT_IMPORT_ROWS,
  parseImportFile,
  type ParsedImportFile,
} from './fileParser';
import { ImportSourcePanel } from './ImportSourcePanel';
import {
  hasRequiredProductMapping,
  mapProductImportRows,
  PRODUCT_IMPORT_FIELDS,
  type ProductImportField,
  type ProductImportMapping,
} from './productImportMapping';
import { ProductImportMappingPanel } from './ProductImportMappingPanel';
import { ProductImportPreviewPanel } from './ProductImportPreview';
import {
  buildProductImportProfileMapping,
  detectProductImportProfileDetailed,
  parseSavedFormatSelection,
  toSavedFormatSelection,
  type ProductImportFormatSelection,
  type SavedProductImportFormat,
} from './productImportProfiles';
import { ProductImportReportPanel } from './ProductImportReport';
import { buildProductImportReportRows } from './productImportReportRows';
import type {
  ImportDecimalFormat,
  LaunchImportDataMode,
  ProductImportPreview,
  ProductImportReport,
} from './types';

const SaveImportFormatModal = lazy(() =>
  import('./SaveImportFormatModal').then(module => ({ default: module.SaveImportFormatModal }))
);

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

interface SavedFormatSnapshot {
  mapping: PartialProductImportMapping;
  signature: string[];
  decimalFormat: ImportDecimalFormat;
}

interface MappingBaseline {
  selection: ProductImportFormatSelection;
  mapping: ProductImportMapping;
  decimalFormat: ImportDecimalFormat;
  version?: number | undefined;
  savedSnapshot?: SavedFormatSnapshot | undefined;
}

interface ProductImportWorkflowProps {
  dataMode: LaunchImportDataMode;
  onBusyChange?: (busy: boolean) => void;
}

const TEMPLATE_KEYS = PRODUCT_IMPORT_FIELDS;

function mappingsEqual(left: ProductImportMapping, right: ProductImportMapping): boolean {
  return PRODUCT_IMPORT_FIELDS.every(field => left[field] === right[field]);
}

function sameSavedSnapshot(
  snapshot: SavedFormatSnapshot,
  format: SavedProductImportFormat
): boolean {
  return (
    snapshot.decimalFormat === format.decimalFormat &&
    snapshot.signature.length === format.signature.length &&
    snapshot.signature.every((header, index) => header === format.signature[index]) &&
    PRODUCT_IMPORT_FIELDS.every(
      field => (snapshot.mapping[field] ?? '') === (format.mapping[field] ?? '')
    )
  );
}

function upsertSortedFormat(
  items: readonly SavedProductImportFormat[],
  format: SavedProductImportFormat
): SavedProductImportFormat[] {
  const next = items.filter(item => item.id !== format.id);
  next.push(format);
  return next.sort((left, right) =>
    normalizeProductImportFormatName(left.name).localeCompare(
      normalizeProductImportFormatName(right.name),
      'en-US'
    )
  );
}

function toRequiredFormatMapping(
  mapping: ProductImportMapping
): PartialProductImportMapping & { name: string; sku: string } {
  const sanitized = sanitizeProductImportMapping(mapping);
  return {
    ...sanitized,
    name: sanitized.name ?? '',
    sku: sanitized.sku ?? '',
  };
}

export function ProductImportWorkflow({ dataMode, onBusyChange }: ProductImportWorkflowProps) {
  const { t, i18n } = useTranslation(['dataImport', 'dataImportFormats', 'errors', 'common']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const fileInputRef = useRef<HTMLInputElement>(null);

  const listQuery = trpc.launchMigration.listProductImportFormats.useQuery();
  const savedFormats = useMemo(() => listQuery.data?.items ?? [], [listQuery.data?.items]);

  const [file, setFile] = useState<ParsedImportFile | null>(null);
  const [mapping, setMapping] = useState<ProductImportMapping | null>(null);
  const [profileId, setProfileId] = useState<ProductImportFormatSelection>('generic');
  const [detectedProfileId, setDetectedProfileId] =
    useState<ProductImportFormatSelection>('generic');
  const [detectionStatus, setDetectionStatus] = useState<'matched' | 'none' | 'ambiguous'>('none');
  const [ambiguousMatchIds, setAmbiguousMatchIds] = useState<
    Array<Exclude<ProductImportFormatSelection, 'generic'>>
  >([]);
  const [formatsLoadError, setFormatsLoadError] = useState(false);
  const [decimalFormat, setDecimalFormat] = useState<ImportDecimalFormat>('auto');
  const [baseline, setBaseline] = useState<MappingBaseline | null>(null);
  const [preview, setPreview] = useState<ProductImportPreview | null>(null);
  const [report, setReport] = useState<ProductImportReport | null>(null);
  const [isParsing, setIsParsing] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [confirmedRealData, setConfirmedRealData] = useState(false);
  const [saveModalOpen, setSaveModalOpen] = useState(false);
  const [missingUpdateColumns, setMissingUpdateColumns] = useState<string[] | null>(null);

  // Re-derive live detection from current saved formats so deletions or edits on the management tab
  // never leave stale ambiguity IDs or suppress unknown-format warnings.
  const selectedSavedId = parseSavedFormatSelection(profileId);
  const selectedSavedFormat =
    selectedSavedId !== null
      ? (savedFormats.find(item => item.id === selectedSavedId) ?? null)
      : null;
  const selectedFormatDeleted =
    selectedSavedId !== null && listQuery.isSuccess && selectedSavedFormat === null;

  const liveDetection = useMemo(
    () =>
      file && listQuery.isSuccess && !formatsLoadError
        ? detectProductImportProfileDetailed(file.headers, savedFormats)
        : null,
    [file, listQuery.isSuccess, formatsLoadError, savedFormats]
  );

  const effectiveProfileId: ProductImportFormatSelection = selectedFormatDeleted
    ? 'generic'
    : profileId;
  const effectiveDetectedProfileId: ProductImportFormatSelection = liveDetection
    ? liveDetection.selection
    : selectedFormatDeleted
      ? 'generic'
      : detectedProfileId;
  const effectiveDetectionStatus: 'matched' | 'none' | 'ambiguous' = liveDetection
    ? liveDetection.status
    : selectedFormatDeleted
      ? 'none'
      : detectionStatus;
  const effectiveAmbiguousMatchIds = useMemo(
    () =>
      liveDetection
        ? liveDetection.status === 'ambiguous'
          ? liveDetection.matchedIds
          : []
        : selectedFormatDeleted
          ? []
          : ambiguousMatchIds,
    [liveDetection, selectedFormatDeleted, ambiguousMatchIds]
  );

  const hasUnsavedChanges = Boolean(
    file &&
    mapping &&
    baseline &&
    (!mappingsEqual(mapping, baseline.mapping) || decimalFormat !== baseline.decimalFormat)
  );

  const saveValidationMessages = useMemo(() => {
    if (!file || !mapping) return [];
    return validateProductImportFormatForSave(file.headers, mapping).map(issue =>
      issue.code === 'symbol_only_mapped_header'
        ? t('dataImportFormats:saveValidation.symbolOnlyMappedHeader', {
            headers: issue.headers.join(', '),
          })
        : t('dataImportFormats:saveValidation.headerTooLong', {
            max: MAX_IMPORT_HEADER_LENGTH,
          })
    );
  }, [file, mapping, t]);

  const ambiguousMatchNames = useMemo(
    () =>
      effectiveAmbiguousMatchIds.flatMap(id => {
        const savedId = parseSavedFormatSelection(id);
        if (savedId !== null) {
          const found = savedFormats.find(item => item.id === savedId);
          return found ? [found.name] : [];
        }
        return [t(`dataImport:profiles.options.${id}`)];
      }),
    [effectiveAmbiguousMatchIds, savedFormats, t]
  );

  const mappedRows = useMemo(
    () => (file && mapping ? mapProductImportRows(file, mapping) : []),
    [file, mapping]
  );

  const previewMutation = trpc.launchMigration.previewProducts.useMutation({
    onSuccess: result => {
      setPreview(result);
      setReport(null);
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'dataImport:toast.previewError',
    }),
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

  const applySavedFormatResult = (
    format: SavedProductImportFormat,
    signatureConflictsCount: number,
    mode: 'create' | 'update'
  ) => {
    const nextFormats = upsertSortedFormat(savedFormats, format);
    utils.launchMigration.listProductImportFormats.setData(undefined, previous => ({
      items: upsertSortedFormat(previous?.items ?? savedFormats, format),
    }));

    const selection = toSavedFormatSelection(format.id);
    if (file && mapping) {
      const detection = detectProductImportProfileDetailed(file.headers, nextFormats);
      setDetectedProfileId(detection.selection);
      setDetectionStatus(detection.status);
      setAmbiguousMatchIds(detection.status === 'ambiguous' ? detection.matchedIds : []);
      setFormatsLoadError(false);
      setProfileId(selection);
      setBaseline({
        selection,
        mapping,
        decimalFormat,
        version: format.version,
        savedSnapshot: {
          mapping: format.mapping,
          signature: format.signature,
          decimalFormat: format.decimalFormat,
        },
      });
    }

    if (mode === 'create' && signatureConflictsCount > 0) {
      toast.success({
        title: t('dataImportFormats:toast.savedWithConflict', { name: format.name }),
      });
    } else if (mode === 'create') {
      toast.success({
        title: t('dataImportFormats:toast.saved', { name: format.name }),
      });
    } else if (signatureConflictsCount > 0) {
      toast.success({
        title: t('dataImportFormats:toast.updatedWithConflict', { name: format.name }),
      });
    } else {
      toast.success({
        title: t('dataImportFormats:toast.updated', { name: format.name }),
      });
    }

    void utils.launchMigration.listProductImportFormats.invalidate();
  };

  const createFormatMutation = trpc.launchMigration.createProductImportFormat.useMutation({
    onSuccess: result => {
      setSaveModalOpen(false);
      applySavedFormatResult(result.format, result.signatureConflicts.length, 'create');
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'dataImportFormats:toast.saveError',
    }),
  });

  const updateFormatMutation = trpc.launchMigration.updateProductImportFormat.useMutation({
    onSuccess: result => {
      setMissingUpdateColumns(null);
      applySavedFormatResult(result.format, result.signatureConflicts.length, 'update');
    },
    onError: error => {
      setMissingUpdateColumns(null);
      const code = extractServerErrorCode(error);
      if (code === 'STALE_VERSION' || code === 'PRODUCT_IMPORT_FORMAT_NOT_FOUND') {
        void utils.launchMigration.listProductImportFormats.invalidate();
      }
      onErrorToast(toast, t, {
        titleKey: 'dataImportFormats:toast.updateError',
      })(error);
    },
  });

  const isBusy =
    isParsing ||
    previewMutation.isPending ||
    importMutation.isPending ||
    createFormatMutation.isPending ||
    updateFormatMutation.isPending;

  useEffect(() => {
    onBusyChange?.(isBusy);
    return () => onBusyChange?.(false);
  }, [isBusy, onBusyChange]);

  const invalidatePreview = () => {
    setPreview(null);
    setReport(null);
    setConfirmedRealData(false);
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
      let freshFormats: SavedProductImportFormat[] | null = null;
      try {
        const fetched = await utils.launchMigration.listProductImportFormats.fetch(undefined, {
          staleTime: 0,
        });
        freshFormats = fetched.items;
      } catch {
        freshFormats = null;
      }

      if (freshFormats === null) {
        const nextMapping = buildProductImportProfileMapping(parsed.headers, 'generic', []);
        setFile(parsed);
        setFormatsLoadError(true);
        setDetectionStatus('none');
        setAmbiguousMatchIds([]);
        setDetectedProfileId('generic');
        setProfileId('generic');
        setDecimalFormat('auto');
        setMapping(nextMapping);
        setBaseline({
          selection: 'generic',
          mapping: nextMapping,
          decimalFormat: 'auto',
        });
      } else {
        const detection = detectProductImportProfileDetailed(parsed.headers, freshFormats);
        const matchedSavedId = parseSavedFormatSelection(detection.selection);
        const matchedSaved =
          matchedSavedId !== null
            ? (freshFormats.find(item => item.id === matchedSavedId) ?? null)
            : null;
        const nextMapping = buildProductImportProfileMapping(
          parsed.headers,
          detection.selection,
          freshFormats
        );
        const nextDecimal: ImportDecimalFormat = matchedSaved ? matchedSaved.decimalFormat : 'auto';
        setFile(parsed);
        setFormatsLoadError(false);
        setDetectionStatus(detection.status);
        setAmbiguousMatchIds(detection.status === 'ambiguous' ? detection.matchedIds : []);
        setDetectedProfileId(detection.selection);
        setProfileId(detection.selection);
        setDecimalFormat(nextDecimal);
        setMapping(nextMapping);
        setBaseline({
          selection: detection.selection,
          mapping: nextMapping,
          decimalFormat: nextDecimal,
          ...(matchedSaved
            ? {
                version: matchedSaved.version,
                savedSnapshot: {
                  mapping: matchedSaved.mapping,
                  signature: matchedSaved.signature,
                  decimalFormat: matchedSaved.decimalFormat,
                },
              }
            : {}),
        });
      }
    } catch (error) {
      setFile(null);
      setMapping(null);
      setProfileId('generic');
      setDetectedProfileId('generic');
      setDetectionStatus('none');
      setAmbiguousMatchIds([]);
      setFormatsLoadError(false);
      setDecimalFormat('auto');
      setBaseline(null);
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

  const handleSaveAsFormat = (name: string) => {
    if (!file || !mapping || !hasRequiredProductMapping(mapping)) return;
    if (saveValidationMessages.length > 0) {
      toast.error({
        title: t('dataImportFormats:toast.saveError'),
        description: saveValidationMessages.join(' '),
      });
      return;
    }
    createFormatMutation.mutate({
      name,
      headers: file.headers,
      mapping: toRequiredFormatMapping(mapping),
      decimalFormat,
    });
  };

  const executeUpdateSelectedFormat = () => {
    if (!file || !mapping || !selectedSavedFormat || !hasRequiredProductMapping(mapping)) return;
    // Adopt a newer version only when mapping/signature/decimalFormat are unchanged (e.g. rename).
    const submitVersion =
      baseline?.version !== undefined
        ? baseline.savedSnapshot && sameSavedSnapshot(baseline.savedSnapshot, selectedSavedFormat)
          ? selectedSavedFormat.version
          : baseline.version
        : selectedSavedFormat.version;

    updateFormatMutation.mutate({
      id: selectedSavedFormat.id,
      version: submitVersion,
      headers: file.headers,
      mapping: toRequiredFormatMapping(mapping),
      decimalFormat,
    });
  };

  const handleRequestUpdateFormat = () => {
    if (!file || !mapping || !selectedSavedFormat || !hasRequiredProductMapping(mapping)) return;
    if (saveValidationMessages.length > 0) {
      toast.error({
        title: t('dataImportFormats:toast.updateError'),
        description: saveValidationMessages.join(' '),
      });
      return;
    }
    const projected = buildProductImportProfileMapping(
      file.headers,
      toSavedFormatSelection(selectedSavedFormat.id),
      savedFormats
    );
    const missing = PRODUCT_IMPORT_FIELDS.flatMap(field => {
      const savedHeader = selectedSavedFormat.mapping[field];
      return savedHeader && !projected[field] ? [savedHeader] : [];
    });
    const uniqueMissing = Array.from(new Set(missing));
    if (uniqueMissing.length > 0) {
      setMissingUpdateColumns(uniqueMissing);
      return;
    }
    executeUpdateSelectedFormat();
  };

  const handlePreview = () => {
    if (!file || !mapping || !hasRequiredProductMapping(mapping)) return;
    previewMutation.mutate({
      dataMode,
      sourceName: file.sourceName,
      decimalFormat,
      rows: mappedRows,
    });
  };

  const handleImport = () => {
    if (!file || !preview || dataMode !== 'real' || !confirmedRealData) return;
    importMutation.mutate({
      confirmedRealData: true,
      dataMode,
      sourceName: file.sourceName,
      decimalFormat,
      rows: mappedRows,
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
    return preview.rows.flatMap(row =>
      row.issues.map(issue => ({
        row: row.rowNumber,
        status: t(`dataImport:statuses.${row.status}`),
        sku: row.normalized.sku,
        field: t(`dataImport:fields.${issue.field}`),
        issue: t(`dataImport:issues.${issue.code}`),
      }))
    );
  };

  const handleDownloadIssues = () => {
    const columns: ExportColumn<IssueExportRow>[] = [
      { key: 'row', header: t('dataImport:table.row') },
      { key: 'status', header: t('dataImport:table.status') },
      { key: 'sku', header: t('dataImport:fields.sku') },
      { key: 'field', header: t('dataImport:table.field') },
      { key: 'issue', header: t('dataImport:table.issues') },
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
      { key: 'row', header: t('dataImport:table.row') },
      { key: 'status', header: t('dataImport:table.status') },
      { key: 'sku', header: t('dataImport:fields.sku') },
      { key: 'productId', header: t('dataImport:report.productId') },
      { key: 'stockInitialized', header: t('dataImport:report.stockRecorded') },
      { key: 'field', header: t('dataImport:table.field') },
      { key: 'issue', header: t('dataImport:table.issues') },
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
        },
      ],
      columns,
      'puntovivo-products-template',
      { includeTimestamp: false }
    );
  };

  const handleReset = () => {
    if (isBusy) return;
    setFile(null);
    setMapping(null);
    setProfileId('generic');
    setDetectedProfileId('generic');
    setDetectionStatus('none');
    setAmbiguousMatchIds([]);
    setFormatsLoadError(false);
    setDecimalFormat('auto');
    setBaseline(null);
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
            profileId={effectiveProfileId}
            detectedProfileId={effectiveDetectedProfileId}
            detectionStatus={effectiveDetectionStatus}
            ambiguousMatches={ambiguousMatchNames}
            savedFormats={savedFormats}
            formatsLoadError={formatsLoadError}
            hasUnsavedChanges={hasUnsavedChanges}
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
            onProfileChange={selection => {
              const nextSavedId = parseSavedFormatSelection(selection);
              const nextSaved =
                nextSavedId !== null
                  ? (savedFormats.find(item => item.id === nextSavedId) ?? null)
                  : null;
              const nextMapping = buildProductImportProfileMapping(
                file.headers,
                selection,
                savedFormats
              );
              const nextDecimal: ImportDecimalFormat = nextSaved ? nextSaved.decimalFormat : 'auto';
              const changed = !mappingsEqual(mapping, nextMapping) || decimalFormat !== nextDecimal;

              setProfileId(selection);
              setMapping(nextMapping);
              setDecimalFormat(nextDecimal);
              setBaseline({
                selection,
                mapping: nextMapping,
                decimalFormat: nextDecimal,
                ...(nextSaved
                  ? {
                      version: nextSaved.version,
                      savedSnapshot: {
                        mapping: nextSaved.mapping,
                        signature: nextSaved.signature,
                        decimalFormat: nextSaved.decimalFormat,
                      },
                    }
                  : {}),
              });
              if (changed) invalidatePreview();
            }}
            onSaveAsFormat={() => setSaveModalOpen(true)}
            onUpdateFormat={selectedSavedFormat ? handleRequestUpdateFormat : undefined}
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

          {saveModalOpen ? (
            <Suspense fallback={null}>
              <SaveImportFormatModal
                isOpen={saveModalOpen}
                onClose={() => setSaveModalOpen(false)}
                headers={file.headers}
                savedFormats={savedFormats}
                validationErrors={saveValidationMessages}
                isSaving={createFormatMutation.isPending}
                onSubmit={handleSaveAsFormat}
              />
            </Suspense>
          ) : null}

          <ConfirmModal
            isOpen={missingUpdateColumns !== null}
            onClose={() => {
              if (!updateFormatMutation.isPending) {
                setMissingUpdateColumns(null);
              }
            }}
            onConfirm={executeUpdateSelectedFormat}
            title={t('dataImportFormats:updateConfirm.title')}
            message={t('dataImportFormats:updateConfirm.message', {
              columns: (missingUpdateColumns ?? []).join(', '),
            })}
            confirmText={t('dataImportFormats:actions.confirmUpdate')}
            variant="primary"
            loading={updateFormatMutation.isPending}
          />
        </>
      ) : null}

      {preview ? (
        <ProductImportPreviewPanel
          preview={preview}
          confirmedRealData={confirmedRealData}
          dataMode={dataMode}
          importing={importMutation.isPending}
          completed={Boolean(report)}
          onImport={handleImport}
          onDownloadIssues={handleDownloadIssues}
          onConfirmRealData={setConfirmedRealData}
        />
      ) : null}

      {report ? (
        <ProductImportReportPanel report={report} onDownloadReport={handleDownloadReport} />
      ) : null}
    </div>
  );
}
