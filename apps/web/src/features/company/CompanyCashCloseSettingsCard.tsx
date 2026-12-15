/**
 * Admin-only card for the tenant's cash-close policy.
 *
 * Sits inside `CompanyPage`'s "general" tab. Reads `cashCloseSettings.get`,
 * writes via `cashCloseSettings.update`, and invalidates the query on
 * success so admins see the persisted value immediately.
 *
 * v1 surfaces a single switch — blind close (default ON). ON keeps the
 * anti-fraud discipline: cashiers count the till without seeing the
 * expected balance and only managers/admins get the live over/short
 * semaphore. OFF shows the live semaphore to every role (owner-operated
 * shops that prefer speed over the control).
 *
 * Note: like the restaurant service-charge rate, the value that drives the
 * POS modal flows through the `auth.me` session payload (cached on login).
 * Cashiers see the change on their next login; admins refresh the page.
 */
import { useState } from 'react';
import { EyeOff } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { Button } from '@/components/ui';
import { useToast } from '@/components/feedback/ToastProvider';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import { defaultCashRoundingStep } from '@/lib/money';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import { formatCurrency } from '@/lib/utils';

const COMMISSION_METHODS = ['card', 'transfer', 'cash', 'credit', 'other'] as const;
type CommissionMethod = (typeof COMMISSION_METHODS)[number];

export function CompanyCashCloseSettingsCard() {
  const { t } = useTranslation(['settings', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const { currency } = useResolvedLocale();
  const coinStep = defaultCashRoundingStep(currency);

  const settingsQuery = trpc.cashCloseSettings.get.useQuery();
  const blindClose = settingsQuery.data?.blindClose ?? true;
  const cashRoundingStep = settingsQuery.data?.cashRoundingStep ?? null;
  const allowManagersProfitInDayClose = settingsQuery.data?.allowManagersProfitInDayClose ?? false;
  const serverFeeRates = settingsQuery.data?.paymentFeeRates ?? {};
  const [feeDraft, setFeeDraft] = useState<Partial<Record<CommissionMethod, string>>>({});

  const updateMutation = trpc.cashCloseSettings.update.useMutation({
    onMutate: async next => {
      await utils.cashCloseSettings.get.cancel();
      const previous = utils.cashCloseSettings.get.getData();
      utils.cashCloseSettings.get.setData(undefined, old =>
        old
          ? {
              ...old,
              ...(next.blindClose !== undefined ? { blindClose: next.blindClose } : {}),
              ...(next.cashRoundingStep !== undefined
                ? { cashRoundingStep: next.cashRoundingStep }
                : {}),
              ...(next.allowManagersProfitInDayClose !== undefined
                ? { allowManagersProfitInDayClose: next.allowManagersProfitInDayClose }
                : {}),
              ...(next.paymentFeeRates !== undefined
                ? {
                    paymentFeeRates: Object.fromEntries(
                      Object.entries(next.paymentFeeRates).filter(
                        (entry): entry is [string, number] =>
                          typeof entry[1] === 'number' && entry[1] > 0
                      )
                    ),
                  }
                : {}),
            }
          : old
      );
      return { previous };
    },
    onSuccess: () => {
      setFeeDraft({});
      toast.success({ title: t('settings:company.cashClose.toast.saved') });
    },
    onError: (error, _variables, context) => {
      if (context?.previous) {
        utils.cashCloseSettings.get.setData(undefined, context.previous);
      }
      onErrorToast(toast, t, {
        titleKey: 'settings:company.cashClose.toast.saveError',
      })(error);
    },
    onSettled: () => utils.cashCloseSettings.get.invalidate(),
  });

  const disabled = settingsQuery.isLoading || updateMutation.isPending;
  const formattedStep = coinStep !== null ? formatCurrency(coinStep) : '';
  const hasDraftFees = Object.keys(feeDraft).length > 0;

  const getFeeDisplay = (method: CommissionMethod): string => {
    if (feeDraft[method] !== undefined) return feeDraft[method]!;
    const stored = serverFeeRates[method];
    return stored && stored > 0 ? String(stored) : '';
  };

  const handleSaveCommissions = () => {
    // The server merges this patch, so rates the card does not show are kept.
    const nextRates: Record<string, number> = {};
    for (const method of COMMISSION_METHODS) {
      const raw = getFeeDisplay(method).trim().replace(',', '.');
      if (!raw) {
        nextRates[method] = 0;
        continue;
      }
      const parsed = Number(raw);
      if (!Number.isFinite(parsed) || parsed < 0 || parsed > 100) {
        toast.error({ title: t('settings:company.cashClose.toast.invalidCommission') });
        return;
      }
      nextRates[method] = Math.round(parsed * 100) / 100;
    }
    updateMutation.mutate({ paymentFeeRates: nextRates });
  };

  return (
    <section className="rounded-2xl border border-line bg-surface p-6">
      <div className="flex items-start gap-3">
        <span className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-xl bg-primary-50 text-primary-700">
          <EyeOff className="h-5 w-5" aria-hidden="true" />
        </span>
        <div>
          <h2 className="pv-title text-lg">{t('settings:company.cashClose.title')}</h2>
          <p className="mt-1 text-sm text-fg3">{t('settings:company.cashClose.description')}</p>
        </div>
      </div>

      <div className="mt-5 space-y-4">
        <label className="flex items-start gap-3">
          <input
            type="checkbox"
            className="mt-0.5 h-4 w-4 rounded border-line accent-[var(--primary)]"
            checked={blindClose}
            disabled={disabled}
            data-testid="cash-close-blind-toggle"
            onChange={event => updateMutation.mutate({ blindClose: event.target.checked })}
          />
          <span>
            <span className="block text-sm font-medium text-fg1">
              {t('settings:company.cashClose.blindLabel')}
            </span>
            <span className="mt-0.5 block text-[12.5px] text-fg3">
              {blindClose
                ? t('settings:company.cashClose.blindOnHint')
                : t('settings:company.cashClose.blindOffHint')}
            </span>
          </span>
        </label>
        {coinStep !== null ? (
          <label className="flex items-start gap-3">
            <input
              type="checkbox"
              className="mt-0.5 h-4 w-4 rounded border-line accent-[var(--primary)]"
              checked={cashRoundingStep !== null}
              disabled={disabled}
              data-testid="cash-close-rounding-toggle"
              onChange={event =>
                updateMutation.mutate({
                  cashRoundingStep: event.target.checked ? coinStep : null,
                })
              }
            />
            <span>
              <span className="block text-sm font-medium text-fg1">
                {t('settings:company.cashClose.cashRoundingLabel', { step: formattedStep })}
              </span>
              <span className="mt-0.5 block text-[12.5px] text-fg3">
                {cashRoundingStep !== null
                  ? t('settings:company.cashClose.cashRoundingOnHint', { step: formattedStep })
                  : t('settings:company.cashClose.cashRoundingOffHint')}
              </span>
            </span>
          </label>
        ) : null}
        <label className="flex items-start gap-3">
          <input
            type="checkbox"
            className="mt-0.5 h-4 w-4 rounded border-line accent-[var(--primary)]"
            checked={allowManagersProfitInDayClose}
            disabled={disabled}
            data-testid="cash-close-managers-profit-toggle"
            onChange={event =>
              updateMutation.mutate({ allowManagersProfitInDayClose: event.target.checked })
            }
          />
          <span>
            <span className="block text-sm font-medium text-fg1">
              {t('settings:company.cashClose.allowManagersProfitLabel')}
            </span>
            <span className="mt-0.5 block text-[12.5px] text-fg3">
              {allowManagersProfitInDayClose
                ? t('settings:company.cashClose.allowManagersProfitOnHint')
                : t('settings:company.cashClose.allowManagersProfitOffHint')}
            </span>
          </span>
        </label>

        <div className="border-t border-line pt-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <p className="text-sm font-medium text-fg1">
                {t('settings:company.cashClose.commissionsTitle')}
              </p>
              <p className="mt-0.5 text-[12.5px] text-fg3">
                {t('settings:company.cashClose.commissionsHint')}
              </p>
            </div>
            <Button
              type="button"
              size="compact"
              variant="outline"
              disabled={disabled || !hasDraftFees}
              data-testid="cash-close-commissions-save"
              onClick={handleSaveCommissions}
            >
              {t('settings:company.cashClose.commissionsSave')}
            </Button>
          </div>
          <div className="mt-3 grid grid-cols-2 gap-3 sm:grid-cols-5">
            {COMMISSION_METHODS.map(method => (
              <label key={method} className="block">
                <span className="block text-xs font-medium text-fg2">
                  {t(`settings:company.cashClose.commissionMethods.${method}`)}
                </span>
                <input
                  type="number"
                  min={0}
                  max={100}
                  step="0.01"
                  placeholder="0"
                  disabled={disabled}
                  data-testid={`commission-rate-${method}`}
                  className="input mt-1 w-full tabular-nums"
                  value={getFeeDisplay(method)}
                  onChange={event =>
                    setFeeDraft(prev => ({ ...prev, [method]: event.target.value }))
                  }
                />
              </label>
            ))}
          </div>
        </div>
        <p className="mt-3 text-[11.5px] text-secondary-500">
          {t('settings:company.cashClose.sessionNote')}
        </p>
      </div>
    </section>
  );
}
