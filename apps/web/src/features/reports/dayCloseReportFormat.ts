import { formatCurrency, getActiveTenantLocale } from '@/lib/utils';

export const SECTION_CLASS = 'card space-y-4 p-5 sm:p-6';
export const METRIC_CLASS = 'rounded-2xl border border-secondary-200 bg-secondary-50/70 p-4';
// A whole amount drops the empty cents, and real cents always stay visible on this evidence.
export function formatReportMoney(amount: number, currencyCode: string): string {
  return formatCurrency(
    amount,
    currencyCode,
    undefined,
    Number.isInteger(amount) ? getActiveTenantLocale()?.displayDecimals : 2
  );
}
