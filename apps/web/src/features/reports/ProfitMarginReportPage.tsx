import { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import { keepPreviousData } from '@tanstack/react-query';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import {
  exceedsProfitMarginRange,
  PROFIT_MARGIN_MAX_RANGE_DAYS,
} from '@puntovivo/shared/profit-report-range';
import {
  AlertTriangle,
  Banknote,
  BadgePercent,
  Download,
  Landmark,
  PieChart,
  Receipt,
  TrendingUp,
  X,
} from 'lucide-react';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { calendarDayAt, formatCurrency, formatPercent } from '@/lib/utils';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import { Badge, Button, KpiTile, StatusStrip } from '@/components/ui';
import { EmptyState } from '@/components/feedback/EmptyState';
import { exportToCSV } from '@/services/export/exportService';
import { PaymentMethodProfitTable } from './PaymentMethodProfitTable';
import { isPurelyUncostedRow } from './profitMarginHelpers';
import { ProfitMarginShrinkageSection } from './ProfitMarginShrinkageSection';

type ProfitMarginReport = inferRouterOutputs<AppRouter>['reports']['profit']['margin'];
type PaymentMethodFilter = ProfitMarginReport['byPaymentMethod'][number]['method'];

/** Rows drawn in the product table; the CSV carries every row the server returns. */
const VISIBLE_PRODUCT_ROWS = 50;

function profitTone(value: number): 'success' | 'danger' {
  return value >= 0 ? 'success' : 'danger';
}

function shiftCalendarDay(day: string, deltaDays: number): string {
  const [y, m, d] = day.split('-').map(Number);
  const next = new Date(Date.UTC(y!, m! - 1, d! + deltaDays));
  return next.toISOString().slice(0, 10);
}

function presetRange(
  preset: 'today' | 'thisWeek' | 'thisMonth' | 'lastMonth',
  today: string
): { from: string; to: string } {
  const [year, month, day] = today.split('-').map(Number);
  if (preset === 'today') return { from: today, to: today };
  if (preset === 'thisWeek') {
    const weekday = new Date(Date.UTC(year!, month! - 1, day!)).getUTCDay();
    const mondayOffset = weekday === 0 ? -6 : 1 - weekday;
    return { from: shiftCalendarDay(today, mondayOffset), to: today };
  }
  if (preset === 'thisMonth') {
    return { from: `${today.slice(0, 7)}-01`, to: today };
  }
  const prevMonthStart = new Date(Date.UTC(year!, month! - 2, 1));
  const prevMonthEnd = new Date(Date.UTC(year!, month! - 1, 0));
  return {
    from: prevMonthStart.toISOString().slice(0, 10),
    to: prevMonthEnd.toISOString().slice(0, 10),
  };
}

/** Realized gross & net margin over tenant-local calendar days (admin-only finance surface). */
export function ProfitMarginReportPage() {
  const { t } = useTranslation('reports');
  const locale = useResolvedLocale();

  const today = useMemo(() => calendarDayAt(new Date(), locale.timezone), [locale.timezone]);
  const defaultFromDate = `${today.slice(0, 7)}-01`;
  const [selectedFromDate, setSelectedFromDate] = useState<string | null>(null);
  const [selectedToDate, setSelectedToDate] = useState<string | null>(null);
  const [selectedSiteId, setSelectedSiteId] = useState<string>('');
  const [selectedMethod, setSelectedMethod] = useState<PaymentMethodFilter | null>(null);
  const [onlyLosses, setOnlyLosses] = useState(false);
  const [onlyUncosted, setOnlyUncosted] = useState(false);
  const fromDate = selectedFromDate ?? defaultFromDate;
  const toDate = selectedToDate ?? today;

  const sitesQuery = trpc.sites.list.useQuery(undefined, { staleTime: 5 * 60_000 });
  const activeSites = useMemo(
    () => (sitesQuery.data?.items ?? []).filter(site => Boolean(site.isActive)),
    [sitesQuery.data]
  );

  const input = useMemo(
    () => ({
      fromDay: fromDate,
      toDay: toDate,
      ...(selectedSiteId ? { siteId: selectedSiteId } : {}),
      ...(selectedMethod ? { paymentMethod: selectedMethod } : {}),
      limit: 500,
    }),
    [fromDate, toDate, selectedSiteId, selectedMethod]
  );

  const rangeTooLarge = exceedsProfitMarginRange(fromDate, toDate);

  const marginQuery = trpc.reports.profit.margin.useQuery(input, {
    enabled: !rangeTooLarge,
    staleTime: 30_000,
    placeholderData: keepPreviousData,
  });

  // While new filters load, the tables still show the previous answer; the
  // exports are named after the new range, so they wait for fresh data.
  const stale = marginQuery.isPlaceholderData;
  const data: ProfitMarginReport | undefined = rangeTooLarge ? undefined : marginQuery.data;
  const summary = data?.summary;
  const losingProductCount = data?.losingProductCount ?? 0;
  const uncostedProductCount = data?.uncostedProductCount ?? 0;
  const showingLosses = onlyLosses && losingProductCount > 0;
  const showingUncosted = !showingLosses && onlyUncosted && uncostedProductCount > 0;
  const products = useMemo(() => {
    if (!data) return [];
    if (showingLosses) return data.losingProducts;
    if (showingUncosted) return data.uncostedProducts;
    // The server trims the least profitable rows first, so put the losses it cut back at the end.
    const listed = new Set(data.products.map(row => row.productId));
    const trimmed = data.losingProducts.filter(row => !listed.has(row.productId));
    return [...data.products, ...trimmed.reverse()];
  }, [data, showingLosses, showingUncosted]);
  const visibleProducts = products.slice(0, VISIBLE_PRODUCT_ROWS);
  const matchingProductCount = showingLosses
    ? losingProductCount
    : showingUncosted
      ? uncostedProductCount
      : (data?.productCount ?? 0);
  const byPaymentMethod = data?.byPaymentMethod ?? [];
  const byPaymentChannel = data?.byPaymentChannel ?? [];
  const inventoryShrinkage = data?.inventoryShrinkage;
  const summaryPurelyUncosted = summary ? isPurelyUncostedRow(summary) : false;
  const hasUncostedActivity = Boolean(
    summary && ((summary.uncostedRevenue ?? 0) !== 0 || (summary.uncostedLineCount ?? 0) > 0)
  );

  const applyPreset = (preset: 'today' | 'thisWeek' | 'thisMonth' | 'lastMonth') => {
    const range = presetRange(preset, today);
    setSelectedFromDate(range.from);
    setSelectedToDate(range.to);
  };

  const handleExportPaymentMethods = () => {
    if (byPaymentMethod.length === 0) return;
    const noCostLabel = t('margin.byProduct.noCost');
    const formatMethodRow = (label: string, row: ProfitMarginReport['byPaymentMethod'][number]) => {
      const purelyUncosted = isPurelyUncostedRow(row);
      return {
        label,
        salesCount: row.salesCount,
        revenue: row.revenue,
        uncostedRevenue: row.uncostedRevenue ?? 0,
        cogs: row.cogs,
        grossProfit: purelyUncosted ? '—' : row.grossProfit,
        fees: row.fees,
        costedFees: row.costedFees ?? row.fees,
        netProfit: purelyUncosted ? '—' : row.netProfit,
        marginPct: purelyUncosted
          ? noCostLabel
          : row.fees !== 0
            ? row.netMarginPct
            : row.grossMarginPct,
      };
    };
    const rows: Array<ReturnType<typeof formatMethodRow>> = [];
    for (const row of byPaymentMethod) {
      rows.push(formatMethodRow(t(`dayClose.paymentMethods.${row.method}`), row));
      const subChannels = byPaymentChannel.filter(ch => ch.method === row.method);
      if (subChannels.some(ch => ch.channelLabel !== null)) {
        for (const ch of subChannels) {
          rows.push(
            formatMethodRow(
              `  ${ch.channelLabel ?? t('margin.byPaymentMethod.unassignedChannel')}`,
              ch
            )
          );
        }
      }
    }
    exportToCSV(
      rows,
      [
        { key: 'label', header: t('margin.byPaymentMethod.columns.method') },
        { key: 'salesCount', header: t('margin.byPaymentMethod.columns.sales') },
        { key: 'revenue', header: t('margin.byPaymentMethod.columns.revenue') },
        { key: 'uncostedRevenue', header: t('margin.byPaymentMethod.columns.uncostedRevenue') },
        { key: 'cogs', header: t('margin.byPaymentMethod.columns.cogs') },
        { key: 'grossProfit', header: t('margin.byPaymentMethod.columns.grossProfit') },
        { key: 'fees', header: t('margin.byPaymentMethod.columns.fees') },
        { key: 'costedFees', header: t('margin.byPaymentMethod.columns.costedFees') },
        { key: 'netProfit', header: t('margin.byPaymentMethod.columns.netProfit') },
        { key: 'marginPct', header: t('margin.byPaymentMethod.columns.margin') },
      ],
      `${t('margin.byPaymentMethod.filename')}-${fromDate}-${toDate}`,
      { includeTimestamp: false }
    );
  };

  const handleExportProducts = () => {
    if (products.length === 0) return;
    const noCostLabel = t('margin.byProduct.noCost');
    const exportedRows = products.map(row => ({
      ...row,
      uncostedRevenue: row.uncostedRevenue ?? 0,
      grossProfit: row.grossMarginPct === null ? '—' : row.grossProfit,
      grossMarginPct: row.grossMarginPct === null ? noCostLabel : row.grossMarginPct,
    }));
    exportToCSV(
      exportedRows,
      [
        { key: 'name', header: t('margin.byProduct.columns.product') },
        { key: 'sku', header: t('margin.byProduct.skuHeader') },
        { key: 'quantity', header: t('margin.byProduct.columns.quantity') },
        { key: 'revenue', header: t('margin.byProduct.columns.revenue') },
        { key: 'uncostedRevenue', header: t('margin.byProduct.columns.uncostedRevenue') },
        { key: 'cogs', header: t('margin.byProduct.columns.cogs') },
        { key: 'grossProfit', header: t('margin.byProduct.columns.grossProfit') },
        { key: 'grossMarginPct', header: t('margin.byProduct.columns.margin') },
      ],
      `${t('margin.byProduct.filename')}-${fromDate}-${toDate}`,
      { includeTimestamp: false }
    );
  };

  return (
    <div className="space-y-6">
      <header>
        <p className="pv-kicker">{t('margin.kicker')}</p>
        <h1 data-shell-title className="pv-title text-2xl">
          {t('margin.title')}
        </h1>
        <p className="mt-2 text-sm text-secondary-500">{t('margin.description')}</p>
      </header>

      <div className="card space-y-4 p-4">
        <div className="flex flex-wrap items-end gap-4">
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
          {activeSites.length > 1 && (
            <label className="block">
              <span className="label">{t('margin.filters.site')}</span>
              <select
                className="input mt-1 min-w-[11rem]"
                value={selectedSiteId}
                data-testid="margin-site-filter"
                onChange={event => setSelectedSiteId(event.target.value)}
              >
                <option value="">{t('margin.filters.allSites')}</option>
                {activeSites.map(site => (
                  <option key={site.id} value={site.id}>
                    {site.name}
                  </option>
                ))}
              </select>
            </label>
          )}
          <div className="flex flex-wrap gap-2" role="group" aria-label={t('margin.filters.from')}>
            {(['today', 'thisWeek', 'thisMonth', 'lastMonth'] as const).map(preset => {
              const range = presetRange(preset, today);
              const active = fromDate === range.from && toDate === range.to;
              return (
                <Button
                  key={preset}
                  type="button"
                  size="compact"
                  variant={active ? 'primary' : 'outline'}
                  data-testid={`margin-preset-${preset}`}
                  onClick={() => applyPreset(preset)}
                >
                  {t(`margin.filters.presets.${preset}`)}
                </Button>
              );
            })}
          </div>
        </div>

        {selectedMethod && (
          <div
            className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-primary-200 bg-primary-50/60 px-3 py-2 text-xs text-secondary-900"
            data-testid="margin-active-method-filter"
          >
            <span>
              {t('margin.byPaymentMethod.filterActive', {
                method: t(`dayClose.paymentMethods.${selectedMethod}`),
              })}
            </span>
            <button
              type="button"
              className="inline-flex items-center gap-1 font-semibold text-primary-700 hover:underline"
              onClick={() => setSelectedMethod(null)}
            >
              <X className="h-3.5 w-3.5" aria-hidden="true" />
              {t('margin.filters.clearPaymentMethod')}
            </button>
          </div>
        )}
      </div>

      {rangeTooLarge && (
        <StatusStrip
          tone="warning"
          icon={AlertTriangle}
          title={t('margin.rangeTooLarge', { maxDays: PROFIT_MARGIN_MAX_RANGE_DAYS })}
          role="alert"
        />
      )}

      {!rangeTooLarge && marginQuery.isLoading && (
        <p className="text-sm text-secondary-500">{t('margin.loading')}</p>
      )}

      {!rangeTooLarge && marginQuery.error && (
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
              value={summaryPurelyUncosted ? '—' : formatCurrency(summary.grossProfit)}
              context={
                summaryPurelyUncosted
                  ? summary.fees !== 0
                    ? t('margin.summary.feesOnlyContext', {
                        fees: formatCurrency(summary.fees),
                      })
                    : t('margin.summary.salesLines', {
                        sales: summary.salesCount,
                        lines: summary.lineCount,
                      })
                  : summary.fees !== 0
                    ? summary.costedFees !== undefined && summary.fees !== summary.costedFees
                      ? `${t('margin.summary.netProfitContext', {
                          fees: formatCurrency(summary.fees),
                          net: formatCurrency(summary.netProfit),
                          margin: formatPercent(summary.netMarginPct),
                        })} · ${t('margin.summary.costedFeesContext', {
                          costedFees: formatCurrency(summary.costedFees),
                        })}`
                      : t('margin.summary.netProfitContext', {
                          fees: formatCurrency(summary.fees),
                          net: formatCurrency(summary.netProfit),
                          margin: formatPercent(summary.netMarginPct),
                        })
                    : t('margin.summary.salesLines', {
                        sales: summary.salesCount,
                        lines: summary.lineCount,
                      })
              }
              tone={
                summaryPurelyUncosted
                  ? 'ink'
                  : profitTone(summary.fees !== 0 ? summary.netProfit : summary.grossProfit)
              }
              mono
            />
            <KpiTile
              icon={BadgePercent}
              label={t('margin.summary.grossMargin')}
              value={
                summaryPurelyUncosted
                  ? t('margin.byProduct.noCost')
                  : formatPercent(summary.grossMarginPct)
              }
              context={
                !summaryPurelyUncosted && (summary.uncostedRevenue ?? 0) !== 0
                  ? t('margin.summary.costedBase', {
                      costed: formatCurrency(summary.costedRevenue ?? 0),
                    })
                  : undefined
              }
              tone={summaryPurelyUncosted ? 'ink' : profitTone(summary.grossProfit)}
              mono
            />
          </div>

          {hasUncostedActivity && (
            <div data-testid="margin-uncosted-notice">
              <StatusStrip
                tone="warning"
                icon={AlertTriangle}
                title={t(
                  (summary.uncostedRevenue ?? 0) < 0
                    ? 'margin.uncostedNotice.returnsOnly'
                    : (summary.uncostedRevenue ?? 0) === 0
                      ? 'margin.uncostedNotice.zeroNet'
                      : 'margin.uncostedNotice.title',
                  {
                    amount: formatCurrency(Math.abs(summary.uncostedRevenue ?? 0)),
                    count: uncostedProductCount || summary.uncostedProductCount || 1,
                  }
                )}
                action={
                  <div className="flex flex-wrap items-center gap-2">
                    {uncostedProductCount > 0 && (
                      <Button
                        type="button"
                        size="compact"
                        variant={showingUncosted ? 'primary' : 'outline'}
                        onClick={() => {
                          setOnlyLosses(false);
                          setOnlyUncosted(current => !current);
                        }}
                      >
                        {t('margin.uncostedNotice.viewInReport', { count: uncostedProductCount })}
                      </Button>
                    )}
                    <Link
                      to="/products?missingCost=1"
                      className="btn-outline inline-flex items-center rounded-lg px-3 py-1.5 text-xs font-semibold"
                    >
                      {t('margin.uncostedNotice.viewInCatalog')}
                    </Link>
                  </div>
                }
              />
            </div>
          )}

          <section className="card space-y-4 p-6" data-testid="margin-by-payment-method">
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div className="space-y-1">
                <h2 className="pv-title text-lg">{t('margin.byPaymentMethod.title')}</h2>
                <p className="text-xs leading-5 text-secondary-500">
                  {t('margin.byPaymentMethod.note')}
                </p>
              </div>
              {byPaymentMethod.length > 0 && (
                <Button
                  type="button"
                  size="compact"
                  variant="outline"
                  data-testid="margin-export-methods-csv"
                  disabled={stale}
                  onClick={handleExportPaymentMethods}
                >
                  <Download className="h-3.5 w-3.5" aria-hidden="true" />
                  {t('margin.byPaymentMethod.exportCsv')}
                </Button>
              )}
            </div>
            {byPaymentMethod.length === 0 ? (
              <EmptyState
                icon={Landmark}
                title={t('margin.byPaymentMethod.emptyTitle')}
                description={t('margin.byPaymentMethod.emptyState')}
              />
            ) : (
              <PaymentMethodProfitTable
                rows={byPaymentMethod}
                channels={byPaymentChannel}
                selectedMethod={selectedMethod}
                onSelectMethod={setSelectedMethod}
              />
            )}
          </section>

          <section className="card space-y-4 p-6">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="space-y-1">
                <h2 className="pv-title text-lg">{t('margin.byProduct.title')}</h2>
                {visibleProducts.length < matchingProductCount && (
                  <p
                    className="text-xs leading-5 text-secondary-500"
                    data-testid="margin-products-range"
                  >
                    {t(
                      showingLosses
                        ? 'margin.byProduct.showingLosses'
                        : showingUncosted
                          ? 'margin.byProduct.showingUncosted'
                          : 'margin.byProduct.showingTop',
                      { shown: visibleProducts.length, total: matchingProductCount }
                    )}
                  </p>
                )}
              </div>
              {products.length > 0 && (
                <div className="flex flex-wrap gap-2">
                  {losingProductCount > 0 && (
                    <Button
                      type="button"
                      size="compact"
                      variant={showingLosses ? 'primary' : 'outline'}
                      aria-pressed={showingLosses}
                      data-testid="margin-only-losses"
                      onClick={() => {
                        setOnlyUncosted(false);
                        setOnlyLosses(current => !current);
                      }}
                    >
                      {t('margin.byProduct.onlyLosses', { total: losingProductCount })}
                    </Button>
                  )}
                  {uncostedProductCount > 0 && (
                    <Button
                      type="button"
                      size="compact"
                      variant={showingUncosted ? 'primary' : 'outline'}
                      aria-pressed={showingUncosted}
                      data-testid="margin-only-uncosted"
                      onClick={() => {
                        setOnlyLosses(false);
                        setOnlyUncosted(current => !current);
                      }}
                    >
                      {t('margin.byProduct.onlyUncosted', { total: uncostedProductCount })}
                    </Button>
                  )}
                  <Button
                    type="button"
                    size="compact"
                    variant="outline"
                    data-testid="margin-export-products-csv"
                    disabled={stale}
                    onClick={handleExportProducts}
                  >
                    <Download className="h-3.5 w-3.5" aria-hidden="true" />
                    {t('margin.byProduct.exportCsv')}
                  </Button>
                </div>
              )}
            </div>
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
                    {visibleProducts.map(row => (
                      <tr key={row.productId}>
                        <td className="pname">
                          {row.name}
                          <span className="muted"> · {row.sku}</span>
                        </td>
                        <td className="num">{row.quantity}</td>
                        <td className="num">{formatCurrency(row.revenue)}</td>
                        <td className="num">{formatCurrency(row.cogs)}</td>
                        <td className="num">
                          {row.grossMarginPct === null ? '—' : formatCurrency(row.grossProfit)}
                        </td>
                        <td className="num">
                          {row.grossMarginPct === null ? (
                            <Badge variant="warning">{t('margin.byProduct.noCost')}</Badge>
                          ) : (
                            <span className="inline-flex items-center justify-end gap-1.5">
                              <span>{formatPercent(row.grossMarginPct)}</span>
                              {((row.uncostedRevenue ?? 0) !== 0 ||
                                (row.uncostedLineCount ?? 0) > 0) && (
                                <Badge variant="warning">
                                  {t('margin.byProduct.partialNoCost')}
                                </Badge>
                              )}
                            </span>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>

          {inventoryShrinkage && (
            <ProfitMarginShrinkageSection
              shrinkage={inventoryShrinkage}
              fromDate={fromDate}
              toDate={toDate}
              stale={stale}
              paymentMethodFiltered={selectedMethod !== null}
            />
          )}
        </>
      )}
    </div>
  );
}
