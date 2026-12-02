import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import { useTranslation } from 'react-i18next';
import { formatCurrency, formatPercent } from '@/lib/utils';

type ProfitMarginReport = inferRouterOutputs<AppRouter>['reports']['profit']['margin'];
export type PaymentMethodProfitRow = ProfitMarginReport['byPaymentMethod'][number];
export type PaymentMethodProfitSummary = Pick<
  ProfitMarginReport['summary'],
  'revenue' | 'cogs' | 'grossProfit' | 'grossMarginPct'
>;

interface PaymentMethodProfitTableProps {
  rows: readonly PaymentMethodProfitRow[];
  summary?: PaymentMethodProfitSummary;
  formatMoney?: (amount: number) => string;
}

export function PaymentMethodProfitTable({
  rows,
  summary,
  formatMoney = value => formatCurrency(value),
}: PaymentMethodProfitTableProps) {
  const { t } = useTranslation('reports');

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
            <th className="num">{t('margin.byPaymentMethod.columns.margin')}</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(row => (
            <tr key={row.method}>
              <td className="pname">{t(`dayClose.paymentMethods.${row.method}`)}</td>
              <td className="num">{row.salesCount}</td>
              <td className="num">{formatMoney(row.revenue)}</td>
              <td className="num">{formatMoney(row.cogs)}</td>
              <td
                className={`num font-medium ${row.grossProfit < 0 ? 'text-danger-700' : 'text-secondary-950'}`}
              >
                {formatMoney(row.grossProfit)}
              </td>
              <td className="num">{formatPercent(row.grossMarginPct)}</td>
            </tr>
          ))}
        </tbody>
        {summary && (
          <tfoot>
            <tr className="border-t border-secondary-200 font-semibold text-secondary-950">
              <td className="pname">{t('margin.byPaymentMethod.total')}</td>
              {/* Split-tender sales appear in several rows, so counts do not sum. */}
              <td className="num" />
              <td className="num">{formatMoney(summary.revenue)}</td>
              <td className="num">{formatMoney(summary.cogs)}</td>
              <td className={`num ${summary.grossProfit < 0 ? 'text-danger-700' : ''}`}>
                {formatMoney(summary.grossProfit)}
              </td>
              <td className="num">{formatPercent(summary.grossMarginPct)}</td>
            </tr>
          </tfoot>
        )}
      </table>
    </div>
  );
}
