import { useWatch, type UseFormReturn } from 'react-hook-form';
import { useTranslation } from 'react-i18next';

import type { VatRateFormValues } from './vatRateForm.types';
import type { VatRateUsageProduct } from './vatRateImpact';
import { VatRateImpactTable } from './VatRateImpactTable';

export interface VatRateUsage {
  total: number;
  /** Products that still charge a percentage the rate no longer has. */
  outdated: number;
  items: VatRateUsageProduct[];
}

interface VatRateProductsNoticeProps {
  form: UseFormReturn<VatRateFormValues>;
  savedRate: number;
  usage: VatRateUsage;
}

/**
 * Products keep the percentage they were saved with. This says how many use the
 * rate being edited and lets the administrator change them in the same step.
 */
export function VatRateProductsNotice({ form, savedRate, usage }: VatRateProductsNoticeProps) {
  const { t } = useTranslation('vatRates');
  const rate = useWatch({ control: form.control, name: 'rate' });
  const isValidRate = Number.isFinite(rate) && rate >= 0 && rate <= 100;
  const rateChanged = isValidRate && rate !== savedRate;

  if (usage.total === 0 || !isValidRate || (!rateChanged && usage.outdated === 0)) return null;
  const affected = rateChanged ? usage.total : usage.outdated;

  return (
    <section
      className="space-y-3 rounded-xl border border-warning-200 bg-warning-50 p-4"
      aria-label={t('productsNotice.label')}
      data-testid="vat-rate-products-notice"
    >
      <p className="text-sm font-medium text-warning-700">
        {rateChanged
          ? t('productsNotice.usage', { count: affected })
          : t('productsNotice.outdated', { count: affected })}
      </p>
      <VatRateImpactTable products={usage.items} nextRate={rate} />
      {affected > usage.items.length ? (
        <p className="text-xs text-secondary-700">
          {t('productsNotice.sample', { shown: usage.items.length, total: affected })}
        </p>
      ) : null}
      <label className="flex items-start gap-3 text-sm font-medium text-secondary-900">
        <input
          type="checkbox"
          className="mt-0.5 h-4 w-4 rounded border-secondary-300"
          {...form.register('applyToProducts')}
        />
        {t('productsNotice.apply', { count: affected, rate })}
      </label>
      <p className="text-xs leading-5 text-secondary-700">{t('productsNotice.someOnly')}</p>
      <p className="text-xs leading-5 text-secondary-700">{t('impact.timing')}</p>
    </section>
  );
}
