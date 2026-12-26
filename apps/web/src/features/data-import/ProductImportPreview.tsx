import { AlertTriangle, CheckCircle2, Copy, Scale } from 'lucide-react';
import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { MIN_OPERATIONAL_QUANTITY, formatQuantity } from '@puntovivo/shared/unit-math';
import { cn } from '@/lib/utils';
import { ImportCommitGuard } from './ImportCommitGuard';
import type { LaunchImportDataMode, ProductImportIssue, ProductImportPreview } from './types';
import { Button } from '@/components/ui';

const PREVIEW_PAGE_SIZE = 100;

interface ProductImportPreviewProps {
  preview: ProductImportPreview;
  confirmedRealData: boolean;
  dataMode: LaunchImportDataMode;
  importing: boolean;
  updating?: boolean;
  completed: boolean;
  onImport: () => void;
  onDownloadIssues: () => void;
  onConfirmRealData: (confirmed: boolean) => void;
  onToggleSellByFraction?: (rowNumber: number, sellByFraction: boolean) => void;
  onDisableInferredFractions?: () => void;
}
const STATUS_STYLE = {
  ready: 'bg-success-50 text-success-800 border-success-200',
  duplicate: 'bg-warning-50 text-warning-800 border-warning-200',
  invalid: 'bg-danger-50 text-danger-800 border-danger-200',
} as const;
const WARNING_ISSUE_CODES = new Set<ProductImportIssue['code']>([
  'decimal_stock_whole_unit',
  'fractional_without_unit',
]);
function issueKey(issue: ProductImportIssue): string {
  return `issues.${issue.code}`;
}
export function ProductImportPreviewPanel({
  preview,
  confirmedRealData,
  dataMode,
  importing,
  updating = false,
  completed,
  onImport,
  onDownloadIssues,
  onConfirmRealData,
  onToggleSellByFraction,
  onDisableInferredFractions,
}: ProductImportPreviewProps) {
  const { t, i18n } = useTranslation(['dataImport', 'common']);
  const issueRowCount = preview.rows.filter(
    row => row.status !== 'ready' || row.issues.length > 0
  ).length;
  const hasIssues = issueRowCount > 0;
  const inferredCount = preview.rows.filter(
    row => row.normalized.sellByFraction && row.normalized.sellByFractionSource === 'inferred'
  ).length;
  const [onlyIssues, setOnlyIssues] = useState(false);
  const [onlyInferred, setOnlyInferred] = useState(false);
  const [page, setPage] = useState(0);

  const filteredRows = preview.rows.filter(row => {
    if (hasIssues && onlyIssues && row.status === 'ready' && row.issues.length === 0) {
      return false;
    }
    if (
      inferredCount > 0 &&
      onlyInferred &&
      !(row.normalized.sellByFraction && row.normalized.sellByFractionSource === 'inferred')
    ) {
      return false;
    }
    return true;
  });

  const pageCount = Math.max(1, Math.ceil(filteredRows.length / PREVIEW_PAGE_SIZE));
  const safePage = Math.min(page, pageCount - 1);
  const pageStart = safePage * PREVIEW_PAGE_SIZE;
  const pagedRows = filteredRows.slice(pageStart, pageStart + PREVIEW_PAGE_SIZE);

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
            updating={updating}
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

      {inferredCount > 0 ? (
        <div
          className="flex flex-col gap-3 rounded-xl border border-primary-200 bg-primary-50 px-4 py-3 text-sm text-primary-900 sm:flex-row sm:items-center sm:justify-between"
          data-testid="data-import-fraction-proposal-banner"
          role="status"
        >
          <div className="flex items-start gap-2.5">
            <Scale className="mt-0.5 h-4 w-4 shrink-0 text-primary-700" aria-hidden="true" />
            <p className="leading-5">
              {t('steps.preview.fractionProposalBanner', { count: inferredCount })}
            </p>
          </div>
          {onDisableInferredFractions ? (
            <Button
              type="button"
              variant="outline"
              disabled={completed || importing || updating}
              onClick={onDisableInferredFractions}
              data-testid="data-import-disable-inferred-fractions"
            >
              {t('steps.preview.disableInferredFractions')}
            </Button>
          ) : null}
        </div>
      ) : null}

      {hasIssues || inferredCount > 0 ? (
        <div className="flex flex-wrap items-center gap-4">
          {hasIssues ? (
            <label className="flex w-fit items-center gap-2 text-sm text-secondary-800">
              <input
                type="checkbox"
                className="h-4 w-4"
                checked={onlyIssues}
                onChange={event => {
                  setOnlyIssues(event.target.checked);
                  setPage(0);
                }}
              />
              {t('steps.preview.onlyIssues', { count: issueRowCount })}
            </label>
          ) : null}
          {inferredCount > 0 ? (
            <label className="flex w-fit items-center gap-2 text-sm text-secondary-800">
              <input
                type="checkbox"
                className="h-4 w-4"
                checked={onlyInferred}
                data-testid="data-import-only-inferred-fractions"
                onChange={event => {
                  setOnlyInferred(event.target.checked);
                  setPage(0);
                }}
              />
              {t('steps.preview.onlyInferredFractions', { count: inferredCount })}
            </label>
          ) : null}
        </div>
      ) : null}

      <div className="overflow-x-auto rounded-xl border border-line">
        <table className="min-w-full text-left text-sm">
          <thead className="bg-secondary-50 text-xs uppercase tracking-wide text-secondary-600">
            <tr>
              <th className="px-4 py-3">{t('table.row')}</th>
              <th className="px-4 py-3">{t('fields.name')}</th>
              <th className="px-4 py-3">{t('fields.sku')}</th>
              <th className="px-4 py-3">{t('fields.unit')}</th>
              <th className="px-4 py-3">{t('fields.sellByFraction')}</th>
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
            {pagedRows.map(row => {
              const onlyWarnings =
                row.issues.length > 0 &&
                row.issues.every(issue => WARNING_ISSUE_CODES.has(issue.code));
              const stepLabel = formatQuantity(
                row.normalized.fractionStep ?? MIN_OPERATIONAL_QUANTITY,
                i18n.language
              );
              const fractionLabel = row.normalized.sellByFraction
                ? row.normalized.sellByFractionSource === 'inferred'
                  ? `${t('table.fractionProposed')} · ${stepLabel}`
                  : `${t('boolean.yes')} · ${stepLabel}`
                : t('table.fractionWhole');
              const toggleDisabled =
                completed || importing || updating || row.status === 'duplicate';

              return (
                <tr key={row.rowNumber} data-testid={`data-import-preview-row-${row.rowNumber}`}>
                  <td className="px-4 py-3 tabular-nums text-secondary-600">{row.rowNumber}</td>
                  <td className="px-4 py-3 font-medium text-secondary-900">
                    {row.normalized.name || t('table.emptyValue')}
                  </td>
                  <td className="px-4 py-3 font-mono text-xs text-secondary-700">
                    {row.normalized.sku || t('table.emptyValue')}
                  </td>
                  <td className="px-4 py-3 text-secondary-700">
                    {row.normalized.unit || t('table.emptyValue')}
                  </td>
                  <td className="whitespace-nowrap px-4 py-3 text-xs text-secondary-700">
                    {onToggleSellByFraction ? (
                      <label className="inline-flex cursor-pointer items-center gap-2">
                        <input
                          type="checkbox"
                          className="h-4 w-4 rounded border-secondary-300 text-primary-600 focus:ring-primary-500"
                          checked={row.normalized.sellByFraction}
                          disabled={toggleDisabled}
                          aria-label={`${t('fields.sellByFraction')}: ${row.normalized.name || row.normalized.sku || String(row.rowNumber)}`}
                          onChange={event =>
                            onToggleSellByFraction(row.rowNumber, event.target.checked)
                          }
                        />
                        <span
                          className={cn(
                            row.normalized.sellByFraction &&
                              row.normalized.sellByFractionSource === 'inferred'
                              ? 'font-medium text-primary-800'
                              : 'text-secondary-700'
                          )}
                        >
                          {fractionLabel}
                        </span>
                      </label>
                    ) : (
                      fractionLabel
                    )}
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
                  <td
                    className={cn(
                      'min-w-56 max-w-xs px-4 py-3 text-xs',
                      onlyWarnings ? 'text-warning-800' : 'text-secondary-600'
                    )}
                  >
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
              );
            })}
          </tbody>
        </table>
      </div>
      {filteredRows.length > PREVIEW_PAGE_SIZE ? (
        <div className="flex flex-wrap items-center justify-between gap-3 text-xs text-secondary-600">
          <span>
            {t('common:pagination.showing', {
              rangeStart: pageStart + 1,
              rangeEnd: Math.min(pageStart + PREVIEW_PAGE_SIZE, filteredRows.length),
              total: filteredRows.length,
            })}
          </span>
          <div className="flex items-center gap-2">
            <Button
              type="button"
              variant="outline"
              disabled={safePage === 0}
              onClick={() => setPage(current => Math.max(0, current - 1))}
              data-testid="data-import-preview-prev-page"
            >
              {t('common:pagination.previous')}
            </Button>
            <Button
              type="button"
              variant="outline"
              disabled={safePage >= pageCount - 1}
              onClick={() => setPage(current => Math.min(pageCount - 1, current + 1))}
              data-testid="data-import-preview-next-page"
            >
              {t('common:pagination.next')}
            </Button>
          </div>
        </div>
      ) : null}
    </section>
  );
}
