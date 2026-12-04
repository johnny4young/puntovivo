import { lazy, Suspense, useState } from 'react';
import { ShieldAlert } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { RECOVERY_CODE_LOW_THRESHOLD } from '@puntovivo/shared/account-recovery';
import { Button } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { useAuth } from './AuthProvider';

const RecoveryCodeModal = lazy(() =>
  import('./RecoveryCodeModal').then(module => ({ default: module.RecoveryCodeModal }))
);

/**
 * Surfaces an actionable reminder for admins whenever recovery coverage is low
 * (<= 1 remaining code) or missing in a multi-user installation where local
 * single-owner recovery is disabled. Stays quiet during single-user trials.
 */
export function RecoveryCodesBanner() {
  const { t } = useTranslation('recovery');
  const { user } = useAuth();
  const isAdmin = user?.role === 'admin';
  const [modalOpen, setModalOpen] = useState(false);

  const statusQuery = trpc.auth.recoveryCodeStatus.useQuery(undefined, {
    enabled: isAdmin,
    staleTime: 60_000,
  });

  if (!isAdmin || !statusQuery.data) return null;

  const { configured, confirmed, remainingCount, activeUserCount } = statusQuery.data;
  const multiUserExhausted = activeUserCount > 1 && remainingCount === 0;
  const multiUserUnconfirmed = activeUserCount > 1 && configured && !confirmed;
  const runningLow = confirmed && remainingCount <= RECOVERY_CODE_LOW_THRESHOLD;

  if (!multiUserExhausted && !multiUserUnconfirmed && !runningLow) return null;

  const message = multiUserExhausted
    ? t('banner.exhausted')
    : multiUserUnconfirmed
      ? t('banner.missingMultiUser')
      : t('banner.lowRemaining', { count: remainingCount });

  return (
    <>
      <div
        role="status"
        data-testid="recovery-codes-banner"
        className="mx-4 mt-3 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warning-500/30 bg-warning-50 px-4 py-2.5 text-sm text-warning-900 sm:mx-6 xl:mx-8"
      >
        <div className="flex items-center gap-2.5">
          <ShieldAlert className="h-4 w-4 shrink-0 text-warning-700" aria-hidden="true" />
          <span>{message}</span>
        </div>
        <Button
          variant="secondary"
          size="compact"
          onClick={() => setModalOpen(true)}
          data-testid="recovery-codes-banner-action"
        >
          {t('banner.action')}
        </Button>
      </div>
      {modalOpen && (
        <Suspense fallback={null}>
          <RecoveryCodeModal onClose={() => setModalOpen(false)} />
        </Suspense>
      )}
    </>
  );
}
