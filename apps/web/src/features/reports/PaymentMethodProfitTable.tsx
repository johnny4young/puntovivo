import { Fragment } from 'react';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import { useTranslation } from 'react-i18next';
import { formatCurrency, formatPercent } from '@/lib/utils';
import { isPurelyUncostedRow } from './profitMarginHelpers';

type ProfitMarginReport = inferRouterOutputs<AppRouter>['reports']['profit']['margin'];
export type PaymentMethodProfitRow = ProfitMarginReport['byPaymentMethod'][number];
export type PaymentChannelProfitRow = ProfitMarginReport['byPaymentChannel'][number];
export type PaymentMethodProfitSummary = Pick<
  ProfitMarginReport['summary'],
  'revenue' | 'cogs' | 'grossProfit' | 'grossMarginPct' | 'fees' | 'netProfit' | 'netMarginPct'
> & {
  costedRevenue?: number;
  uncostedRevenue?: number;
  uncostedLineCount?: number;
  costedFees?: number;
};

interface PaymentMethodProfitTableProps {
  rows: readonly PaymentMethodProfitRow[];
  channels?: readonly PaymentChannelProfitRow[];
  summary?: PaymentMethodProfitSummary;
  formatMoney?: (amount: number) => string;
  selectedMethod?: PaymentMethodProfitRow['method'] | null;
  onSelectMethod?: (method: PaymentMethodProfitRow['method'] | null) => void;
}

export function PaymentMethodProfitTable({
  rows,
  channels = [],
  summary,
  formatMoney = value => formatCurrency(value),
  selectedMethod = null,
  onSelectMethod,
}: PaymentMethodProfitTableProps) {
  const { t } = useTranslation('reports');

  const showCommissions =
    rows.some(row => row.fees !== 0) ||
    channels.some(row => row.fees !== 0) ||
    (summary?.fees ?? 0) !== 0;

  const subChannelsByMethod = new Map<
    PaymentMethodProfitRow['method'],
    PaymentChannelProfitRow[]
  >();
  for (const ch of channels) {
    const list = subChannelsByMethod.get(ch.method) ?? [];
    list.push(ch);
    subChannelsByMethod.set(ch.method, list);
  }

  return (
    <div className="overflow-x-auto">
      <table className="pv-table [&_td:first-child]:min-w-0 [&_td]:px-2 [&_th:first-child]:min-w-0 [&_th]:px-2 sm:[&_td]:px-3 sm:[&_th]:px-3">
        <thead>
          <tr>
            <th>{t('margin.byPaymentMethod.columns.method')}</th>
            <th className="num">{t('margin.byPaymentMethod.columns.sales')}</th>
            <th className="num">{t('margin.byPaymentMethod.columns.revenue')}</th>
            <th className="num">{t('margin.byPaymentMethod.columns.cogs')}</th>
            <th className="num">{t('margin.byPaymentMethod.columns.grossProfit')}</th>
            {showCommissions && (
              <>
                <th className="num">{t('margin.byPaymentMethod.columns.fees')}</th>
                <th className="num">{t('margin.byPaymentMethod.columns.netProfit')}</th>
              </>
            )}
            <th className="num">{t('margin.byPaymentMethod.columns.margin')}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(row => {
            const isSelected = selectedMethod === row.method;
            const interactive = Boolean(onSelectMethod);
            const methodChannels = subChannelsByMethod.get(row.method) ?? [];
            const hasNamedSubChannels = methodChannels.some(ch => ch.channelLabel !== null);
            const purelyUncosted = isPurelyUncostedRow(row);
            const hasSplitFees =
              !purelyUncosted &&
              row.fees !== 0 &&
              row.costedFees !== undefined &&
              row.fees !== row.costedFees;

            return (
              <Fragment key={row.method}>
                <tr
                  data-testid={`payment-method-row-${row.method}`}
                  aria-selected={interactive ? isSelected : undefined}
                  onClick={
                    onSelectMethod
                      ? () => onSelectMethod(isSelected ? null : row.method)
                      : undefined
                  }
                  className={
                    interactive
                      ? `cursor-pointer transition-colors ${
                          isSelected
                            ? 'bg-primary-50/80 font-semibold text-secondary-950'
                            : 'hover:bg-secondary-50/80'
                        }`
                      : undefined
                  }
                >
                  <td className="pname">
                    {interactive ? (
                      <button
                        type="button"
                        className="text-left font-inherit focus:outline-none focus:underline"
                        aria-pressed={isSelected}
                      >
                        {t(`dayClose.paymentMethods.${row.method}`)}
                      </button>
                    ) : (
                      t(`dayClose.paymentMethods.${row.method}`)
                    )}
                  </td>
                  <td className="num">{row.salesCount}</td>
                  <td className="num">{formatMoney(row.revenue)}</td>
                  <td className="num">{formatMoney(row.cogs)}</td>
                  <td
                    className={`num font-medium ${!purelyUncosted && row.grossProfit < 0 ? 'text-danger-700' : 'text-secondary-950'}`}
                  >
                    {purelyUncosted ? '—' : formatMoney(row.grossProfit)}
                  </td>
                  {showCommissions && (
                    <>
                      <td className="num text-secondary-600">
                        {formatMoney(row.fees)}
                        {hasSplitFees && (
                          <div className="text-[11px] text-secondary-500">
                            {t('margin.byPaymentMethod.costedFeesShort', {
                              amount: formatMoney(row.costedFees!),
                            })}
                          </div>
                        )}
                      </td>
                      <td
                        className={`num font-medium ${!purelyUncosted && row.netProfit < 0 ? 'text-danger-700' : 'text-secondary-950'}`}
                      >
                        {purelyUncosted ? '—' : formatMoney(row.netProfit)}
                      </td>
                    </>
                  )}
                  <td className="num">
                    {purelyUncosted
                      ? t('margin.byProduct.noCost')
                      : formatPercent(showCommissions ? row.netMarginPct : row.grossMarginPct)}
                  </td>
                </tr>
                {hasNamedSubChannels &&
                  methodChannels.map(ch => {
                    const chPurelyUncosted = isPurelyUncostedRow(ch);
                    const chSplitFees =
                      !chPurelyUncosted &&
                      ch.fees !== 0 &&
                      ch.costedFees !== undefined &&
                      ch.fees !== ch.costedFees;
                    return (
                      <tr
                        key={ch.channelKey}
                        data-testid={`payment-channel-row-${ch.channelKey}`}
                        className="bg-secondary-50/40 text-xs text-secondary-600"
                      >
                        <td className="pname pl-6 sm:pl-8">
                          <span className="muted">↳ </span>
                          {ch.channelLabel ?? t('margin.byPaymentMethod.unassignedChannel')}
                        </td>
                        <td className="num">{ch.salesCount}</td>
                        <td className="num">{formatMoney(ch.revenue)}</td>
                        <td className="num">{formatMoney(ch.cogs)}</td>
                        <td
                          className={`num ${!chPurelyUncosted && ch.grossProfit < 0 ? 'text-danger-700' : ''}`}
                        >
                          {chPurelyUncosted ? '—' : formatMoney(ch.grossProfit)}
                        </td>
                        {showCommissions && (
                          <>
                            <td className="num">
                              {formatMoney(ch.fees)}
                              {chSplitFees && (
                                <div className="text-[11px] text-secondary-500">
                                  {t('margin.byPaymentMethod.costedFeesShort', {
                                    amount: formatMoney(ch.costedFees!),
                                  })}
                                </div>
                              )}
                            </td>
                            <td
                              className={`num ${!chPurelyUncosted && ch.netProfit < 0 ? 'text-danger-700' : ''}`}
                            >
                              {chPurelyUncosted ? '—' : formatMoney(ch.netProfit)}
                            </td>
                          </>
                        )}
                        <td className="num">
                          {chPurelyUncosted
                            ? t('margin.byProduct.noCost')
                            : formatPercent(showCommissions ? ch.netMarginPct : ch.grossMarginPct)}
                        </td>
                      </tr>
                    );
                  })}
              </Fragment>
            );
          })}
        </tbody>
        {summary &&
          (() => {
            const summaryPurelyUncosted = isPurelyUncostedRow(summary);
            const summarySplitFees =
              !summaryPurelyUncosted &&
              summary.fees !== 0 &&
              summary.costedFees !== undefined &&
              summary.fees !== summary.costedFees;
            return (
              <tfoot>
                <tr className="border-t border-secondary-200 font-semibold text-secondary-950">
                  <td className="pname">{t('margin.byPaymentMethod.total')}</td>
                  {/* Split-tender sales appear in several rows, so counts do not sum. */}
                  <td className="num" />
                  <td className="num">{formatMoney(summary.revenue)}</td>
                  <td className="num">{formatMoney(summary.cogs)}</td>
                  <td
                    className={`num ${!summaryPurelyUncosted && summary.grossProfit < 0 ? 'text-danger-700' : ''}`}
                  >
                    {summaryPurelyUncosted ? '—' : formatMoney(summary.grossProfit)}
                  </td>
                  {showCommissions && (
                    <>
                      <td className="num">
                        {formatMoney(summary.fees)}
                        {summarySplitFees && (
                          <div className="text-[11px] font-normal text-secondary-500">
                            {t('margin.byPaymentMethod.costedFeesShort', {
                              amount: formatMoney(summary.costedFees!),
                            })}
                          </div>
                        )}
                      </td>
                      <td
                        className={`num ${!summaryPurelyUncosted && summary.netProfit < 0 ? 'text-danger-700' : ''}`}
                      >
                        {summaryPurelyUncosted ? '—' : formatMoney(summary.netProfit)}
                      </td>
                    </>
                  )}
                  <td className="num">
                    {summaryPurelyUncosted
                      ? t('margin.byProduct.noCost')
                      : formatPercent(
                          showCommissions ? summary.netMarginPct : summary.grossMarginPct
                        )}
                  </td>
                </tr>
              </tfoot>
            );
          })()}
      </table>
    </div>
  );
}
