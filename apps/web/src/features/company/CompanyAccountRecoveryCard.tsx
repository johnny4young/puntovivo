/**
 * Admin-only account recovery card under Company → Controls.
 *
 * Surfaces remaining one-use recovery codes, backup-administrator coverage and
 * quick batch rotation without requiring SMTP or internet access.
 */
import { lazy, Suspense, useState } from 'react';
import { Link } from 'react-router';
import { KeyRound, ShieldCheck, Users } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  RECOVERY_CODE_BATCH_SIZE,
  RECOVERY_CODE_LOW_THRESHOLD,
} from '@puntovivo/shared/account-recovery';

import { Badge, Button, buttonVariants } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { useConfirmRecoveryCodes } from '@/features/auth/useConfirmRecoveryCodes';

const RecoveryCodeModal = lazy(() =>
  import('@/features/auth/RecoveryCodeModal').then(module => ({
    default: module.RecoveryCodeModal,
  }))
);

export function CompanyAccountRecoveryCard() {
  const { t, i18n } = useTranslation('recovery');
  const [modalOpen, setModalOpen] = useState(false);

  const statusQuery = trpc.auth.recoveryCodeStatus.useQuery();
  const confirmCodes = useConfirmRecoveryCodes();
  const data = statusQuery.data;

  const configured = data?.configured ?? false;
  const remainingCount = data?.remainingCount ?? 0;
  const batchSize = data?.batchSize ?? RECOVERY_CODE_BATCH_SIZE;
  const confirmed = data?.confirmed ?? false;
  const activeAdminCount = data?.activeAdminCount ?? 1;
  const createdAt = data?.createdAt
    ? new Date(data.createdAt).toLocaleDateString(i18n.language)
    : null;

  const codesHealthy = confirmed && remainingCount > RECOVERY_CODE_LOW_THRESHOLD;
  const codesTone = codesHealthy ? 'success' : 'warning';
  const codesBadgeLabel =
    remainingCount === 0
      ? t('card.statusEmpty')
      : configured && !confirmed
        ? t('card.statusUnconfirmed')
        : t('card.statusRemaining', {
            remaining: remainingCount,
            total: batchSize,
          });

  return (
    <>
      <section
        className="card p-6"
        aria-label={t('card.title')}
        data-testid="company-account-recovery-card"
      >
        <div className="flex flex-wrap items-start justify-between gap-4 border-b border-line pb-5">
          <div className="flex items-start gap-3">
            <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-primary-50 text-primary-700">
              <ShieldCheck className="h-5 w-5" aria-hidden="true" />
            </span>
            <div>
              <h2 className="text-lg font-semibold text-fg1">{t('card.title')}</h2>
              <p className="mt-1 max-w-2xl text-sm text-fg3">{t('card.description')}</p>
            </div>
          </div>
          <Button
            variant="secondary"
            disabled={statusQuery.isLoading}
            onClick={() => setModalOpen(true)}
            data-testid="company-account-recovery-generate"
          >
            <KeyRound className="h-4 w-4" aria-hidden="true" />
            {t('card.generateAction')}
          </Button>
        </div>

        <div className="mt-5 grid gap-4 sm:grid-cols-2">
          <div className="rounded-xl border border-line bg-surface2 p-4">
            <div className="flex items-center justify-between gap-2">
              <p className="text-sm font-medium text-fg1">{t('card.codesHeading')}</p>
              <Badge variant={codesTone} data-testid="company-account-recovery-codes-badge">
                {codesBadgeLabel}
              </Badge>
            </div>
            <p className="mt-2 text-xs leading-5 text-fg3">
              {confirmed && createdAt
                ? t('card.codesDetailConfirmed', {
                    remaining: remainingCount,
                    total: batchSize,
                    date: createdAt,
                  })
                : configured && createdAt
                  ? t('card.codesDetailUnconfirmed', { total: batchSize, date: createdAt })
                  : t('card.codesDetailMissing', { total: batchSize })}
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
                  {t('confirm.action')}
                </Button>
                {confirmCodes.isError && (
                  <p role="alert" className="mt-2 text-xs text-danger-700">
                    {t('confirm.error')}
                  </p>
                )}
              </div>
            )}
          </div>

          <div className="rounded-xl border border-line bg-surface2 p-4">
            <div className="flex items-center justify-between gap-2">
              <p className="flex items-center gap-1.5 text-sm font-medium text-fg1">
                <Users className="h-4 w-4 text-fg3" aria-hidden="true" />
                {t('card.backupAdminHeading')}
              </p>
              <Badge
                variant={activeAdminCount >= 2 ? 'success' : 'neutral'}
                data-testid="company-account-recovery-admins-badge"
              >
                {t('card.activeAdminsCount', {
                  count: activeAdminCount,
                })}
              </Badge>
            </div>
            {activeAdminCount < 2 && (
              <>
                <p className="mt-2 text-xs leading-5 text-fg3">
                  {t('card.backupAdminRecommended')}
                </p>
                <div className="mt-3">
                  <Link
                    to="/users"
                    className={buttonVariants({ variant: 'ghost', size: 'compact' })}
                  >
                    {t('card.manageUsers')}
                  </Link>
                </div>
              </>
            )}
          </div>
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
