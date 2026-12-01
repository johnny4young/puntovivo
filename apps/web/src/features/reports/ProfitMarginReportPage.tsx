import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { keepPreviousData } from '@tanstack/react-query';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import {
  AlertTriangle,
  Banknote,
  BadgePercent,
  Landmark,
  PieChart,
  Receipt,
  TrendingUp,
} from 'lucide-react';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { calendarDayAt, formatCurrency, formatPercent } from '@/lib/utils';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import { KpiTile, StatusStrip } from '@/components/ui';
import { EmptyState } from '@/components/feedback/EmptyState';
import { PaymentMethodProfitTable } from './PaymentMethodProfitTable';

type ProfitMarginReport = inferRouterOutputs<AppRouter>['reports']['profit']['margin'];

/** `grossProfit ≥ 0 → success`, otherwise `danger` — the operator's "am I making money" glance. */
function profitTone(value: number): 'success' | 'danger' {
  return value >= 0 ? 'success' : 'danger';
}

/** Realized gross margin over tenant-local calendar days (admin-only finance surface). */
export function ProfitMarginReportPage() {
  const { t } = useTranslation('reports');
  const locale = useResolvedLocale();

  const today = useMemo(() => calendarDayAt(new Date(), locale.timezone), [locale.timezone]);
  const defaultFromDate = `${today.slice(0, 7)}-01`;
  // Follow the tenant timezone while locale hydrates; once the operator picks
  // explicit dates, preserve those choices.
  const [selectedFromDate, setSelectedFromDate] = useState<string | null>(null);
  const [selectedToDate, setSelectedToDate] = useState<string | null>(null);
  const fromDate = selectedFromDate ?? defaultFromDate;
  const toDate = selectedToDate ?? today;

  const input = useMemo(
    () => ({
      fromDay: fromDate,
      toDay: toDate,
      limit: 50,
    }),
    [fromDate, toDate]
  );

  const marginQuery = trpc.reports.profit.margin.useQuery(input, {
    staleTime: 30_000,
    placeholderData: keepPreviousData,
  });

  const data: ProfitMarginReport | undefined = marginQuery.data;
  const summary = data?.summary;
  const products = data?.products ?? [];
  const byPaymentMethod = data?.byPaymentMethod ?? [];

  return (
    <div className="space-y-6">
      <header>
        <p className="pv-kicker">{t('margin.kicker')}</p>
        <h1 data-shell-title className="pv-title text-2xl">
          {t('margin.title')}
        </h1>
        <p className="mt-2 text-sm text-secondary-500">{t('margin.description')}</p>
      </header>

      <div className="card p-4">
        <div className="flex flex-wrap gap-4">
          <label className="block">
            <span className="label">{t('margin.filters.from')}</span>
            <input
              type="date"
              className="input mt-1"
              value={fromDate}
              max={toDate}
              onChange={event => {
                const next = event.target.value || defaultFromDate;
                setSelectedFromDate(next);
                if (next > toDate) setSelectedToDate(next);
              }}
            />
          </label>
          <label className="block">
            <span className="label">{t('margin.filters.to')}</span>
            <input
              type="date"
              className="input mt-1"
              value={toDate}
              min={fromDate}
              onChange={event => {
                const next = event.target.value || today;
                setSelectedToDate(next);
                if (next < fromDate) setSelectedFromDate(next);
              }}
            />
          </label>
        </div>
      </div>

      {marginQuery.isLoading && <p className="text-sm text-secondary-500">{t('margin.loading')}</p>}

      {marginQuery.error && (
        <StatusStrip
          tone="danger"
          icon={AlertTriangle}
          title={translateServerError(marginQuery.error, t, t('margin.error'))}
          role="alert"
        />
      )}

      {summary && (
        <>
          <div className="pv-kpis grid grid-cols-2 md:grid-cols-4" data-testid="margin-summary">
            <KpiTile
              icon={Banknote}
              label={t('margin.summary.revenue')}
              value={formatCurrency(summary.revenue)}
              tone="primary"
              mono
            />
            <KpiTile
              icon={Receipt}
              label={t('margin.summary.cogs')}
              value={formatCurrency(summary.cogs)}
              context={t('margin.summary.cogsSplit', {
                lots: formatCurrency(summary.cogsFromLots),
                snapshot: formatCurrency(summary.cogsFromSnapshot),
              })}
              tone="ink"
              mono
            />
            <KpiTile
              icon={TrendingUp}
              label={t('margin.summary.grossProfit')}
              value={formatCurrency(summary.grossProfit)}
              context={t('margin.summary.salesLines', {
                sales: summary.salesCount,
                lines: summary.lineCount,
              })}
              tone={profitTone(summary.grossProfit)}
              mono
            />
            <KpiTile
              icon={BadgePercent}
              label={t('margin.summary.grossMargin')}
              value={formatPercent(summary.grossMarginPct)}
              tone={profitTone(summary.grossProfit)}
              mono
            />
          </div>

          <section className="card space-y-4 p-6" data-testid="margin-by-payment-method">
            <div className="space-y-1">
              <h2 className="pv-title text-lg">{t('margin.byPaymentMethod.title')}</h2>
              <p className="text-xs leading-5 text-secondary-500">
                {t('margin.byPaymentMethod.note')}
              </p>
            </div>
            {byPaymentMethod.length === 0 ? (
              <EmptyState
                icon={Landmark}
                title={t('margin.byPaymentMethod.emptyTitle')}
                description={t('margin.byPaymentMethod.emptyState')}
              />
            ) : (
              <PaymentMethodProfitTable rows={byPaymentMethod} />
            )}
          </section>

          <section className="card p-6 space-y-4">
            <h2 className="pv-title text-lg">{t('margin.byProduct.title')}</h2>
            {products.length === 0 ? (
              <EmptyState
                icon={PieChart}
                title={t('margin.byProduct.emptyTitle')}
                description={t('margin.byProduct.emptyState')}
              />
            ) : (
              <div className="overflow-x-auto">
                <table className="pv-table">
                  <thead>
                    <tr>
                      <th>{t('margin.byProduct.columns.product')}</th>
                      <th className="num">{t('margin.byProduct.columns.quantity')}</th>
                      <th className="num">{t('margin.byProduct.columns.revenue')}</th>
                      <th className="num">{t('margin.byProduct.columns.cogs')}</th>
                      <th className="num">{t('margin.byProduct.columns.grossProfit')}</th>
                      <th className="num">{t('margin.byProduct.columns.margin')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {products.map(row => (
                      <tr key={row.productId}>
                        <td className="pname">
                          {row.name}
                          <span className="muted"> · {row.sku}</span>
                        </td>
                        <td className="num">{row.quantity}</td>
                        <td className="num">{formatCurrency(row.revenue)}</td>
                        <td className="num">{formatCurrency(row.cogs)}</td>
                        <td className="num">{formatCurrency(row.grossProfit)}</td>
                        <td className="num">{formatPercent(row.grossMarginPct)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        </>
      )}
    </div>
  );
}
