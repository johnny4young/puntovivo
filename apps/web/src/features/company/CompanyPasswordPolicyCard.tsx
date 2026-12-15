/**
 * Admin-only card for the tenant's password policy.
 *
 * Lives in `CompanyPage`'s Controls tab alongside `CompanyLossPreventionCard`.
 * Persists to `tenants.settings.passwordPolicy` via `passwordPolicy.update`
 * and mirrors the saved value into AuthContext so password forms pick it up
 * immediately without reloading.
 */
import { useState } from 'react';
import { Check, KeyRound, ShieldAlert } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  arePasswordPoliciesEqual,
  DEFAULT_PASSWORD_POLICY,
  isValidPasswordExpirationDays,
  isValidPasswordMinLength,
  matchPasswordPolicyPreset,
  PASSWORD_EXPIRATION_MAX_DAYS,
  PASSWORD_EXPIRATION_MIN_DAYS,
  PASSWORD_MIN_LENGTH_CEILING,
  PASSWORD_MIN_LENGTH_FLOOR,
  PASSWORD_POLICY_PRESET_IDS,
  PASSWORD_POLICY_PRESETS,
  type PasswordPolicy,
  type PasswordPolicyPresetId,
} from '@puntovivo/shared/password-policy';

import { Button } from '@/components/ui';
import { useToast } from '@/components/feedback/ToastProvider';
import { useAuth } from '@/features/auth/AuthProvider';
import { formatPasswordPolicyRequirements } from '@/features/auth/passwordPolicy';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';

const DEFAULT_EXPIRATION_DAYS = 90;

interface PolicyDraft {
  minLengthInput: string;
  requireUppercase: boolean;
  requireLowercase: boolean;
  requireNumber: boolean;
  requireSpecialChar: boolean;
  expirationEnabled: boolean;
  expirationDaysInput: string;
  requireChangeAfterAdminSet: boolean;
}

function toDraft(policy: PasswordPolicy): PolicyDraft {
  return {
    minLengthInput: String(policy.minLength),
    requireUppercase: policy.requireUppercase,
    requireLowercase: policy.requireLowercase,
    requireNumber: policy.requireNumber,
    requireSpecialChar: policy.requireSpecialChar,
    expirationEnabled: policy.expirationDays !== null,
    expirationDaysInput: String(policy.expirationDays ?? DEFAULT_EXPIRATION_DAYS),
    requireChangeAfterAdminSet: policy.requireChangeAfterAdminSet,
  };
}

function parseDraftPolicy(draft: PolicyDraft): PasswordPolicy | null {
  const minLength = Number(draft.minLengthInput.trim());
  if (!isValidPasswordMinLength(minLength)) return null;
  const expirationDays = draft.expirationEnabled ? Number(draft.expirationDaysInput.trim()) : null;
  if (expirationDays !== null && !isValidPasswordExpirationDays(expirationDays)) return null;
  return {
    minLength,
    requireUppercase: draft.requireUppercase,
    requireLowercase: draft.requireLowercase,
    requireNumber: draft.requireNumber,
    requireSpecialChar: draft.requireSpecialChar,
    expirationDays,
    requireChangeAfterAdminSet: draft.requireChangeAfterAdminSet,
  };
}

export function CompanyPasswordPolicyCard() {
  const { t, i18n } = useTranslation(['settings', 'common', 'errors', 'recovery']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const { updateTenantSettings } = useAuth();

  const query = trpc.passwordPolicy.get.useQuery();
  const recoveryStatusQuery = trpc.auth.recoveryCodeStatus.useQuery();
  const hasConfirmedRecoveryCodes =
    recoveryStatusQuery.data === undefined
      ? true
      : recoveryStatusQuery.data.confirmed && recoveryStatusQuery.data.remainingCount > 0;
  const persisted: PasswordPolicy = query.data
    ? {
        minLength: query.data.minLength,
        requireUppercase: query.data.requireUppercase,
        requireLowercase: query.data.requireLowercase,
        requireNumber: query.data.requireNumber,
        requireSpecialChar: query.data.requireSpecialChar,
        expirationDays: query.data.expirationDays,
        requireChangeAfterAdminSet: query.data.requireChangeAfterAdminSet,
      }
    : DEFAULT_PASSWORD_POLICY;

  const [draft, setDraft] = useState<PolicyDraft | null>(null);
  const activeDraft = draft ?? toDraft(persisted);
  const parsedDraft = parseDraftPolicy(activeDraft);
  const previewPolicy = parsedDraft ?? persisted;
  const activePreset = parsedDraft ? matchPasswordPolicyPreset(parsedDraft) : null;
  const isDirty = parsedDraft ? !arePasswordPoliciesEqual(parsedDraft, persisted) : draft !== null;

  const updateMutation = trpc.passwordPolicy.update.useMutation({
    onSuccess: saved => {
      setDraft(null);
      utils.passwordPolicy.get.setData(undefined, old =>
        old ? { ...old, ...saved } : { ...saved, defaults: DEFAULT_PASSWORD_POLICY }
      );
      updateTenantSettings({ passwordPolicy: saved });
      toast.success({ title: t('settings:company.passwordPolicy.toast.saved') });
    },
    onError: error => {
      onErrorToast(toast, t, {
        titleKey: 'settings:company.passwordPolicy.toast.saveError',
      })(error);
    },
    onSettled: () => utils.passwordPolicy.get.invalidate(),
  });

  const disabled = query.isLoading || updateMutation.isPending;

  const updateDraftField = (patch: Partial<PolicyDraft>) => {
    setDraft(current => ({ ...(current ?? toDraft(persisted)), ...patch }));
  };

  const applyPreset = (presetId: PasswordPolicyPresetId) => {
    setDraft(toDraft(PASSWORD_POLICY_PRESETS[presetId]));
  };

  const handleSave = () => {
    const minLength = Number(activeDraft.minLengthInput.trim());
    if (!isValidPasswordMinLength(minLength)) {
      toast.error({
        title: t('settings:company.passwordPolicy.toast.invalidMinLength', {
          min: PASSWORD_MIN_LENGTH_FLOOR,
          max: PASSWORD_MIN_LENGTH_CEILING,
        }),
      });
      return;
    }

    let expirationDays: number | null = null;
    if (activeDraft.expirationEnabled) {
      const parsedDays = Number(activeDraft.expirationDaysInput.trim());
      if (!isValidPasswordExpirationDays(parsedDays)) {
        toast.error({
          title: t('settings:company.passwordPolicy.toast.invalidExpirationDays', {
            min: PASSWORD_EXPIRATION_MIN_DAYS,
            max: PASSWORD_EXPIRATION_MAX_DAYS,
          }),
        });
        return;
      }
      expirationDays = parsedDays;
    }

    updateMutation.mutate({
      minLength,
      requireUppercase: activeDraft.requireUppercase,
      requireLowercase: activeDraft.requireLowercase,
      requireNumber: activeDraft.requireNumber,
      requireSpecialChar: activeDraft.requireSpecialChar,
      expirationDays,
      requireChangeAfterAdminSet: activeDraft.requireChangeAfterAdminSet,
    });
  };

  const ruleOptions: Array<{
    key: 'requireUppercase' | 'requireLowercase' | 'requireNumber' | 'requireSpecialChar';
    labelKey: string;
    testId: string;
  }> = [
    {
      key: 'requireUppercase',
      labelKey: 'settings:company.passwordPolicy.requireUppercase',
      testId: 'password-policy-uppercase',
    },
    {
      key: 'requireLowercase',
      labelKey: 'settings:company.passwordPolicy.requireLowercase',
      testId: 'password-policy-lowercase',
    },
    {
      key: 'requireNumber',
      labelKey: 'settings:company.passwordPolicy.requireNumber',
      testId: 'password-policy-number',
    },
    {
      key: 'requireSpecialChar',
      labelKey: 'settings:company.passwordPolicy.requireSpecialChar',
      testId: 'password-policy-special',
    },
  ];

  return (
    <section
      className="rounded-2xl border border-line bg-surface p-6"
      data-testid="company-password-policy-card"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex items-start gap-3">
          <span className="flex h-10 w-10 flex-shrink-0 items-center justify-center rounded-xl bg-primary-50 text-primary-700">
            <KeyRound className="h-5 w-5" aria-hidden="true" />
          </span>
          <div>
            <h2 className="pv-title text-lg">{t('settings:company.passwordPolicy.title')}</h2>
            <p className="mt-1 text-sm text-fg3">
              {t('settings:company.passwordPolicy.description')}
            </p>
          </div>
        </div>
        <Button
          type="button"
          size="compact"
          variant="primary"
          disabled={disabled || !isDirty}
          data-testid="password-policy-save"
          onClick={handleSave}
        >
          {updateMutation.isPending
            ? t('settings:company.passwordPolicy.saving')
            : t('settings:company.passwordPolicy.save')}
        </Button>
      </div>

      <div className="mt-5 space-y-5">
        <div>
          <p className="text-xs font-medium text-fg2">
            {t('settings:company.passwordPolicy.presetsLabel')}
          </p>
          <div className="mt-2 flex flex-wrap gap-2">
            {PASSWORD_POLICY_PRESET_IDS.map(presetId => {
              const selected = activePreset === presetId;
              return (
                <button
                  key={presetId}
                  type="button"
                  disabled={disabled}
                  data-testid={`password-policy-preset-${presetId}`}
                  aria-pressed={selected}
                  onClick={() => applyPreset(presetId)}
                  className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-sm transition-colors ${
                    selected
                      ? 'border-primary-500 bg-primary-50 font-semibold text-primary-700'
                      : 'border-line bg-surface text-fg2 hover:bg-surface2'
                  }`}
                >
                  {selected && <Check className="h-3.5 w-3.5" aria-hidden="true" />}
                  {t(`settings:company.passwordPolicy.presets.${presetId}`)}
                </button>
              );
            })}
          </div>
        </div>

        <div className="grid gap-5 border-t border-line pt-5 sm:grid-cols-2">
          <div>
            <label
              htmlFor="password-policy-min-length"
              className="block text-sm font-medium text-fg1"
            >
              {t('settings:company.passwordPolicy.minLengthLabel')}
            </label>
            <input
              id="password-policy-min-length"
              type="number"
              min={PASSWORD_MIN_LENGTH_FLOOR}
              max={PASSWORD_MIN_LENGTH_CEILING}
              step={1}
              disabled={disabled}
              data-testid="password-policy-min-length"
              className="input mt-1.5 w-32 tabular-nums"
              value={activeDraft.minLengthInput}
              onChange={event => updateDraftField({ minLengthInput: event.target.value })}
            />
            <p className="mt-1 text-xs text-fg3">
              {t('settings:company.passwordPolicy.minLengthRange', {
                min: PASSWORD_MIN_LENGTH_FLOOR,
                max: PASSWORD_MIN_LENGTH_CEILING,
              })}
            </p>
          </div>

          <div>
            <label className="flex items-center gap-2.5 text-sm font-medium text-fg1">
              <input
                type="checkbox"
                className="h-4 w-4 rounded border-line accent-[var(--primary)]"
                checked={activeDraft.expirationEnabled}
                disabled={disabled}
                data-testid="password-policy-expiration-toggle"
                onChange={event => updateDraftField({ expirationEnabled: event.target.checked })}
              />
              {t('settings:company.passwordPolicy.expirationToggle')}
            </label>
            {activeDraft.expirationEnabled && (
              <div className="mt-2.5">
                <label
                  htmlFor="password-policy-expiration-days"
                  className="block text-xs font-medium text-fg2"
                >
                  {t('settings:company.passwordPolicy.expirationDaysLabel')}
                </label>
                <input
                  id="password-policy-expiration-days"
                  type="number"
                  min={PASSWORD_EXPIRATION_MIN_DAYS}
                  max={PASSWORD_EXPIRATION_MAX_DAYS}
                  step={1}
                  disabled={disabled}
                  data-testid="password-policy-expiration-days"
                  className="input mt-1 w-32 tabular-nums"
                  value={activeDraft.expirationDaysInput}
                  onChange={event => updateDraftField({ expirationDaysInput: event.target.value })}
                />
                <p className="mt-1 text-xs text-fg3">
                  {t('settings:company.passwordPolicy.expirationDaysRange', {
                    min: PASSWORD_EXPIRATION_MIN_DAYS,
                    max: PASSWORD_EXPIRATION_MAX_DAYS,
                  })}
                </p>
                {!hasConfirmedRecoveryCodes && (
                  <p
                    role="status"
                    data-testid="password-policy-expiration-recovery-warning"
                    className="mt-2 flex items-start gap-2 rounded-lg border border-warning-500/30 bg-warning-50 px-3 py-2 text-xs text-warning-900"
                  >
                    <ShieldAlert
                      className="mt-0.5 h-3.5 w-3.5 shrink-0 text-warning-700"
                      aria-hidden="true"
                    />
                    <span>{t('recovery:card.expirationRecoveryWarning')}</span>
                  </p>
                )}
              </div>
            )}
          </div>

          <label className="flex items-center gap-2.5 text-sm font-medium text-fg1">
            <input
              type="checkbox"
              className="h-4 w-4 rounded border-line accent-[var(--primary)]"
              checked={activeDraft.requireChangeAfterAdminSet}
              disabled={disabled}
              data-testid="password-policy-change-after-admin-set"
              onChange={event =>
                updateDraftField({ requireChangeAfterAdminSet: event.target.checked })
              }
            />
            {t('settings:company.passwordPolicy.requireChangeAfterAdminSet')}
          </label>
        </div>

        <div className="border-t border-line pt-5">
          <p className="text-sm font-medium text-fg1">
            {t('settings:company.passwordPolicy.rulesLabel')}
          </p>
          <div className="mt-3 grid gap-2.5 sm:grid-cols-2">
            {ruleOptions.map(option => (
              <label key={option.key} className="flex items-center gap-2.5 text-sm text-fg2">
                <input
                  type="checkbox"
                  className="h-4 w-4 rounded border-line accent-[var(--primary)]"
                  checked={activeDraft[option.key]}
                  disabled={disabled}
                  data-testid={option.testId}
                  onChange={event => updateDraftField({ [option.key]: event.target.checked })}
                />
                {t(option.labelKey)}
              </label>
            ))}
          </div>
        </div>

        <div className="rounded-xl border border-line bg-surface2 px-4 py-3 text-sm text-fg2">
          <span className="font-medium text-fg1">
            {t('settings:company.passwordPolicy.activeSummaryLabel')}{' '}
          </span>
          <span data-testid="password-policy-summary">
            {formatPasswordPolicyRequirements(previewPolicy, t, i18n.language)}
          </span>
        </div>

        <p className="text-[11.5px] text-secondary-500">
          {t('settings:company.passwordPolicy.applyNote')}
        </p>
      </div>
    </section>
  );
}
