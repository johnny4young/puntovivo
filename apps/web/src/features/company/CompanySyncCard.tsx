import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useContext, useState, type ElementType } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Clock, CloudUpload, RefreshCw, RotateCw, XCircle } from 'lucide-react';
import { useToast } from '@/components/feedback/ToastProvider';
import { AuthContext } from '@/features/auth/AuthContext';
import { CompanySyncActions } from '@/features/company/CompanySyncActions';
import {
  CompanySyncConflictModal,
  type ConflictResolution,
  type PendingResolution,
} from '@/features/company/CompanySyncConflictModal';
import {
  CompanySyncConflictPreview,
  CompanySyncQueuePreview,
} from '@/features/company/CompanySyncPreviewSections';
import { CompanySyncMergeModal } from '@/features/company/CompanySyncMergeModal';
import { getSyncQueueIssueMessage } from '@/features/company/companySyncDisplay';
import { useSyncSnapshot } from '@/features/company/useSyncSnapshot';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc, vanillaClient } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { formatDateTime, formatNumber } from '@/lib/utils';

const syncPreviewLimit = 5;

interface SyncKpiProps {
  icon: ElementType;
  label: string;
  value: string;
  /** Turns the tile and its value danger-toned when an alarming count is > 0. */
  alarming?: boolean;
  /** Render the value in compact mono — used for the last-sync timestamp. */
  mono?: boolean;
}

/**
 * Single metric tile on the shared `.pv-kpi` recipe (propuesta §09). Counts use
 * the neutral ink glyph and flip to danger — glyph, border, background and
 * value — when `alarming` is set, so a non-zero failure / conflict count reads
 * as urgent instead of a flat grey number.
 */
function SyncKpi({ icon: Icon, label, value, alarming = false, mono = false }: SyncKpiProps) {
  return (
    <div className={alarming ? 'pv-kpi border-danger-500/35 bg-danger-50/50' : 'pv-kpi'}>
      <div className="hd">
        <span className={alarming ? 'pv-gt pv-gt-danger' : 'pv-gt pv-gt-ink'}>
          <Icon className="h-3.5 w-3.5" />
        </span>
        <span className="lbl">{label}</span>
      </div>
      <div
        className={
          mono ? 'val mono mt-[18px] text-[15px]' : alarming ? 'val text-danger-700' : 'val'
        }
      >
        {value}
      </div>
    </div>
  );
}

function formatCount(value: number | undefined): string {
  return typeof value === 'number' ? formatNumber(value) : '—';
}

export function CompanySyncCard() {
  const { t } = useTranslation('settings');
  const toast = useToast();
  const queryClient = useQueryClient();
  // `sync.retry` is admin only, and managers can open this card.
  const canRetry = useContext(AuthContext)?.user?.role === 'admin';
  const trpcUtils = trpc.useUtils();
  const [pendingResolution, setPendingResolution] = useState<PendingResolution | null>(null);
  const {
    snapshotQuery,
    queryKey: syncSnapshotQueryKey,
    snapshot,
    queueItems,
    deadLetters,
    conflicts,
  } = useSyncSnapshot({
    queueLimit: syncPreviewLimit,
    conflictLimit: syncPreviewLimit,
  });

  const refreshSyncSnapshot = async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['sync', 'snapshot'] }),
      trpcUtils.operations.needsAttention.invalidate(),
    ]);
  };

  const pushMutation = useMutation({
    mutationFn: () => vanillaClient.sync.push.mutate({ limit: 50 }),
    onSuccess: async result => {
      await refreshSyncSnapshot();

      const issue = getSyncQueueIssueMessage(t, result.errors[0] ?? result.deadLettered[0]);
      if (issue) {
        toast.error({ title: t('company.sync.toast.syncWithIssues'), description: issue });
        return;
      }

      toast.success({
        title:
          result.synced > 0
            ? t('company.sync.toast.syncedChanges', { count: result.synced })
            : t('company.sync.toast.alreadyUpToDate'),
      });
    },
    onError: onErrorToast(toast, t, { titleKey: 'settings:company.sync.toast.queueError' }),
  });
  const pullMutation = useMutation({
    mutationFn: () =>
      vanillaClient.sync.pull.query({
        queueLimit: syncPreviewLimit,
        conflictLimit: syncPreviewLimit,
      }),
    onSuccess: async snapshot => {
      queryClient.setQueryData(syncSnapshotQueryKey, snapshot);
      await trpcUtils.operations.needsAttention.invalidate();
      toast.success({ title: t('company.sync.toast.snapshotRefreshed') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'settings:company.sync.toast.snapshotError' }),
  });

  const resolveMutation = useMutation({
    mutationFn: ({
      id,
      resolution,
      mergedData,
    }: {
      // explicit `| undefined` on optional fields.
      id: string;
      resolution: ConflictResolution;
      mergedData?: Record<string, unknown> | undefined;
      localRecordExists?: boolean | null | undefined;
    }) => vanillaClient.sync.resolve.mutate({ id, resolution, mergedData }),
    onSuccess: async (_result, variables) => {
      await refreshSyncSnapshot();
      setPendingResolution(null);
      toast.success({
        title:
          variables.resolution === 'local_wins'
            ? t('company.sync.toast.conflictLocalWins')
            : variables.resolution === 'remote_wins'
              ? variables.localRecordExists === false
                ? t('company.sync.toast.staleLocalDiscarded')
                : t('company.sync.toast.conflictRemoteWins')
              : t('company.sync.toast.conflictMerged'),
      });
    },
    onError: error => {
      // A rejected resolution must release the confirmation focus trap before
      // announcing the toast. Leaving the modal open makes the toast an
      // aria-hidden sibling, while mutateAsync would additionally leak the
      // handled rejection as a page-level unhandled promise.
      setPendingResolution(null);
      onErrorToast(toast, t, {
        titleKey: 'settings:company.sync.toast.conflictError',
      })(error);
    },
  });

  const retryMutation = useMutation({
    mutationFn: (id: string) => vanillaClient.sync.retry.mutate({ id }),
    onSettled: refreshSyncSnapshot,
    onError: onErrorToast(toast, t, { titleKey: 'settings:company.sync.toast.queueError' }),
  });

  const isRefreshing = snapshotQuery.isRefetching || pullMutation.isPending;

  return (
    <section className="card p-6 space-y-5">
      <div className="flex items-start gap-3">
        <div className="flex h-11 w-11 items-center justify-center rounded-xl bg-primary-100">
          <CloudUpload className="h-5 w-5 text-primary-700" />
        </div>
        <div className="space-y-1">
          <h2 className="text-lg font-semibold text-secondary-900">{t('company.sync.title')}</h2>
          <p className="text-sm text-secondary-500">{t('company.sync.description')}</p>
        </div>
      </div>

      {snapshotQuery.error && (
        <div className="rounded-xl border border-danger-200 bg-danger-50 px-4 py-3 text-sm text-danger-700">
          {translateServerError(snapshotQuery.error, t, t('errors:server.unknown'))}
        </div>
      )}

      <div className="pv-kpis grid-cols-2 sm:grid-cols-3 2xl:grid-cols-5">
        <SyncKpi
          icon={Clock}
          label={t('company.sync.pendingChanges')}
          value={formatCount(snapshot?.pendingCount)}
        />
        <SyncKpi
          icon={RotateCw}
          label={t('company.sync.retrying')}
          value={formatCount(snapshot?.retryingCount)}
        />
        <SyncKpi
          icon={XCircle}
          label={t('company.sync.failures')}
          value={formatCount(snapshot?.failedCount)}
          alarming={(snapshot?.failedCount ?? 0) > 0}
        />
        <SyncKpi
          icon={AlertTriangle}
          label={t('company.sync.conflicts')}
          value={formatCount(snapshot?.conflictsCount)}
          alarming={(snapshot?.conflictsCount ?? 0) > 0}
        />
        <SyncKpi
          icon={RefreshCw}
          label={t('company.sync.lastSync')}
          value={
            snapshot?.lastSyncAt ? formatDateTime(snapshot.lastSyncAt) : t('company.sync.notYet')
          }
          mono
        />
      </div>

      {snapshot && snapshot.pendingCount > 0 && (
        <div className="surface-panel-muted text-sm text-secondary-700">
          <span className="font-medium text-secondary-900">{t('company.sync.oldestQueued')}</span>{' '}
          {snapshot.oldestPendingAt
            ? formatDateTime(snapshot.oldestPendingAt)
            : t('company.sync.unknown')}
          {snapshot.failedCount > 0 && (
            <>
              {' · '}
              <span className="font-medium text-warning-800">
                {t('company.sync.failedItems', { count: snapshot.failedCount })}
              </span>
            </>
          )}
        </div>
      )}

      <CompanySyncActions
        isRefreshing={isRefreshing}
        isPulling={pullMutation.isPending}
        isPushing={pushMutation.isPending}
        canProcessQueue={(snapshot?.pendingCount ?? 0) > 0}
        onPullSnapshot={() => {
          pullMutation.mutate();
        }}
        onRefreshView={() => {
          void refreshSyncSnapshot();
        }}
        onProcessQueue={() => {
          pushMutation.mutate();
        }}
      />

      <CompanySyncQueuePreview
        isLoading={snapshotQuery.isLoading}
        items={queueItems}
        deadLetters={deadLetters}
        isRetrying={retryMutation.isPending}
        onRetry={canRetry ? id => retryMutation.mutate(id) : undefined}
      />
      <CompanySyncConflictPreview
        isLoading={snapshotQuery.isLoading}
        conflicts={conflicts}
        isResolving={resolveMutation.isPending}
        onOpenResolution={setPendingResolution}
      />

      <CompanySyncConflictModal
        pendingResolution={pendingResolution?.resolution === 'merged' ? null : pendingResolution}
        isLoading={resolveMutation.isPending}
        onClose={() => setPendingResolution(null)}
        onConfirm={() => {
          if (!pendingResolution) return;
          resolveMutation.mutate({
            id: pendingResolution.id,
            resolution: pendingResolution.resolution,
            localRecordExists: pendingResolution.localRecordExists,
          });
        }}
      />
      <CompanySyncMergeModal
        pendingResolution={pendingResolution?.resolution === 'merged' ? pendingResolution : null}
        isLoading={resolveMutation.isPending}
        onClose={() => setPendingResolution(null)}
        onConfirm={mergedData => {
          if (!pendingResolution) return;
          resolveMutation.mutate({
            id: pendingResolution.id,
            resolution: 'merged',
            mergedData,
            localRecordExists: pendingResolution.localRecordExists,
          });
        }}
      />
    </section>
  );
}
