import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  IMPORT_PREVIEW_ROW_LIMIT,
  ImportPreviewShell,
  ImportStatusBadge,
} from './ImportPreviewShell';
import type { LaunchImportDataMode, ProductImportIssue, ProductImportPreview } from './types';

interface ProductImportPreviewProps {
  preview: ProductImportPreview;
  confirmedRealData: boolean;
  dataMode: LaunchImportDataMode;
  importing: boolean;
  completed: boolean;
  onImport: () => void;
  onDownloadIssues: () => void;
  onConfirmRealData: (confirmed: boolean) => void;
}

function issueKey(issue: ProductImportIssue): string {
  return `issues.${issue.code}`;
}

export function ProductImportPreviewPanel({
  preview,
  confirmedRealData,
  dataMode,
  importing,
  completed,
  onImport,
  onDownloadIssues,
  onConfirmRealData,
}: ProductImportPreviewProps) {
  const { t } = useTranslation('dataImport');
  const hasIssues = preview.summary.duplicates + preview.summary.invalid > 0;
  const [onlyIssues, setOnlyIssues] = useState(false);
  const visibleRows =
    hasIssues && onlyIssues ? preview.rows.filter(row => row.status !== 'ready') : preview.rows;

  return (
    <ImportPreviewShell
      titleId="data-import-preview-title"
      description={t('steps.preview.description')}
      summary={preview.summary}
      rowCount={visibleRows.length}
      completed={completed}
      confirmedRealData={confirmedRealData}
      dataMode={dataMode}
      importing={importing}
      onConfirmRealData={onConfirmRealData}
      onDownloadIssues={onDownloadIssues}
      onImport={onImport}
      toolbar={
        hasIssues ? (
          <label className="flex w-fit items-center gap-2 text-sm text-secondary-800">
            <input
              type="checkbox"
              className="h-4 w-4"
              checked={onlyIssues}
              onChange={event => setOnlyIssues(event.target.checked)}
            />
            {t('steps.preview.onlyIssues', {
              count: preview.summary.duplicates + preview.summary.invalid,
            })}
          </label>
        ) : null
      }
      tableHeader={
        <tr>
          <th className="px-4 py-3">{t('table.row')}</th>
          <th className="px-4 py-3">{t('fields.name')}</th>
          <th className="px-4 py-3">{t('fields.sku')}</th>
          <th className="px-4 py-3">{t('table.status')}</th>
          <th className="px-4 py-3">{t('table.details')}</th>
          <th className="px-4 py-3">{t('fields.cost')}</th>
          <th className="px-4 py-3">{t('fields.price')}</th>
          <th className="px-4 py-3">{t('fields.price2')}</th>
          <th className="px-4 py-3">{t('fields.price3')}</th>
          <th className="px-4 py-3">{t('fields.stock')}</th>
          <th className="px-4 py-3">{t('fields.tracksStock')}</th>
          <th className="px-4 py-3">{t('fields.tracksLots')}</th>
        </tr>
      }
      tableBody={visibleRows.slice(0, IMPORT_PREVIEW_ROW_LIMIT).map(row => (
        <tr key={row.rowNumber} data-testid={`data-import-preview-row-${row.rowNumber}`}>
          <td className="px-4 py-3 tabular-nums text-secondary-600">{row.rowNumber}</td>
          <td className="px-4 py-3 font-medium text-secondary-900">
            {row.normalized.name || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3 font-mono text-xs text-secondary-700">
            {row.normalized.sku || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3">
            <ImportStatusBadge status={row.status} />
          </td>
          <td className="min-w-56 max-w-xs px-4 py-3 text-xs text-secondary-600">
            {row.issues.length === 0
              ? t('table.noIssues')
              : row.issues
                  .map(issue => `${t(`fields.${issue.field}`)}: ${t(issueKey(issue))}`)
                  .join(' · ')}
          </td>
          {(['cost', 'price', 'price2', 'price3'] as const).map(field => (
            <td key={field} className="px-4 py-3 tabular-nums text-secondary-700">
              {row.normalized[field]}
            </td>
          ))}
          <td className="px-4 py-3 tabular-nums text-secondary-700">{row.normalized.stock}</td>
          <td className="px-4 py-3 text-secondary-700">
            {t(row.normalized.tracksStock ? 'boolean.yes' : 'boolean.no')}
          </td>
          <td className="px-4 py-3 text-secondary-700">
            {t(row.normalized.tracksLots ? 'boolean.yes' : 'boolean.no')}
          </td>
        </tr>
      ))}
    />
  );
}
