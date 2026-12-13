/**
 * `useTenantSettings` is now a thin compatibility wrapper
 * over `useResolvedLocale` (the canonical  entry point).
 * Consumers like `DashboardPage` keep the existing API shape but the
 * underlying formatters read the tenant's resolved locale instead of
 * the stale `tenants.settings` JSON blob.
 *
 * New code should prefer `useResolvedLocale()` + the plain
 * `formatCurrency` / `formatDate` / `formatDateTime` from
 * `@/lib/utils` (they read the same module-level singleton
 * `LocaleProvider` maintains).
 */

import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import { formatCurrency as formatCurrencyUtil, formatDateTime } from '@/lib/utils';

export function useTenantSettings() {
  // Subscribes the caller to locale changes: the formatters read the
  // LocaleProvider singleton, which on its own would not re-render it.
  useResolvedLocale();

  // `formatCurrency` without a currency argument falls through to the
  // LocaleProvider singleton — guarantees the amount renders in the
  // tenant's resolved currency regardless of what the legacy JSON
  // blob still holds.
  const formatCurrency = (amount: number) => formatCurrencyUtil(amount);
  const formatTenantDateTime = (date: Date | string) => formatDateTime(date);

  return {
    formatCurrency,
    formatDateTime: formatTenantDateTime,
  };
}
