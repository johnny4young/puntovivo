import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import {
  ArrowUpRight,
  Download,
  PackageMinus,
  Scale,
  TrendingDown,
  TrendingUp,
} from 'lucide-react';
import { Badge, Button, KpiTile } from '@/components/ui';
import { formatCurrency, formatDate, formatNumber, formatPercent } from '@/lib/utils';
import { exportToCSV } from '@/services/export/exportService';

type ProfitMarginShrinkage =
  inferRouterOutputs<AppRouter>['reports']['profit']['margin']['inventoryShrinkage'];

export interface ProfitMarginShrinkageSectionProps {
  shrinkage: ProfitMarginShrinkage;
  fromDate: string;
  toDate: string;
  stale: boolean;
  /** The bridge always uses every payment method; say so when the KPIs above are filtered. */
  paymentMethodFiltered: boolean;
}

function formatBaseQuantity(quantity: number, unitAbbreviation: string | null): string {
  const formatted = formatNumber(quantity);
  return unitAbbreviation ? `${formatted} ${unitAbbreviation}` : formatted;
}

export function ProfitMarginShrinkageSection({
  shrinkage,
  fromDate,
  toDate,
  stale,
  paymentMethodFiltered,
}: ProfitMarginShrinkageSectionProps): React.ReactElement {
  const { t } = useTranslation('reports');
  const commercialGrossLabel = t(
    paymentMethodFiltered
      ? 'margin.shrinkage.bridge.commercialGrossAllMethods'
      : 'margin.shrinkage.bridge.commercialGross'
  );
  const hasMovements = shrinkage.totalMovements > 0;
  const transferReasonRow = shrinkage.byReason.find(row => row.reason === 'transfer_shortage');
  const totalTransferShortages =
    transferReasonRow?.movementCount ?? shrinkage.transferShortages.length;
  const isTransferShortagesTruncated = totalTransferShortages > shrinkage.transferShortages.length;
  const transferShortagesHeading = isTransferShortagesTruncated
    ? t('margin.shrinkage.transferShortagesTitleTruncated', {
        shown: shrinkage.transferShortages.length,
        total: totalTransferShortages,
      })
    : t('margin.shrinkage.transferShortagesTitle');

  const handleExportShrinkageCsv = () => {
    if (!hasMovements) return;
    const rows: Array<{
      section: string;
      label: string;
      movements: number | string;
      quantity: number | string;
      amount: number | string;
    }> = [
      {
        section: t('margin.shrinkage.csvSections.bridge'),
        label: commercialGrossLabel,
        movements: '',
        quantity: '',
        amount: shrinkage.commercialGrossProfit,
      },
      {
        section: t('margin.shrinkage.csvSections.bridge'),
        label: t('margin.shrinkage.bridge.shrinkageCost'),
        movements: shrinkage.totalMovements,
        quantity: '',
        amount: -shrinkage.totalCost,
      },
      {
        section: t('margin.shrinkage.csvSections.bridge'),
        label: t('margin.shrinkage.bridge.netMerchandise'),
        movements: '',
        quantity: '',
        amount: shrinkage.netMerchandiseProfit,
      },
    ];

    for (const row of shrinkage.byReason) {
      rows.push({
        section: t('margin.shrinkage.csvSections.byReason'),
        label: t(`margin.shrinkage.reasons.${row.reason}`),
        movements: row.movementCount,
        quantity: row.quantity,
        amount: row.cost,
      });
    }

    for (const item of shrinkage.topProducts) {
      rows.push({
        section: t('margin.shrinkage.csvSections.topProducts'),
        label: `${item.name} (${item.sku})`,
        movements: item.movementCount,
        quantity: formatBaseQuantity(item.quantity, item.unitAbbreviation),
        amount: item.cost,
      });
    }

    for (const item of shrinkage.transferShortages) {
      rows.push({
        section: transferShortagesHeading,
        label: `${formatDate(item.receivedAt)} · ${item.fromSiteName} → ${item.toSiteName} · ${item.productName} (${item.productSku})`,
        movements: 1,
        quantity: formatBaseQuantity(item.quantity, item.unitAbbreviation),
        amount: item.unvalued ? t('margin.shrinkage.unvaluedCost') : item.cost,
      });
    }

    exportToCSV(
      rows,
      [
        { key: 'section', header: t('margin.shrinkage.columns.section') },
        { key: 'label', header: t('margin.shrinkage.columns.label') },
        { key: 'movements', header: t('margin.shrinkage.columns.movements') },
        { key: 'quantity', header: t('margin.shrinkage.columns.quantity') },
        { key: 'amount', header: t('margin.shrinkage.columns.cost') },
      ],
      `${t('margin.shrinkage.filename')}-${fromDate}-${toDate}`,
      { includeTimestamp: false }
    );
  };

  return (
    <section className="card space-y-5 p-6" data-testid="margin-inventory-shrinkage">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="pv-title text-lg">{t('margin.shrinkage.title')}</h2>
          <Badge variant="neutral">
            {t('margin.shrinkage.periodRange', { from: fromDate, to: toDate })}
          </Badge>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Link
            to="/inventory?view=movements"
            className="inline-flex items-center gap-1 rounded-lg border border-secondary-200 px-2.5 py-1.5 text-xs font-medium text-secondary-700 hover:bg-secondary-50"
            data-testid="margin-shrinkage-movements-link"
          >
            {t('margin.shrinkage.viewMovements')}
            <ArrowUpRight className="h-3.5 w-3.5" aria-hidden="true" />
          </Link>
          {hasMovements && (
            <Button
              type="button"
              size="compact"
              variant="outline"
              data-testid="margin-export-shrinkage-csv"
              disabled={stale}
              onClick={handleExportShrinkageCsv}
            >
              <Download className="h-3.5 w-3.5" aria-hidden="true" />
              {t('margin.shrinkage.exportCsv')}
            </Button>
          )}
        </div>
      </div>

      {!hasMovements ? (
        <p
          className="flex items-center gap-2 text-sm text-secondary-600"
          data-testid="margin-shrinkage-empty"
        >
          <PackageMinus className="h-4 w-4 shrink-0 text-secondary-400" aria-hidden="true" />
          {t('margin.shrinkage.emptyLine')}
        </p>
      ) : (
        <>
          <div
            className="pv-kpis grid grid-cols-1 md:grid-cols-3"
            data-testid="margin-shrinkage-bridge"
          >
            <KpiTile
              icon={TrendingUp}
              label={commercialGrossLabel}
              value={formatCurrency(shrinkage.commercialGrossProfit)}
              context={formatPercent(shrinkage.commercialGrossMarginPct)}
              tone={shrinkage.commercialGrossProfit >= 0 ? 'success' : 'danger'}
              mono
            />
            <KpiTile
              icon={TrendingDown}
              label={t('margin.shrinkage.bridge.shrinkageCost')}
              value={`− ${formatCurrency(shrinkage.totalCost)}`}
              context={t('margin.shrinkage.bridge.movementsCount', {
                count: shrinkage.totalMovements,
              })}
              tone={shrinkage.totalCost > 0 ? 'warning' : 'ink'}
              mono
            />
            <KpiTile
              icon={Scale}
              label={t('margin.shrinkage.bridge.netMerchandise')}
              value={formatCurrency(shrinkage.netMerchandiseProfit)}
              context={formatPercent(shrinkage.netMerchandiseMarginPct)}
              tone={shrinkage.netMerchandiseProfit >= 0 ? 'primary' : 'danger'}
              mono
            />
          </div>

          {shrinkage.unvaluedMovementCount > 0 && (
            <p
              className="rounded-lg border border-warning-200 bg-warning-50/70 px-3 py-2 text-xs text-warning-900"
              data-testid="margin-shrinkage-unvalued"
            >
              {t('margin.shrinkage.unvaluedNotice', { count: shrinkage.unvaluedMovementCount })}
            </p>
          )}

          <div className="overflow-x-auto">
            <table className="pv-table" data-testid="margin-shrinkage-reasons">
              <thead>
                <tr>
                  <th>{t('margin.shrinkage.columns.reason')}</th>
                  <th className="num">{t('margin.shrinkage.columns.movements')}</th>
                  <th className="num">{t('margin.shrinkage.columns.quantity')}</th>
                  <th className="num">{t('margin.shrinkage.columns.cost')}</th>
                </tr>
              </thead>
              <tbody>
                {shrinkage.byReason.map(row => (
                  <tr key={row.reason}>
                    <td className="font-medium">{t(`margin.shrinkage.reasons.${row.reason}`)}</td>
                    <td className="num">{row.movementCount}</td>
                    <td className="num">{formatBaseQuantity(row.quantity, null)}</td>
                    <td className="num">{formatCurrency(row.cost)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          {shrinkage.topProducts.length > 0 && (
            <div className="space-y-2">
              <h3 className="pv-kicker">{t('margin.shrinkage.topProductsTitle')}</h3>
              <div className="overflow-x-auto">
                <table className="pv-table" data-testid="margin-shrinkage-products">
                  <thead>
                    <tr>
                      <th>{t('margin.shrinkage.columns.product')}</th>
                      <th>{t('margin.shrinkage.columns.reason')}</th>
                      <th className="num">{t('margin.shrinkage.columns.movements')}</th>
                      <th className="num">{t('margin.shrinkage.columns.quantity')}</th>
                      <th className="num">{t('margin.shrinkage.columns.cost')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {shrinkage.topProducts.map(item => (
                      <tr key={item.productId}>
                        <td className="pname">
                          {item.name}
                          <span className="muted"> · {item.sku}</span>
                        </td>
                        <td>
                          <Badge variant="neutral">
                            {t(`margin.shrinkage.reasons.${item.primaryReason}`)}
                          </Badge>
                        </td>
                        <td className="num">{item.movementCount}</td>
                        <td className="num">
                          {formatBaseQuantity(item.quantity, item.unitAbbreviation)}
                        </td>
                        <td className="num">{formatCurrency(item.cost)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}

          {shrinkage.transferShortages.length > 0 && (
            <div className="space-y-2">
              <h3 className="pv-kicker">{transferShortagesHeading}</h3>
              <div className="overflow-x-auto">
                <table className="pv-table" data-testid="margin-shrinkage-transfers">
                  <thead>
                    <tr>
                      <th>{t('margin.shrinkage.columns.route')}</th>
                      <th>{t('margin.shrinkage.columns.product')}</th>
                      <th>{t('margin.shrinkage.columns.receivedAt')}</th>
                      <th className="num">{t('margin.shrinkage.columns.quantity')}</th>
                      <th className="num">{t('margin.shrinkage.columns.cost')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {shrinkage.transferShortages.map(item => (
                      <tr key={item.transferItemId}>
                        <td className="font-medium">
                          {item.fromSiteName} → {item.toSiteName}
                        </td>
                        <td className="pname">
                          {item.productName}
                          <span className="muted"> · {item.productSku}</span>
                        </td>
                        <td>{formatDate(item.receivedAt)}</td>
                        <td className="num">
                          {formatBaseQuantity(item.quantity, item.unitAbbreviation)}
                        </td>
                        <td className="num">
                          {item.unvalued
                            ? t('margin.shrinkage.unvaluedCost')
                            : formatCurrency(item.cost)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}
        </>
      )}
    </section>
  );
}
