import { AlertTriangle, CheckCircle2, Copy } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { cn } from '@/lib/utils';
import { ImportCommitGuard } from './ImportCommitGuard';
import type { LaunchImportDataMode, ProductImportIssue, ProductImportPreview } from './types';
import { Button, StatusStrip } from '@/components/ui';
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
const STATUS_STYLE = {
  ready: 'bg-success-50 text-success-800 border-success-200',
  duplicate: 'bg-warning-50 text-warning-800 border-warning-200',
  invalid: 'bg-danger-50 text-danger-800 border-danger-200',
} as const;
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
  const missingCostCount = preview.summary.missingCost ?? 0;
  const [onlyIssues, setOnlyIssues] = useState(false);
  const visibleRows =
    hasIssues && onlyIssues ? preview.rows.filter(row => row.status !== 'ready') : preview.rows;
  return (
    <section className="card space-y-5 p-6" aria-labelledby="data-import-preview-title">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div>
          <p className="text-xs font-semibold uppercase tracking-[0.14em] text-primary-700">
            {t('steps.preview.kicker')}
          </p>
          <h2
            id="data-import-preview-title"
            className="mt-1 text-lg font-semibold text-secondary-900"
          >
            {t('steps.preview.title')}
          </h2>
          <p className="mt-1 text-sm text-secondary-600">{t('steps.preview.description')}</p>
        </div>
        <div className="flex flex-wrap gap-2">
          {hasIssues ? (
            <Button type="button" onClick={onDownloadIssues} variant="outline">
              {t('actions.downloadIssues')}
            </Button>
          ) : null}
          <ImportCommitGuard
            completed={completed}
            confirmed={confirmedRealData}
            dataMode={dataMode}
            importing={importing}
            onConfirm={onConfirmRealData}
            onImport={onImport}
            ready={preview.summary.ready}
          />
        </div>
      </div>

      <div className="grid gap-3 sm:grid-cols-4" aria-label={t('summary.ariaLabel')}>
        {(
          [
            ['total', preview.summary.total, Copy],
            ['ready', preview.summary.ready, CheckCircle2],
            ['duplicates', preview.summary.duplicates, Copy],
            ['invalid', preview.summary.invalid, AlertTriangle],
          ] as const
        ).map(([key, value, Icon]) => (
          <div key={key} className="metric-tile p-4" data-testid={`data-import-summary-${key}`}>
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-semibold uppercase tracking-wide text-secondary-500">
                {t(`summary.${key}`)}
              </span>
              <Icon className="h-4 w-4 text-secondary-400" aria-hidden="true" />
            </div>
            <p className="mt-2 text-2xl font-semibold tabular-nums text-secondary-900">{value}</p>
          </div>
        ))}
      </div>

      {missingCostCount > 0 ? (
        <div data-testid="data-import-missing-cost-notice">
          <StatusStrip
            tone="warning"
            icon={AlertTriangle}
            title={t('steps.preview.missingCostNotice', { count: missingCostCount })}
          />
        </div>
      ) : null}

      {hasIssues ? (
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
      ) : null}

      <div className="overflow-x-auto rounded-xl border border-line">
        <table className="min-w-full text-left text-sm">
          <thead className="bg-secondary-50 text-xs uppercase tracking-wide text-secondary-600">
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
          </thead>
          <tbody className="divide-y divide-line bg-surface">
            {visibleRows.slice(0, 100).map(row => (
              <tr key={row.rowNumber} data-testid={`data-import-preview-row-${row.rowNumber}`}>
                <td className="px-4 py-3 tabular-nums text-secondary-600">{row.rowNumber}</td>
                <td className="px-4 py-3 font-medium text-secondary-900">
                  {row.normalized.name || t('table.emptyValue')}
                </td>
                <td className="px-4 py-3 font-mono text-xs text-secondary-700">
                  {row.normalized.sku || t('table.emptyValue')}
                </td>
                <td className="px-4 py-3">
                  <span
                    className={cn(
                      'inline-flex rounded-full border px-2 py-1 text-xs font-semibold',
                      STATUS_STYLE[row.status]
                    )}
                  >
                    {t(`statuses.${row.status}`)}
                  </span>
                </td>
                <td className="min-w-56 max-w-xs px-4 py-3 text-xs text-secondary-600">
                  {row.issues.length > 0
                    ? row.issues
                        .map(issue => `${t(`fields.${issue.field}`)}: ${t(issueKey(issue))}`)
                        .join(' · ')
                    : (row.warnings?.length ?? 0) > 0
                      ? row.warnings
                          .map(
                            warning =>
                              `${t(`fields.${warning.field}`)}: ${t(`warnings.${warning.code}`)}`
                          )
                          .join(' · ')
                      : t('table.noIssues')}
                </td>
                {(['cost', 'price', 'price2', 'price3'] as const).map(field => (
                  <td key={field} className="px-4 py-3 tabular-nums text-secondary-700">
                    {row.normalized[field]}
                  </td>
                ))}
                <td className="px-4 py-3 tabular-nums text-secondary-700">
                  {row.normalized.stock}
                </td>
                <td className="px-4 py-3 text-secondary-700">
                  {t(row.normalized.tracksStock ? 'boolean.yes' : 'boolean.no')}
                </td>
                <td className="px-4 py-3 text-secondary-700">
                  {t(row.normalized.tracksLots ? 'boolean.yes' : 'boolean.no')}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {visibleRows.length > 100 ? (
        <p className="text-xs text-secondary-500">
          {t('table.previewLimit', {
            count: visibleRows.length,
          })}
        </p>
      ) : null}
    </section>
  );
}
