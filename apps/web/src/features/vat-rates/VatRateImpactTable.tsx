import { useTranslation } from 'react-i18next';

import { usePriceIncludesTax } from '@/features/pricing/PricingContext';
import { formatCurrency } from '@/lib/utils';
import { vatRateImpact, type VatRateUsageProduct } from './vatRateImpact';

interface VatRateImpactTableProps {
  products: readonly VatRateUsageProduct[];
  /** Null while the administrator has not chosen the new rate. */
  nextRate: number | null;
  selection?: {
    selectedIds: ReadonlySet<string>;
    onToggle: (id: string) => void;
    onToggleAll: () => void;
    disabled: boolean;
  };
}

/** Shows, per product, what the customer pays and what the shop keeps with the new rate. */
export function VatRateImpactTable({ products, nextRate, selection }: VatRateImpactTableProps) {
  const { t } = useTranslation('vatRates');
  const priceIncludesTax = usePriceIncludesTax();
  const showChange = nextRate !== null;
  const allSelected =
    selection !== undefined && products.every(product => selection.selectedIds.has(product.id));
  const change = (before: string, after: string) =>
    before === after ? before : t('impact.change', { before, after });

  return (
    <div className="space-y-2">
      {showChange ? (
        <p className="text-sm leading-6 text-secondary-700">
          {priceIncludesTax ? t('impact.inclusiveNote') : t('impact.exclusiveNote')}
        </p>
      ) : null}
      <div className="max-h-80 overflow-auto rounded-xl border border-line">
        <table className="min-w-full text-left text-sm">
          <thead className="bg-secondary-50 text-xs text-secondary-600">
            <tr>
              {selection ? (
                <th className="px-3 py-2">
                  <input
                    type="checkbox"
                    className="h-4 w-4"
                    aria-label={t('move.selectAll')}
                    checked={allSelected}
                    disabled={selection.disabled}
                    onChange={selection.onToggleAll}
                  />
                </th>
              ) : null}
              <th className="px-3 py-2">{t('impact.columns.product')}</th>
              <th className="px-3 py-2">{t('impact.columns.tax')}</th>
              <th className="px-3 py-2 text-right">{t('impact.columns.customer')}</th>
              <th className="px-3 py-2 text-right">{t('impact.columns.net')}</th>
              {showChange && priceIncludesTax ? (
                <th className="px-3 py-2 text-right">{t('impact.columns.priceToKeep')}</th>
              ) : null}
            </tr>
          </thead>
          <tbody className="divide-y divide-line bg-surface">
            {products.map(product => {
              const impact = vatRateImpact(
                product,
                nextRate ?? product.componentRate,
                priceIncludesTax
              );
              return (
                <tr key={product.id} data-testid={`vat-rate-impact-${product.sku}`}>
                  {selection ? (
                    <td className="px-3 py-2">
                      <input
                        type="checkbox"
                        className="h-4 w-4"
                        aria-label={t('move.selectProduct', { name: product.name })}
                        checked={selection.selectedIds.has(product.id)}
                        disabled={selection.disabled}
                        onChange={() => selection.onToggle(product.id)}
                      />
                    </td>
                  ) : null}
                  <td className="px-3 py-2">
                    <p className="font-medium text-secondary-900">{product.name}</p>
                    <p className="text-xs text-secondary-500">
                      {[
                        product.sku,
                        product.categoryName,
                        product.isActive ? null : t('columns.inactive'),
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                    </p>
                  </td>
                  <td className="whitespace-nowrap px-3 py-2 tabular-nums">
                    {change(
                      t('columns.percentageValue', { value: impact.taxBefore }),
                      t('columns.percentageValue', { value: impact.taxAfter })
                    )}
                  </td>
                  <td className="whitespace-nowrap px-3 py-2 text-right tabular-nums">
                    {change(
                      formatCurrency(impact.customerBefore),
                      formatCurrency(impact.customerAfter)
                    )}
                  </td>
                  <td className="whitespace-nowrap px-3 py-2 text-right tabular-nums">
                    {change(formatCurrency(impact.netBefore), formatCurrency(impact.netAfter))}
                  </td>
                  {showChange && priceIncludesTax ? (
                    <td className="whitespace-nowrap px-3 py-2 text-right tabular-nums">
                      {formatCurrency(impact.priceToKeepNet)}
                    </td>
                  ) : null}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
