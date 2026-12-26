import { useTranslation } from 'react-i18next';
import {
  IMPORT_PREVIEW_ROW_LIMIT,
  ImportPreviewShell,
  ImportStatusBadge,
} from './ImportPreviewShell';
import type { PartyImportEntity } from './partyImportMapping';
import type { LaunchImportDataMode, PartyImportIssue, PartyImportPreview } from './types';

interface PartyImportPreviewProps {
  completed: boolean;
  confirmedRealData: boolean;
  dataMode: LaunchImportDataMode;
  entity: PartyImportEntity;
  importing: boolean;
  onDownloadIssues: () => void;
  onConfirmRealData: (confirmed: boolean) => void;
  onImport: () => void;
  preview: PartyImportPreview;
}

function identityFor(row: PartyImportPreview['rows'][number]): string | null {
  return row.normalized.taxId ?? row.normalized.email;
}

function issueKey(issue: PartyImportIssue): string {
  return `party.issues.${issue.code}`;
}

export function PartyImportPreviewPanel({
  completed,
  confirmedRealData,
  dataMode,
  entity,
  importing,
  onDownloadIssues,
  onConfirmRealData,
  onImport,
  preview,
}: PartyImportPreviewProps) {
  const { t } = useTranslation('dataImport');

  return (
    <ImportPreviewShell
      titleId="data-import-preview-title"
      description={t(`party.${entity}.previewDescription`)}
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
          <th className="px-4 py-3">{t('party.fields.name')}</th>
          <th className="px-4 py-3">{t('party.table.identity')}</th>
          <th className="px-4 py-3">{t('table.status')}</th>
          <th className="px-4 py-3">{t('table.details')}</th>
        </tr>
      }
      tableBody={preview.rows.slice(0, IMPORT_PREVIEW_ROW_LIMIT).map(row => (
        <tr key={row.rowNumber} data-testid={`data-import-preview-row-${row.rowNumber}`}>
          <td className="px-4 py-3 tabular-nums text-secondary-600">{row.rowNumber}</td>
          <td className="px-4 py-3 font-medium text-secondary-900">
            {row.normalized.name || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3 text-secondary-700">
            {identityFor(row) || t('table.emptyValue')}
          </td>
          <td className="px-4 py-3">
            <ImportStatusBadge status={row.status} />
          </td>
          <td className="max-w-xs px-4 py-3 text-xs text-secondary-600">
            {row.issues.length === 0
              ? t('table.noIssues')
              : row.issues
                  .map(issue => `${t(`party.fields.${issue.field}`)}: ${t(issueKey(issue))}`)
                  .join(' · ')}
          </td>
        </tr>
      ))}
    />
  );
}
