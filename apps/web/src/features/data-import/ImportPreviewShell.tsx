import type { ReactNode } from 'react';
import { AlertTriangle, CheckCircle2, Copy } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui';
import { cn } from '@/lib/utils';
import { ImportCommitGuard } from './ImportCommitGuard';
import type { LaunchImportDataMode } from './types';

export type ImportPreviewRowStatus = 'ready' | 'duplicate' | 'invalid';

export interface ImportPreviewSummary {
  total: number;
  ready: number;
  duplicates: number;
  invalid: number;
}

const STATUS_STYLE: Record<ImportPreviewRowStatus, string> = {
  ready: 'bg-success-50 text-success-800 border-success-200',
  duplicate: 'bg-warning-50 text-warning-800 border-warning-200',
  invalid: 'bg-danger-50 text-danger-800 border-danger-200',
};

export function ImportStatusBadge({ status }: { status: ImportPreviewRowStatus }) {
  const { t } = useTranslation('dataImport');
  return (
    <span
      className={cn(
        'inline-flex rounded-full border px-2 py-1 text-xs font-semibold',
        STATUS_STYLE[status]
      )}
    >
      {t(`statuses.${status}`)}
    </span>
  );
}

interface ImportPreviewShellProps {
  titleId: string;
  description: string;
  summary: ImportPreviewSummary;
  rowCount: number;
  completed: boolean;
  confirmedRealData: boolean;
  dataMode: LaunchImportDataMode;
  importing: boolean;
  onConfirmRealData: (confirmed: boolean) => void;
  onDownloadIssues: () => void;
  onImport: () => void;
  toolbar?: ReactNode;
  tableHeader: ReactNode;
  tableBody: ReactNode;
}

export const IMPORT_PREVIEW_ROW_LIMIT = 100;

export function ImportPreviewShell({
  titleId,
  description,
  summary,
  rowCount,
  completed,
  confirmedRealData,
  dataMode,
  importing,
  onConfirmRealData,
  onDownloadIssues,
  onImport,
  toolbar,
  tableHeader,
  tableBody,
}: ImportPreviewShellProps) {
  const { t } = useTranslation('dataImport');
  const hasIssues = summary.duplicates + summary.invalid > 0;

  return (
    <section className="card space-y-5 p-6" aria-labelledby={titleId}>
      <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div>
          <p className="text-xs font-semibold uppercase tracking-[0.14em] text-primary-700">
            {t('steps.preview.kicker')}
          </p>
          <h2 id={titleId} className="mt-1 text-lg font-semibold text-secondary-900">
            {t('steps.preview.title')}
          </h2>
          <p className="mt-1 text-sm text-secondary-600">{description}</p>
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
            ready={summary.ready}
          />
        </div>
      </div>

      <div className="grid gap-3 sm:grid-cols-4" aria-label={t('summary.ariaLabel')}>
        {(
          [
            ['total', summary.total, Copy],
            ['ready', summary.ready, CheckCircle2],
            ['duplicates', summary.duplicates, Copy],
            ['invalid', summary.invalid, AlertTriangle],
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

      {toolbar}

      <div className="overflow-x-auto rounded-xl border border-line">
        <table className="min-w-full text-left text-sm">
          <thead className="bg-secondary-50 text-xs uppercase tracking-wide text-secondary-600">
            {tableHeader}
          </thead>
          <tbody className="divide-y divide-line bg-surface">{tableBody}</tbody>
        </table>
      </div>

      {rowCount > IMPORT_PREVIEW_ROW_LIMIT ? (
        <p className="text-xs text-secondary-500">
          {t('table.previewLimit', { count: rowCount })}
        </p>
      ) : null}
    </section>
  );
}
