import { lazy, Suspense, useState } from 'react';
import { ShieldAlert, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { RECOVERY_CODE_LOW_THRESHOLD } from '@puntovivo/shared/account-recovery';
import { Button } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { useAuth } from './AuthProvider';
import { useConfirmRecoveryCodes } from './useConfirmRecoveryCodes';

const RecoveryCodeModal = lazy(() =>
  import('./RecoveryCodeModal').then(module => ({ default: module.RecoveryCodeModal }))
);

const DISMISS_KEY_PREFIX = 'puntovivo:recovery-codes-banner:low-dismissed:';

function readDismissed(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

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
  const [dismissedMarker, setDismissedMarker] = useState<string | null>(null);
  const confirmCodes = useConfirmRecoveryCodes();

  const statusQuery = trpc.auth.recoveryCodeStatus.useQuery(undefined, {
    enabled: isAdmin,
    staleTime: 60_000,
  });

  if (!isAdmin || !statusQuery.data) return null;

  const { configured, confirmed, remainingCount, activeUserCount } = statusQuery.data;
  const multiUserExhausted = activeUserCount > 1 && remainingCount === 0;
  const multiUserUnconfirmed = activeUserCount > 1 && configured && !confirmed;
  const runningLow = confirmed && remainingCount <= RECOVERY_CODE_LOW_THRESHOLD;

  // Only the low-count warning can be dismissed; it is remembered per user and batch state,
  // so it returns when the count changes. Exhausted or unconfirmed coverage always shows.
  const dismissKey = `${DISMISS_KEY_PREFIX}${user?.id ?? ''}`;
  const dismissMarker = `${statusQuery.data.createdAt ?? ''}:${remainingCount}`;
  const lowDismissed =
    dismissedMarker === dismissMarker || readDismissed(dismissKey) === dismissMarker;
  const showLow = runningLow && !lowDismissed;

  if (!multiUserExhausted && !multiUserUnconfirmed && !showLow) return null;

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
          <span>
            {message}
            {confirmCodes.isError && ` ${t('confirm.error')}`}
          </span>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {multiUserUnconfirmed && (
            <Button
              variant="secondary"
              size="compact"
              disabled={confirmCodes.isPending}
              onClick={() => confirmCodes.mutate()}
              data-testid="recovery-codes-banner-confirm"
            >
              {t('confirm.action')}
            </Button>
          )}
          <Button
            variant="secondary"
            size="compact"
            onClick={() => setModalOpen(true)}
            data-testid="recovery-codes-banner-action"
          >
            {t('banner.action')}
          </Button>
          {showLow && (
            <button
              type="button"
              className="rounded-md p-2 text-warning-800 hover:bg-warning-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-warning-500"
              aria-label={t('banner.dismiss')}
              data-testid="recovery-codes-banner-dismiss"
              onClick={() => {
                try {
                  window.localStorage.setItem(dismissKey, dismissMarker);
                } catch {
                  /* Storage unavailable: the dismissal lasts for this page session only. */
                }
                setDismissedMarker(dismissMarker);
              }}
            >
              <X className="h-4 w-4" aria-hidden="true" />
            </button>
          )}
        </div>
      </div>
      {modalOpen && (
        <Suspense fallback={null}>
          <RecoveryCodeModal onClose={() => setModalOpen(false)} />
        </Suspense>
      )}
    </>
  );
}
