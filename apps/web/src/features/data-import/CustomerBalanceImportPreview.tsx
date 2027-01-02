import { useTranslation } from 'react-i18next';
import { formatCurrency } from '@/lib/utils';
import {
  IMPORT_PREVIEW_ROW_LIMIT,
  ImportPreviewShell,
  ImportStatusBadge,
} from './ImportPreviewShell';
import type {
  CustomerBalanceImportIssue,
  CustomerBalanceImportPreview,
  LaunchImportDataMode,
} from './types';

interface CustomerBalanceImportPreviewProps {
  completed: boolean;
  confirmedRealData: boolean;
  dataMode: LaunchImportDataMode;
  importing: boolean;
  onConfirmRealData: (confirmed: boolean) => void;
  onDownloadIssues: () => void;
  onImport: () => void;
  preview: CustomerBalanceImportPreview;
}

function identityFor(row: CustomerBalanceImportPreview['rows'][number]): string | null {
  return row.normalized.taxId ?? row.normalized.email;
}

function issueKey(issue: CustomerBalanceImportIssue): string {
  return `customerBalances.issues.${issue.code}`;
}

export function CustomerBalanceImportPreviewPanel({
  completed,
  confirmedRealData,
  dataMode,
  importing,
  onConfirmRealData,
  onDownloadIssues,
  onImport,
  preview,
}: CustomerBalanceImportPreviewProps) {
  const { t } = useTranslation('dataImport');

  return (
    <ImportPreviewShell
      titleId="customer-balance-preview-title"
      description={t('customerBalances.previewDescription')}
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
          <th className="px-4 py-3">{t('customerBalances.table.customer')}</th>
          <th className="px-4 py-3">{t('customerBalances.table.identity')}</th>
          <th className="px-4 py-3">{t('customerBalances.fields.openingBalance')}</th>
          <th className="px-4 py-3">{t('table.status')}</th>
          <th className="px-4 py-3">{t('table.details')}</th>
        </tr>
      }
      tableBody={preview.rows.slice(0, IMPORT_PREVIEW_ROW_LIMIT).map(row => (
        <tr key={row.rowNumber} data-testid={`data-import-preview-row-${row.rowNumber}`}>
          <td className="px-4 py-3 tabular-nums text-secondary-600">{row.rowNumber}</td>
          <td className="px-4 py-3 font-medium text-secondary-900">
            {row.normalized.customerName || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3 text-secondary-700">
            {identityFor(row) || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3 tabular-nums text-secondary-900">
            {row.normalized.openingBalance > 0
              ? formatCurrency(row.normalized.openingBalance)
              : t('table.emptyValue')}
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
                      field: t(`customerBalances.fields.${issue.field}`),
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
