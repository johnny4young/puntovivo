import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Download, Scale, Users, Wallet } from 'lucide-react';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { formatCurrency, formatDateTime } from '@/lib/utils';
import { Badge, Button, KpiTile, StatusStrip } from '@/components/ui';
import { EmptyState } from '@/components/feedback/EmptyState';
import { useToast } from '@/components/feedback/ToastProvider';

const ROW_LIMIT = 500;

/** Read-only list of customers whose receivable ledger sums below zero. */
export function NegativeBalancesReportPage() {
  const { t } = useTranslation('receivables');
  const toast = useToast();
  const utils = trpc.useUtils();
  const [isExporting, setIsExporting] = useState(false);
  const query = trpc.reports.receivables.negativeBalances.useQuery(
    { limit: ROW_LIMIT },
    { staleTime: 30_000 }
  );
  const summary = query.data?.summary;
  const rows = query.data?.rows ?? [];

  const handleExport = async () => {
    if (rows.length === 0 || isExporting) return;
    setIsExporting(true);
    // The table stops at ROW_LIMIT; the file carries every customer the summary counts.
    // The export barrel stays out of the route chunk until someone exports.
    let exportToCSV: typeof import('@/services/export/exportService').exportToCSV;
    let allRows: typeof rows;
    try {
      const [exportService, report] = await Promise.all([
        import('@/services/export/exportService'),
        utils.reports.receivables.negativeBalances.fetch({ limit: 'all' }),
      ]);
      exportToCSV = exportService.exportToCSV;
      allRows = report.rows;
    } catch {
      toast.error({ title: t('negativeBalances.exportError') });
      return;
    } finally {
      setIsExporting(false);
    }
    exportToCSV(
      allRows.map(row => ({
        customer: row.customerName,
        taxId: row.customerTaxId ?? '',
        balance: row.balance,
        lastEntryAt: formatDateTime(row.lastEntryAt),
        lastEntryKind: t(`negativeBalances.kind.${row.lastEntryKind}`),
        reversal: t(`negativeBalances.reversal.${row.includesSaleReversal ? 'yes' : 'no'}`),
      })),
      [
        { key: 'customer', header: t('negativeBalances.columns.customer') },
        { key: 'taxId', header: t('negativeBalances.columns.taxId') },
        { key: 'balance', header: t('negativeBalances.columns.balance') },
        { key: 'lastEntryAt', header: t('negativeBalances.columns.lastEntryAt') },
        { key: 'lastEntryKind', header: t('negativeBalances.columns.lastEntryKind') },
        { key: 'reversal', header: t('negativeBalances.columns.reversal') },
      ],
      // exportToCSV adds the timestamp and extension itself.
      t('negativeBalances.filename')
    );
  };

  return (
    <div className="space-y-6">
      <header className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <p className="pv-kicker">{t('negativeBalances.kicker')}</p>
          <h1 data-shell-title className="pv-title text-2xl">
            {t('negativeBalances.title')}
          </h1>
        </div>
        {rows.length > 0 && (
          <Button
            type="button"
            size="compact"
            variant="outline"
            data-testid="negative-balances-export-csv"
            disabled={isExporting}
            onClick={() => void handleExport()}
          >
            <Download className="h-3.5 w-3.5" aria-hidden="true" />
            {t('negativeBalances.exportCsv')}
          </Button>
        )}
      </header>

      {query.isLoading && (
        <p className="text-sm text-secondary-500">{t('negativeBalances.loading')}</p>
      )}

      {query.error && (
        <StatusStrip
          tone="danger"
          icon={AlertTriangle}
          title={translateServerError(query.error, t, t('negativeBalances.error'))}
          role="alert"
        />
      )}

      {summary && (
        <>
          <div className="pv-kpis grid grid-cols-2" data-testid="negative-balances-summary">
            <KpiTile
              icon={Users}
              label={t('negativeBalances.summary.customers')}
              value={String(summary.customerCount)}
              tone="ink"
              mono
            />
            <KpiTile
              icon={Wallet}
              label={t('negativeBalances.summary.total')}
              value={formatCurrency(summary.totalBalance)}
              tone={summary.customerCount > 0 ? 'danger' : 'ink'}
              mono
            />
          </div>

          <section className="card space-y-4 p-6">
            {rows.length === 0 ? (
              <EmptyState icon={Scale} title={t('negativeBalances.emptyTitle')} />
            ) : (
              <>
                {summary.customerCount > rows.length && (
                  <p
                    className="text-xs text-secondary-500"
                    data-testid="negative-balances-truncated"
                  >
                    {t('negativeBalances.truncated', {
                      shown: rows.length,
                      total: summary.customerCount,
                    })}
                  </p>
                )}
                <div className="overflow-x-auto">
                  <table className="pv-table" data-testid="negative-balances-table">
                    <thead>
                      <tr>
                        <th>{t('negativeBalances.columns.customer')}</th>
                        <th className="num">{t('negativeBalances.columns.balance')}</th>
                        <th>{t('negativeBalances.columns.lastEntry')}</th>
                        <th>{t('negativeBalances.columns.reversal')}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {rows.map(row => (
                        <tr key={row.customerId}>
                          <td className="pname">
                            <div>{row.customerName}</div>
                            <div className="font-mono text-xs text-secondary-500">
                              {row.customerTaxId ?? t('negativeBalances.noTaxId')}
                            </div>
                          </td>
                          <td className="num font-mono">{formatCurrency(row.balance)}</td>
                          <td>
                            <div>{t(`negativeBalances.kind.${row.lastEntryKind}`)}</div>
                            <div className="text-xs text-secondary-500">
                              {formatDateTime(row.lastEntryAt)}
                            </div>
                          </td>
                          <td>
                            {row.includesSaleReversal ? (
                              <Badge variant="warning">{t('negativeBalances.reversal.yes')}</Badge>
                            ) : (
                              <Badge variant="neutral">{t('negativeBalances.reversal.no')}</Badge>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </>
            )}
          </section>
        </>
      )}
    </div>
  );
}
