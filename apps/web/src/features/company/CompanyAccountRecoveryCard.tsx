/**
 * Admin-only account recovery card under Company → Controls.
 *
 * Surfaces remaining one-use recovery codes, backup-administrator coverage,
 * quick batch rotation and opt-in OS authentication recovery without SMTP.
 */
import { lazy, Suspense, useEffect, useState } from 'react';
import { Link } from 'react-router';
import { Fingerprint, KeyRound, ShieldAlert, ShieldCheck, Users } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  RECOVERY_CODE_BATCH_SIZE,
  RECOVERY_CODE_LOW_THRESHOLD,
} from '@puntovivo/shared/account-recovery';

import { Badge, Button, buttonVariants } from '@/components/ui';
import { localOwnerRecovery } from '@/features/auth/nativeAuthTransport';
import { translateServerError } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { useConfirmRecoveryCodes } from '@/features/auth/useConfirmRecoveryCodes';

const RecoveryCodeModal = lazy(() =>
  import('@/features/auth/RecoveryCodeModal').then(module => ({
    default: module.RecoveryCodeModal,
  }))
);

export function CompanyAccountRecoveryCard() {
  const { t, i18n } = useTranslation(['recovery', 'errors']);
  const [modalOpen, setModalOpen] = useState(false);
  const [osAuthSupported, setOsAuthSupported] = useState(false);
  const [osAuthChecking, setOsAuthChecking] = useState(() => Boolean(localOwnerRecovery()));
  const [confirmingEnable, setConfirmingEnable] = useState(false);
  const [currentPassword, setCurrentPassword] = useState('');
  const [policyError, setPolicyError] = useState<unknown>(null);

  const utils = trpc.useUtils();
  const statusQuery = trpc.auth.recoveryCodeStatus.useQuery();
  const confirmCodes = useConfirmRecoveryCodes();
  const updatePolicyMutation = trpc.auth.updateAccountRecoveryPolicy.useMutation({
    onSuccess: () => {
      setPolicyError(null);
      setConfirmingEnable(false);
      setCurrentPassword('');
      void utils.auth.recoveryCodeStatus.invalidate();
    },
    onError: error => {
      setPolicyError(error);
    },
  });

  useEffect(() => {
    const bridge = localOwnerRecovery();
    if (!bridge) return;
    let cancelled = false;
    bridge.status().then(
      status => {
        if (!cancelled) {
          setOsAuthSupported(Boolean(status.osAuthSupported));
          setOsAuthChecking(false);
        }
      },
      () => {
        if (!cancelled) {
          setOsAuthSupported(false);
          setOsAuthChecking(false);
        }
      }
    );
    return () => {
      cancelled = true;
    };
  }, []);

  const data = statusQuery.data;
  const configured = data?.configured ?? false;
  const remainingCount = data?.remainingCount ?? 0;
  const batchSize = data?.batchSize ?? RECOVERY_CODE_BATCH_SIZE;
  const confirmed = data?.confirmed ?? false;
  const activeAdminCount = data?.activeAdminCount ?? 1;
  const allowOsAuth = data?.allowOsAuth ?? false;
  const createdAt = data?.createdAt
    ? new Date(data.createdAt).toLocaleDateString(i18n.language)
    : null;

  const codesHealthy = confirmed && remainingCount > RECOVERY_CODE_LOW_THRESHOLD;
  const codesTone = codesHealthy ? 'success' : 'warning';
  const codesBadgeLabel =
    remainingCount === 0
      ? t('recovery:card.statusEmpty')
      : configured && !confirmed
        ? t('recovery:card.statusUnconfirmed')
        : t('recovery:card.statusRemaining', {
            remaining: remainingCount,
            total: batchSize,
          });

  const osAuthBadgeVariant = allowOsAuth ? 'success' : 'neutral';
  const osAuthBadgeLabel = allowOsAuth
    ? t('recovery:osAuth.statusEnabled')
    : osAuthChecking
      ? t('recovery:card.loading')
      : osAuthSupported
        ? t('recovery:osAuth.statusDisabled')
        : t('recovery:osAuth.statusUnavailable');

  const handleConfirmEnable = (event: React.FormEvent) => {
    event.preventDefault();
    if (!currentPassword) return;
    setPolicyError(null);
    updatePolicyMutation.mutate({ allowOsAuth: true, currentPassword });
  };

  return (
    <>
      <section
        className="card p-6"
        aria-label={t('recovery:card.title')}
        data-testid="company-account-recovery-card"
      >
        <div className="flex flex-wrap items-start justify-between gap-4 border-b border-line pb-5">
          <div className="flex items-start gap-3">
            <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-primary-50 text-primary-700">
              <ShieldCheck className="h-5 w-5" aria-hidden="true" />
            </span>
            <div>
              <h2 className="text-lg font-semibold text-fg1">{t('recovery:card.title')}</h2>
              <p className="mt-1 max-w-2xl text-sm text-fg3">{t('recovery:card.description')}</p>
            </div>
          </div>
          <Button
            variant="secondary"
            disabled={statusQuery.isLoading}
            onClick={() => setModalOpen(true)}
            data-testid="company-account-recovery-generate"
          >
            <KeyRound className="h-4 w-4" aria-hidden="true" />
            {t('recovery:card.generateAction')}
          </Button>
        </div>

        <div className="mt-5 grid gap-4 sm:grid-cols-2">
          <div className="rounded-xl border border-line bg-surface-2 p-4">
            <div className="flex items-center justify-between gap-2">
              <p className="text-sm font-medium text-fg1">{t('recovery:card.codesHeading')}</p>
              <Badge variant={codesTone} data-testid="company-account-recovery-codes-badge">
                {codesBadgeLabel}
              </Badge>
            </div>
            <p className="mt-2 text-xs leading-5 text-fg3">
              {confirmed && createdAt
                ? t('recovery:card.codesDetailConfirmed', {
                    remaining: remainingCount,
                    total: batchSize,
                    date: createdAt,
                  })
                : configured && createdAt
                  ? t('recovery:card.codesDetailUnconfirmed', { total: batchSize, date: createdAt })
                  : t('recovery:card.codesDetailMissing', { total: batchSize })}
            </p>
            {configured && !confirmed && (
              <div className="mt-3">
                <Button
                  variant="ghost"
                  size="compact"
                  disabled={confirmCodes.isPending}
                  onClick={() => confirmCodes.mutate()}
                  data-testid="company-account-recovery-confirm"
                >
                  {t('recovery:confirm.action')}
                </Button>
                {confirmCodes.isError && (
                  <p role="alert" className="mt-2 text-xs text-danger-700">
                    {t('recovery:confirm.error')}
                  </p>
                )}
              </div>
            )}
          </div>

          <div className="rounded-xl border border-line bg-surface-2 p-4">
            <div className="flex items-center justify-between gap-2">
              <p className="flex items-center gap-1.5 text-sm font-medium text-fg1">
                <Users className="h-4 w-4 text-fg3" aria-hidden="true" />
                {t('recovery:card.backupAdminHeading')}
              </p>
              <Badge
                variant={activeAdminCount >= 2 ? 'success' : 'neutral'}
                data-testid="company-account-recovery-admins-badge"
              >
                {t('recovery:card.activeAdminsCount', {
                  count: activeAdminCount,
                })}
              </Badge>
            </div>
            {activeAdminCount < 2 && (
              <>
                <p className="mt-2 text-xs leading-5 text-fg3">
                  {t('recovery:card.backupAdminRecommended')}
                </p>
                <div className="mt-3">
                  <Link
                    to="/users"
                    className={buttonVariants({ variant: 'ghost', size: 'compact' })}
                  >
                    {t('recovery:card.manageUsers')}
                  </Link>
                </div>
              </>
            )}
          </div>
        </div>

        <div
          className="mt-4 rounded-xl border border-line bg-surface-2 p-4"
          data-testid="company-os-auth-recovery"
        >
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <Fingerprint className="h-4 w-4 text-fg3" aria-hidden="true" />
                <p className="text-sm font-medium text-fg1">{t('recovery:osAuth.heading')}</p>
                <Badge variant={osAuthBadgeVariant} data-testid="company-os-auth-status-badge">
                  {osAuthBadgeLabel}
                </Badge>
              </div>
              <p className="mt-1.5 text-xs leading-5 text-fg3">
                {t('recovery:osAuth.description')}
              </p>
            </div>

            {allowOsAuth ? (
              <Button
                variant="secondary"
                size="compact"
                disabled={updatePolicyMutation.isPending}
                onClick={() => {
                  setPolicyError(null);
                  updatePolicyMutation.mutate({ allowOsAuth: false });
                }}
                data-testid="company-os-auth-disable"
              >
                {updatePolicyMutation.isPending
                  ? t('recovery:osAuth.saving')
                  : t('recovery:osAuth.disableAction')}
              </Button>
            ) : (
              !confirmingEnable && (
                <Button
                  variant="secondary"
                  size="compact"
                  disabled={osAuthChecking || !osAuthSupported || statusQuery.isLoading}
                  onClick={() => {
                    setPolicyError(null);
                    setConfirmingEnable(true);
                  }}
                  data-testid="company-os-auth-enable"
                >
                  {t('recovery:osAuth.enableAction')}
                </Button>
              )
            )}
          </div>

          <div className="mt-3 flex items-start gap-2 rounded-lg border border-warning-500/30 bg-warning-50 px-3 py-2 text-xs text-warning-700">
            <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            <span>{t('recovery:osAuth.warning')}</span>
          </div>

          {!osAuthChecking && !osAuthSupported && !allowOsAuth && (
            <p className="mt-2 text-xs text-fg3" data-testid="company-os-auth-unavailable-hint">
              {t('recovery:osAuth.unavailableHint')}
            </p>
          )}

          {confirmingEnable && !allowOsAuth && (
            <form
              onSubmit={handleConfirmEnable}
              className="mt-3 space-y-3 rounded-lg border border-line bg-surface p-3"
              data-testid="company-os-auth-confirm-form"
            >
              <div className="space-y-1.5">
                <label htmlFor="os-auth-current-password" className="label text-xs">
                  {t('recovery:osAuth.confirmPasswordLabel')}
                </label>
                <input
                  id="os-auth-current-password"
                  type="password"
                  autoComplete="current-password"
                  className="input"
                  placeholder={t('recovery:osAuth.confirmPasswordPlaceholder')}
                  value={currentPassword}
                  onChange={event => setCurrentPassword(event.target.value)}
                  required
                />
              </div>
              {policyError !== null && (
                <p role="alert" className="text-xs text-danger-700">
                  {translateServerError(policyError, t, t('recovery:modal.error'))}
                </p>
              )}
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  type="submit"
                  size="compact"
                  disabled={!currentPassword || updatePolicyMutation.isPending}
                  data-testid="company-os-auth-confirm-submit"
                >
                  {updatePolicyMutation.isPending
                    ? t('recovery:osAuth.saving')
                    : t('recovery:osAuth.confirmEnableAction')}
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="compact"
                  disabled={updatePolicyMutation.isPending}
                  onClick={() => {
                    setConfirmingEnable(false);
                    setCurrentPassword('');
                    setPolicyError(null);
                  }}
                >
                  {t('recovery:modal.cancel')}
                </Button>
              </div>
            </form>
          )}

          {!confirmingEnable && policyError !== null && (
            <p role="alert" className="mt-2 text-xs text-danger-700">
              {translateServerError(policyError, t, t('recovery:modal.error'))}
            </p>
          )}
        </div>
      </section>

      {modalOpen && (
        <Suspense fallback={null}>
          <RecoveryCodeModal onClose={() => setModalOpen(false)} />
        </Suspense>
      )}
    </>
  );
}
