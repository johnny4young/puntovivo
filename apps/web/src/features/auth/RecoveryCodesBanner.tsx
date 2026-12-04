import { lazy, Suspense, useState } from 'react';
import { Link } from 'react-router';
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
 * Surfaces actionable admin recovery notices:
 * 1. Post-login security notice for every admin account recovered via a local-CLI
 *    emergency code or OS authentication, until this admin acknowledges them.
 * 2. Coverage reminder when recovery codes are low (<= 1) or missing in a
 *    multi-user installation where single-owner local recovery is disabled.
 */
export function RecoveryCodesBanner() {
  const { t, i18n } = useTranslation('recovery');
  const { user } = useAuth();
  const isAdmin = user?.role === 'admin';
  const [modalOpen, setModalOpen] = useState(false);
  const [dismissedMarker, setDismissedMarker] = useState<string | null>(null);
  const confirmCodes = useConfirmRecoveryCodes();

  const utils = trpc.useUtils();
  const statusQuery = trpc.auth.recoveryCodeStatus.useQuery(undefined, {
    enabled: isAdmin,
    staleTime: 60_000,
  });
  const acknowledgeMutation = trpc.auth.acknowledgeEmergencyRecovery.useMutation({
    onSuccess: () => {
      void utils.auth.recoveryCodeStatus.invalidate();
    },
  });

  if (!isAdmin || !statusQuery.data) return null;

  const { configured, confirmed, remainingCount, activeUserCount, emergencyRecoveryNotices } =
    statusQuery.data;
  const multiUserExhausted = activeUserCount > 1 && remainingCount === 0;
  const multiUserUnconfirmed = activeUserCount > 1 && configured && !confirmed;
  const runningLow = confirmed && remainingCount <= RECOVERY_CODE_LOW_THRESHOLD;
  const showEmergencyNotice = emergencyRecoveryNotices.length > 0;

  // Only the low-count warning can be dismissed; it is remembered per user and batch state,
  // so it returns when the count changes. Exhausted or unconfirmed coverage always shows.
  const dismissKey = `${DISMISS_KEY_PREFIX}${user?.id ?? ''}`;
  const dismissMarker = `${statusQuery.data.createdAt ?? ''}:${remainingCount}`;
  const lowDismissed =
    dismissedMarker === dismissMarker || readDismissed(dismissKey) === dismissMarker;
  const showLow = runningLow && !lowDismissed;

  const showCoverageBanner = multiUserExhausted || multiUserUnconfirmed || showLow;

  if (!showEmergencyNotice && !showCoverageBanner) return null;

  const dateFormat = new Intl.DateTimeFormat(i18n.language || undefined, {
    dateStyle: 'medium',
    timeStyle: 'short',
  });
  const emergencyMessages = emergencyRecoveryNotices.map(notice => {
    const viaOsAuth = notice.method === 'os_auth';
    const key = notice.self
      ? viaOsAuth
        ? 'emergencyNotice.messageOsAuth'
        : 'emergencyNotice.message'
      : viaOsAuth
        ? 'emergencyNotice.messageOtherOsAuth'
        : 'emergencyNotice.messageOther';
    return {
      id: `${notice.recoveredUserId}:${notice.at}`,
      text: t(key, { email: notice.email, date: dateFormat.format(new Date(notice.at)) }),
    };
  });

  const coverageMessage = multiUserExhausted
    ? t('banner.exhausted')
    : multiUserUnconfirmed
      ? t('banner.missingMultiUser')
      : t('banner.lowRemaining', { count: remainingCount });

  return (
    <>
      {showEmergencyNotice && (
        <div
          role="alert"
          data-testid="emergency-recovery-notice-banner"
          className="mx-4 mt-3 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger-500/30 bg-danger-50 px-4 py-2.5 text-sm text-danger-700 sm:mx-6 xl:mx-8"
        >
          <div className="flex items-start gap-2.5">
            <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-danger-700" aria-hidden="true" />
            {emergencyMessages.length === 1 ? (
              <span>{emergencyMessages[0]!.text}</span>
            ) : (
              <ul className="space-y-1">
                {emergencyMessages.map(message => (
                  <li key={message.id}>{message.text}</li>
                ))}
              </ul>
            )}
          </div>
          <div className="flex items-center gap-2">
            <Link
              to="/audit-logs"
              className="inline-flex h-8 items-center rounded-lg border border-danger-500/30 bg-surface px-3 text-xs font-semibold text-danger-700 transition-colors hover:bg-surface-2"
              data-testid="emergency-recovery-notice-audit-link"
            >
              {t('emergencyNotice.viewAudit')}
            </Link>
            <Button
              variant="secondary"
              size="compact"
              onClick={() =>
                acknowledgeMutation.mutate({
                  notices: emergencyRecoveryNotices.map(({ recoveredUserId, at }) => ({
                    recoveredUserId,
                    at,
                  })),
                })
              }
              disabled={acknowledgeMutation.isPending}
              data-testid="emergency-recovery-notice-acknowledge"
            >
              {t('emergencyNotice.acknowledge')}
            </Button>
          </div>
        </div>
      )}
      {showCoverageBanner && (
        <div
          role="status"
          data-testid="recovery-codes-banner"
          className="mx-4 mt-3 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warning-500/30 bg-warning-50 px-4 py-2.5 text-sm text-warning-900 sm:mx-6 xl:mx-8"
        >
          <div className="flex items-center gap-2.5">
            <ShieldAlert className="h-4 w-4 shrink-0 text-warning-700" aria-hidden="true" />
            <span>
              {coverageMessage}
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
      )}
      {modalOpen && (
        <Suspense fallback={null}>
          <RecoveryCodeModal onClose={() => setModalOpen(false)} />
        </Suspense>
      )}
    </>
  );
}
