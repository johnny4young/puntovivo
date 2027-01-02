import { useTranslation } from 'react-i18next';
import { formatCurrency } from '@/lib/utils';
import {
  IMPORT_PREVIEW_ROW_LIMIT,
  ImportPreviewShell,
  ImportStatusBadge,
} from './ImportPreviewShell';
import type {
  LaunchImportDataMode,
  OpeningCashImportIssue,
  OpeningCashImportPreview,
} from './types';

interface OpeningCashImportPreviewProps {
  completed: boolean;
  confirmedRealData: boolean;
  dataMode: LaunchImportDataMode;
  importing: boolean;
  onConfirmRealData: (confirmed: boolean) => void;
  onDownloadIssues: () => void;
  onImport: () => void;
  preview: OpeningCashImportPreview;
}

function issueKey(issue: OpeningCashImportIssue) {
  return `openingCash.issues.${issue.code}`;
}

function denominationsLabel(
  denominations: ReadonlyArray<{
    value: number;
    count: number;
  }>,
  empty: string
) {
  return denominations.length
    ? denominations.map(item => `${formatCurrency(item.value)} × ${item.count}`).join(' · ')
    : empty;
}

export function OpeningCashImportPreviewPanel({
  completed,
  confirmedRealData,
  dataMode,
  importing,
  onConfirmRealData,
  onDownloadIssues,
  onImport,
  preview,
}: OpeningCashImportPreviewProps) {
  const { t } = useTranslation('dataImport');

  return (
    <ImportPreviewShell
      titleId="opening-cash-preview-title"
      description={t('openingCash.previewDescription')}
      summary={preview.summary}
      rowCount={preview.rows.length}
      completed={completed}
      confirmedRealData={confirmedRealData}
      dataMode={dataMode}
      importing={importing}
      onConfirmRealData={onConfirmRealData}
      onDownloadIssues={onDownloadIssues}
      onImport={onImport}
      tableHeader={
        <tr>
          <th className="px-4 py-3">{t('table.row')}</th>
          <th className="px-4 py-3">{t('openingCash.fields.siteName')}</th>
          <th className="px-4 py-3">{t('openingCash.fields.registerName')}</th>
          <th className="px-4 py-3">{t('openingCash.fields.openingFloat')}</th>
          <th className="px-4 py-3">{t('openingCash.fields.denominations')}</th>
          <th className="px-4 py-3">{t('table.status')}</th>
          <th className="px-4 py-3">{t('table.details')}</th>
        </tr>
      }
      tableBody={preview.rows.slice(0, IMPORT_PREVIEW_ROW_LIMIT).map(row => (
        <tr key={row.rowNumber} data-testid={`data-import-preview-row-${row.rowNumber}`}>
          <td className="px-4 py-3 tabular-nums text-secondary-600">{row.rowNumber}</td>
          <td className="px-4 py-3 font-medium text-secondary-900">
            {row.normalized.siteName || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3 text-secondary-900">
            {row.normalized.registerName || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3 tabular-nums text-secondary-900">
            {formatCurrency(row.normalized.openingFloat)}
          </td>
          <td className="max-w-xs px-4 py-3 text-xs text-secondary-700">
            {denominationsLabel(row.normalized.denominations, t('table.emptyValue'))}
          </td>
          <td className="px-4 py-3">
            <ImportStatusBadge status={row.status} />
          </td>
          <td className="max-w-xs px-4 py-3 text-xs text-secondary-600">
            {row.issues.length === 0
              ? t('table.noIssues')
              : row.issues
                  .map(issue =>
                    t('table.issueFormat', {
                      field: t(`openingCash.fields.${issue.field}`),
                      issue: t(issueKey(issue)),
                    })
                  )
                  .join(' · ')}
          </td>
        </tr>
      ))}
    />
  );
}
