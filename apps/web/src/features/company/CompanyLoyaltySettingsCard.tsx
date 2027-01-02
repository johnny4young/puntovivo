/**
 * Admin-only card for the tenant's loyalty program.
 *
 * Sits inside `CompanyPage`'s "general" tab beside the cash-close and
 * discount cards. Reads `loyalty.settings`, writes via
 * `loyalty.updateSettings`, and invalidates on success.
 *
 * Converts between the server's `pointsPerUnit` multiplier and the
 * operator-facing currency-per-point input, previews effective cashback in
 * real time, blocks redemption activation while `valuePerPoint` is unset,
 * and requires explicit confirmation above 10% return or when activating
 * redemption with a stored 1,000 point value.
 */
import { useState } from 'react';
import { AlertTriangle, Sparkles } from 'lucide-react';
import { useTranslation } from 'react-i18next';

import { useToast } from '@/components/feedback/ToastProvider';
import { ConfirmModal } from '@/components/form-controls/Modal';
import { roundMoney } from '@/lib/money';
import { onErrorToast } from '@/lib/mutationHelpers';
import { extractServerErrorCode, extractServerErrorDetails } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { formatCurrency } from '@/lib/utils';
import {
  calculateLoyaltyReturnPercent,
  HIGH_RETURN_CONFIRMATION_THRESHOLD_PERCENT,
  isHighLoyaltyReturn,
  isLegacyHundredPercentDefault,
  isValidCurrencyPerPoint,
  isValidPointsPerUnit,
  isValidValuePerPoint,
  MAX_CURRENCY_PER_POINT,
  MAX_VALUE_PER_POINT,
  MIN_CURRENCY_PER_POINT,
  MIN_VALUE_PER_POINT,
  requiresHighLoyaltyReturnConfirmation,
  requiresLegacyRedemptionValueConfirmation,
} from '@puntovivo/shared/loyalty-bounds';

const PREVIEW_SALE_TOTAL = 50_000;

interface LoyaltyPatch {
  enabled?: boolean;
  pointsPerUnit?: number;
  redemptionEnabled?: boolean;
  valuePerPoint?: number;
}

interface PendingConfirmation {
  kind: 'high-return' | 'legacy-value';
  patch: LoyaltyPatch;
  pointsPerUnit: number;
  returnPercent: number;
  valuePerPoint: number;
  counterpartNote: string | null;
}

/** Server rate (points per currency unit) → operator rate (currency per point). */
function toCurrencyPerPoint(pointsPerUnit: number): number {
  if (!isValidPointsPerUnit(pointsPerUnit)) return 1000;
  return Number((1 / pointsPerUnit).toPrecision(12));
}

/** Operator rate → server rate. */
function toPointsPerUnit(currencyPerPoint: number): number {
  return 1 / currencyPerPoint;
}

function formatReturnPercent(percent: number, language: string): string {
  if (percent > 0 && percent < 0.01) {
    const floor = new Intl.NumberFormat(language, {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    }).format(0.01);
    return `< ${floor}`;
  }
  return new Intl.NumberFormat(language, {
    maximumFractionDigits: 2,
  }).format(percent);
}

export function CompanyLoyaltySettingsCard() {
  const { t, i18n } = useTranslation(['loyaltySettings', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();

  const settingsQuery = trpc.loyalty.settings.useQuery();
  const persisted = settingsQuery.data;

  // Render-time sync when server truth changes (including null transitions).
  const [draftRate, setDraftRate] = useState<number>(1000);
  const [lastPersistedRate, setLastPersistedRate] = useState<number | null>(null);
  const [draftRedemptionValue, setDraftRedemptionValue] = useState<string>('');
  const [lastPersistedRedemptionValue, setLastPersistedRedemptionValue] = useState<
    number | null | undefined
  >(undefined);
  const [pendingConfirmation, setPendingConfirmation] = useState<PendingConfirmation | null>(null);

  const persistedRate = persisted ? toCurrencyPerPoint(persisted.pointsPerUnit) : null;
  if (persistedRate !== null && persistedRate !== lastPersistedRate) {
    setLastPersistedRate(persistedRate);
    setDraftRate(persistedRate);
  }
  if (persisted !== undefined && persisted.valuePerPoint !== lastPersistedRedemptionValue) {
    setLastPersistedRedemptionValue(persisted.valuePerPoint);
    setDraftRedemptionValue(
      persisted.valuePerPoint === null ? '' : String(persisted.valuePerPoint)
    );
  }

  const errorToast = onErrorToast(toast, t, {
    titleKey: 'loyaltySettings:toast.saveError',
  });

  const updateMutation = trpc.loyalty.updateSettings.useMutation({
    onSuccess: () => {
      setPendingConfirmation(null);
      toast.success({ title: t('loyaltySettings:toast.saved') });
    },
    onError: (error, variables) => {
      const code = extractServerErrorCode(error);
      const details = extractServerErrorDetails(error);
      if (
        code === 'LOYALTY_HIGH_RETURN_CONFIRMATION_REQUIRED' ||
        code === 'LOYALTY_LEGACY_VALUE_CONFIRMATION_REQUIRED'
      ) {
        const serverPointsPerUnit =
          typeof details?.pointsPerUnit === 'number'
            ? details.pointsPerUnit
            : (persisted?.pointsPerUnit ?? 0.001);
        const serverValuePerPoint =
          typeof details?.valuePerPoint === 'number'
            ? details.valuePerPoint
            : (persisted?.valuePerPoint ?? 0);
        const serverReturnPercent =
          typeof details?.returnPercent === 'number'
            ? details.returnPercent
            : (calculateLoyaltyReturnPercent(serverPointsPerUnit, serverValuePerPoint) ?? 0);
        const retryPatch: LoyaltyPatch = {
          ...(variables?.enabled !== undefined ? { enabled: variables.enabled } : {}),
          ...(variables?.pointsPerUnit !== undefined
            ? { pointsPerUnit: variables.pointsPerUnit }
            : {}),
          ...(variables?.redemptionEnabled !== undefined
            ? { redemptionEnabled: variables.redemptionEnabled }
            : {}),
          ...(variables?.valuePerPoint !== undefined
            ? { valuePerPoint: variables.valuePerPoint }
            : {}),
        };
        setPendingConfirmation({
          kind:
            code === 'LOYALTY_HIGH_RETURN_CONFIRMATION_REQUIRED' ? 'high-return' : 'legacy-value',
          patch: retryPatch,
          pointsPerUnit: serverPointsPerUnit,
          returnPercent: serverReturnPercent,
          valuePerPoint: roundMoney(serverValuePerPoint),
          counterpartNote: null,
        });
        void utils.loyalty.settings.invalidate();
        return;
      }
      errorToast(error);
    },
    onSettled: () => utils.loyalty.settings.invalidate(),
  });

  const enabled = persisted?.enabled ?? false;
  const redemptionEnabled = persisted?.redemptionEnabled ?? false;
  const disabled = settingsQuery.isLoading || updateMutation.isPending;

  const rateIsValid = isValidCurrencyPerPoint(draftRate);
  const rateIsDirty = lastPersistedRate !== null && draftRate !== lastPersistedRate;
  const canSaveRate = rateIsValid && rateIsDirty && !disabled;
  const draftPointsPerUnit = rateIsValid
    ? !rateIsDirty && persisted !== undefined
      ? persisted.pointsPerUnit
      : toPointsPerUnit(draftRate)
    : Number.NaN;
  const previewPoints = rateIsValid ? Math.floor(PREVIEW_SALE_TOTAL * draftPointsPerUnit) : 0;

  const trimmedRedemptionValue = draftRedemptionValue.trim();
  const redemptionValueHasInput = trimmedRedemptionValue !== '';
  const parsedRedemptionValue = redemptionValueHasInput ? Number(trimmedRedemptionValue) : null;
  const redemptionValueIsValid =
    parsedRedemptionValue !== null && isValidValuePerPoint(parsedRedemptionValue);
  const normalizedRedemptionValue = redemptionValueIsValid
    ? roundMoney(parsedRedemptionValue)
    : null;
  const redemptionValueIsDirty =
    normalizedRedemptionValue !== null &&
    normalizedRedemptionValue !== lastPersistedRedemptionValue;

  const redemptionRequiresValue =
    persisted !== undefined && !redemptionEnabled && persisted.valuePerPoint === null;
  const redemptionToggleDisabled = disabled || redemptionRequiresValue;

  const draftReturnPercent =
    rateIsValid && normalizedRedemptionValue !== null
      ? calculateLoyaltyReturnPercent(draftPointsPerUnit, normalizedRedemptionValue)
      : null;
  const draftIsHighReturn =
    rateIsValid &&
    normalizedRedemptionValue !== null &&
    isHighLoyaltyReturn(draftPointsPerUnit, normalizedRedemptionValue);

  const showLegacyDefaultWarning =
    persisted !== undefined &&
    persisted.enabled &&
    persisted.redemptionEnabled &&
    isLegacyHundredPercentDefault(persisted);

  const submitPatch = (patch: LoyaltyPatch) => {
    if (!persisted) {
      updateMutation.mutate(patch);
      return;
    }

    const normalizedPatch: LoyaltyPatch =
      patch.valuePerPoint !== undefined
        ? { ...patch, valuePerPoint: roundMoney(patch.valuePerPoint) }
        : patch;

    const mergedNext = {
      enabled: normalizedPatch.enabled ?? persisted.enabled,
      pointsPerUnit: normalizedPatch.pointsPerUnit ?? persisted.pointsPerUnit,
      redemptionEnabled: normalizedPatch.redemptionEnabled ?? persisted.redemptionEnabled,
      valuePerPoint: normalizedPatch.valuePerPoint ?? persisted.valuePerPoint,
    };

    if (requiresHighLoyaltyReturnConfirmation(mergedNext, normalizedPatch)) {
      const returnPercent =
        calculateLoyaltyReturnPercent(mergedNext.pointsPerUnit, mergedNext.valuePerPoint) ?? 0;
      let counterpartNote: string | null = null;
      if (
        normalizedPatch.pointsPerUnit !== undefined &&
        normalizedPatch.valuePerPoint === undefined &&
        redemptionValueIsDirty &&
        persisted.valuePerPoint !== null
      ) {
        counterpartNote = t('loyaltySettings:highReturnConfirm.counterpartNoteRate', {
          amount: formatCurrency(persisted.valuePerPoint),
        });
      } else if (
        normalizedPatch.valuePerPoint !== undefined &&
        normalizedPatch.pointsPerUnit === undefined &&
        rateIsDirty
      ) {
        counterpartNote = t('loyaltySettings:highReturnConfirm.counterpartNoteValue', {
          amount: formatCurrency(toCurrencyPerPoint(persisted.pointsPerUnit)),
        });
      }

      setPendingConfirmation({
        kind: 'high-return',
        patch: normalizedPatch,
        pointsPerUnit: mergedNext.pointsPerUnit,
        returnPercent,
        valuePerPoint: mergedNext.valuePerPoint ?? 0,
        counterpartNote,
      });
      return;
    }

    if (requiresLegacyRedemptionValueConfirmation(persisted, mergedNext, normalizedPatch)) {
      const returnPercent =
        calculateLoyaltyReturnPercent(mergedNext.pointsPerUnit, mergedNext.valuePerPoint) ?? 0;
      setPendingConfirmation({
        kind: 'legacy-value',
        patch: normalizedPatch,
        pointsPerUnit: mergedNext.pointsPerUnit,
        returnPercent,
        valuePerPoint: mergedNext.valuePerPoint ?? 0,
        counterpartNote: null,
      });
      return;
    }

    updateMutation.mutate(normalizedPatch);
  };

  const handleConfirmPending = () => {
    if (!pendingConfirmation) return;
    const { kind, patch, pointsPerUnit, valuePerPoint } = pendingConfirmation;
    updateMutation.mutate(
      kind === 'high-return'
        ? { ...patch, confirmHighReturn: { pointsPerUnit, valuePerPoint } }
        : { ...patch, confirmLegacyValue: true }
    );
  };

  const returnPreviewText = !rateIsValid
    ? t('loyaltySettings:returnPreviewInvalidRate')
    : draftReturnPercent === null
      ? t('loyaltySettings:returnPreviewPending')
      : t('loyaltySettings:returnPreview', {
          percent: formatReturnPercent(draftReturnPercent, i18n.language),
        });

  return (
    <section className="rounded-2xl border border-line bg-surface p-6">
      <div className="flex items-start gap-3">
        <span className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-xl bg-primary-50 text-primary-700">
          <Sparkles className="h-5 w-5" aria-hidden="true" />
        </span>
        <div>
          <h2 className="pv-title text-lg">{t('loyaltySettings:title')}</h2>
        </div>
      </div>

      {showLegacyDefaultWarning && (
        <div
          role="alert"
          data-testid="loyalty-legacy-default-warning"
          className="mt-4 flex items-start gap-2.5 rounded-xl border border-warning-300 bg-warning-50 p-3 text-[12.5px] text-warning-900"
        >
          <AlertTriangle
            className="mt-0.5 h-4 w-4 flex-shrink-0 text-warning-700"
            aria-hidden="true"
          />
          <p>{t('loyaltySettings:legacyDefaultWarning')}</p>
        </div>
      )}

      <label className="mt-5 flex items-start gap-3">
        <input
          type="checkbox"
          className="mt-0.5 h-4 w-4 rounded border-line accent-[var(--primary)]"
          checked={enabled}
          disabled={disabled}
          data-testid="loyalty-enabled-toggle"
          onChange={event => submitPatch({ enabled: event.target.checked })}
        />
        <span className="text-sm font-medium text-fg">{t('loyaltySettings:enabledLabel')}</span>
      </label>

      <div className="mt-5">
        <label className="flex flex-col" htmlFor="loyalty-rate">
          <span className="text-[11px] font-semibold uppercase tracking-[0.14em] text-fg3">
            {t('loyaltySettings:rateLabel')}
          </span>
          <input
            id="loyalty-rate"
            type="number"
            min={MIN_CURRENCY_PER_POINT}
            max={MAX_CURRENCY_PER_POINT}
            step="any"
            className="input mt-1.5 w-40"
            value={draftRate}
            disabled={disabled}
            aria-invalid={!rateIsValid}
            data-testid="loyalty-rate-input"
            onChange={event => setDraftRate(Number(event.target.value))}
          />
        </label>

        <p className="mt-2 text-[12.5px] text-fg3" data-testid="loyalty-rate-preview">
          {rateIsValid
            ? t('loyaltySettings:ratePreview', {
                total: formatCurrency(PREVIEW_SALE_TOTAL),
                count: previewPoints,
              })
            : t('loyaltySettings:rateInvalid', {
                min: MIN_CURRENCY_PER_POINT,
                max: new Intl.NumberFormat(i18n.language).format(MAX_CURRENCY_PER_POINT),
              })}
        </p>

        <button
          type="button"
          className="btn-primary mt-3"
          disabled={!canSaveRate}
          data-testid="loyalty-save-rate"
          onClick={() => submitPatch({ pointsPerUnit: toPointsPerUnit(draftRate) })}
        >
          {t('loyaltySettings:save')}
        </button>
      </div>

      <div className="mt-6 border-t border-line pt-5">
        <label className="flex items-start gap-3">
          <input
            type="checkbox"
            className="mt-0.5 h-4 w-4 rounded border-line accent-[var(--primary)]"
            checked={redemptionEnabled}
            disabled={redemptionToggleDisabled}
            data-testid="loyalty-redemption-toggle"
            onChange={event => submitPatch({ redemptionEnabled: event.target.checked })}
          />
          <span className="text-sm font-medium text-fg">
            {t('loyaltySettings:redemptionEnabledLabel')}
          </span>
        </label>

        {redemptionRequiresValue && (
          <p
            className="mt-2 text-[12.5px] text-fg3"
            data-testid="loyalty-redemption-requires-value"
          >
            {t('loyaltySettings:redemptionRequiresValue')}
          </p>
        )}

        <label className="mt-4 flex flex-col" htmlFor="loyalty-redemption-value">
          <span className="text-[11px] font-semibold uppercase tracking-[0.14em] text-fg3">
            {t('loyaltySettings:redemptionValueLabel')}
          </span>
          <input
            id="loyalty-redemption-value"
            type="number"
            min={MIN_VALUE_PER_POINT}
            max={MAX_VALUE_PER_POINT}
            step="any"
            className="input mt-1.5 w-40"
            value={draftRedemptionValue}
            disabled={disabled}
            aria-invalid={redemptionValueHasInput && !redemptionValueIsValid}
            data-testid="loyalty-redemption-value-input"
            onChange={event => setDraftRedemptionValue(event.target.value)}
          />
        </label>

        {normalizedRedemptionValue !== null ? (
          <p className="mt-2 text-[12.5px] text-fg3">
            {t('loyaltySettings:redemptionPreview', {
              count: 10,
              amount: formatCurrency(roundMoney(normalizedRedemptionValue * 10)),
            })}
          </p>
        ) : redemptionValueHasInput ? (
          <p className="mt-2 text-[12.5px] text-danger-700">
            {t('loyaltySettings:redemptionValueInvalid', {
              min: MIN_VALUE_PER_POINT,
              max: new Intl.NumberFormat(i18n.language).format(MAX_VALUE_PER_POINT),
            })}
          </p>
        ) : null}

        <div
          data-testid="loyalty-return-preview"
          className={
            draftIsHighReturn
              ? 'mt-3 flex items-start gap-2 rounded-xl border border-warning-300 bg-warning-50 px-3 py-2 text-[12.5px] font-medium text-warning-900'
              : 'mt-2 text-[12.5px] text-fg3'
          }
        >
          {draftIsHighReturn && (
            <AlertTriangle
              className="mt-0.5 h-4 w-4 flex-shrink-0 text-warning-700"
              aria-hidden="true"
            />
          )}
          <span>{returnPreviewText}</span>
        </div>

        <button
          type="button"
          className="btn-primary mt-3"
          disabled={!redemptionValueIsValid || !redemptionValueIsDirty || disabled}
          data-testid="loyalty-save-redemption-value"
          onClick={() => {
            if (normalizedRedemptionValue !== null) {
              submitPatch({ valuePerPoint: normalizedRedemptionValue });
            }
          }}
        >
          {t('loyaltySettings:saveRedemptionValue')}
        </button>
      </div>

      {pendingConfirmation && (
        <ConfirmModal
          isOpen
          onClose={() => setPendingConfirmation(null)}
          onConfirm={handleConfirmPending}
          loading={updateMutation.isPending}
          variant={pendingConfirmation.kind === 'high-return' ? 'danger' : 'primary'}
          title={
            pendingConfirmation.kind === 'high-return'
              ? t('loyaltySettings:highReturnConfirm.title', {
                  threshold: HIGH_RETURN_CONFIRMATION_THRESHOLD_PERCENT,
                })
              : t('loyaltySettings:legacyValueConfirm.title')
          }
          message={
            pendingConfirmation.kind === 'high-return'
              ? t('loyaltySettings:highReturnConfirm.message', {
                  percent: formatReturnPercent(pendingConfirmation.returnPercent, i18n.language),
                  amount: formatCurrency(pendingConfirmation.valuePerPoint),
                })
              : t('loyaltySettings:legacyValueConfirm.message', {
                  amount: formatCurrency(pendingConfirmation.valuePerPoint),
                  percent: formatReturnPercent(pendingConfirmation.returnPercent, i18n.language),
                })
          }
          confirmText={
            pendingConfirmation.kind === 'high-return'
              ? t('loyaltySettings:highReturnConfirm.confirm')
              : t('loyaltySettings:legacyValueConfirm.confirm')
          }
        >
          {pendingConfirmation.counterpartNote && (
            <p className="text-sm text-fg3">{pendingConfirmation.counterpartNote}</p>
          )}
        </ConfirmModal>
      )}
    </section>
  );
}
