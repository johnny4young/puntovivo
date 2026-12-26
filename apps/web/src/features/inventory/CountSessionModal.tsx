import { useCallback, useEffect, useRef, useState } from 'react';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import { useTranslation } from 'react-i18next';
import { useToast } from '@/components/feedback/ToastProvider';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { Badge, Button } from '@/components/ui';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { cn, formatDateTime, formatNumber } from '@/lib/utils';
import { CountIdentityEditor, CountIdentityReview } from './CountIdentityEditor';
import { countStatusTone } from './countPresentation';

type CountSession = inferRouterOutputs<AppRouter>['inventory']['getCountSession'];
type CountLine = CountSession['lines'][number];

interface DraftState {
  quantities: Record<string, string>;
  lotQuantities: Record<string, Record<string, string>>;
  serialText: Record<string, string>;
  emptySerialConfirmed: Record<string, boolean>;
}

type SaveLinePayload = {
  lineId: string;
  countedQuantity: number;
  version: number;
  identities?: Array<{ code: string; quantity: number }>;
};

const lineStatusTone = {
  pending: 'info',
  approved: 'success',
  recount_required: 'warning',
  cancelled: 'neutral',
} as const;

function isEditableLine(line: CountLine): boolean {
  return line.status === 'pending' || line.status === 'recount_required';
}

function buildLinePayload(
  line: CountLine,
  drafts: DraftState,
  lineVersions?: Map<string, number>
): SaveLinePayload | null {
  if (!isEditableLine(line)) return null;
  const version = lineVersions?.get(line.id) ?? line.version;
  if (line.trackingMode === 'lots') {
    const observations = (line.identities ?? []).map(identity => ({
      code: identity.code,
      raw: drafts.lotQuantities[line.id]?.[identity.code] ?? '',
    }));
    if (
      observations.some(
        row => row.raw.trim() === '' || !Number.isFinite(Number(row.raw)) || Number(row.raw) < 0
      )
    ) {
      return null;
    }
    const identities = observations.map(row => ({ code: row.code, quantity: Number(row.raw) }));
    return {
      lineId: line.id,
      countedQuantity: identities.reduce((sum, row) => sum + row.quantity, 0),
      version,
      identities,
    };
  }
  if (line.trackingMode === 'serials') {
    const codes = (drafts.serialText[line.id] ?? '')
      .split(/\r?\n/)
      .map(code => code.trim())
      .filter(Boolean);
    if (codes.length === 0 && !drafts.emptySerialConfirmed[line.id]) return null;
    return {
      lineId: line.id,
      countedQuantity: codes.length,
      version,
      identities: codes.map(code => ({ code, quantity: 1 })),
    };
  }
  const rawQuantity = drafts.quantities[line.id];
  if (rawQuantity === undefined || rawQuantity.trim() === '') return null;
  const countedQuantity = Number(rawQuantity);
  if (!Number.isFinite(countedQuantity) || countedQuantity < 0) return null;
  return { lineId: line.id, countedQuantity, version };
}

/** Lazy operator workflow: retain exact blind edits without loading them for stock browsing. */
export function CountSessionModal({
  sessionId,
  onClose,
}: {
  sessionId: string;
  onClose: () => void;
}) {
  const { t } = useTranslation(['inventoryControls', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const [drafts, setDrafts] = useState<DraftState>({
    quantities: {},
    lotQuantities: {},
    serialText: {},
    emptySerialConfirmed: {},
  });
  const [rejectReason, setRejectReason] = useState('');
  const [cancelReason, setCancelReason] = useState('');
  const [failedFirstSaveIds, setFailedFirstSaveIds] = useState<Set<string>>(() => new Set());
  const [isActionQueued, setIsActionQueued] = useState(false);

  const hydratedLineKeysRef = useRef<Map<string, string>>(new Map());
  const dirtyLineIdsRef = useRef<Set<string>>(new Set());
  const pendingLineIdsRef = useRef<Set<string>>(new Set());
  const savedOnceLineIdsRef = useRef<Set<string>>(new Set());
  const failedFirstSaveRef = useRef<Set<string>>(new Set());
  const actionQueuedRef = useRef(false);
  const workerRunningRef = useRef(false);
  const queuePromiseRef = useRef<Promise<void>>(Promise.resolve());
  const versionStateRef = useRef<{
    sessionId: string;
    sessionVersion: number;
    lineVersions: Map<string, number>;
  }>({ sessionId: '', sessionVersion: 0, lineVersions: new Map() });
  const draftsRef = useRef<DraftState>(drafts);
  const updateDrafts = (next: DraftState) => {
    draftsRef.current = next;
    setDrafts(next);
  };

  const query = trpc.inventory.getCountSession.useQuery({ id: sessionId });
  const session = query.data as CountSession | undefined;
  const sessionRef = useRef<CountSession | undefined>(session);

  useEffect(() => {
    sessionRef.current = session;
    if (!session) return;
    if (versionStateRef.current.sessionId !== session.id) {
      versionStateRef.current = {
        sessionId: session.id,
        sessionVersion: session.version,
        lineVersions: new Map(session.lines.map(line => [line.id, line.version])),
      };
      hydratedLineKeysRef.current.clear();
      dirtyLineIdsRef.current.clear();
      pendingLineIdsRef.current.clear();
      savedOnceLineIdsRef.current.clear();
      failedFirstSaveRef.current.clear();
      setFailedFirstSaveIds(new Set());
    } else if (session.version > versionStateRef.current.sessionVersion) {
      versionStateRef.current.sessionVersion = session.version;
    }

    for (const line of session.lines) {
      const tracked = versionStateRef.current.lineVersions.get(line.id);
      if (tracked === undefined || line.version > tracked) {
        versionStateRef.current.lineVersions.set(line.id, line.version);
      }
      if (line.status === 'pending' && line.countedQuantity !== null) {
        savedOnceLineIdsRef.current.add(line.id);
      } else if (line.status === 'recount_required') {
        savedOnceLineIdsRef.current.delete(line.id);
      }
    }

    if (session.status !== 'counting') {
      hydratedLineKeysRef.current.clear();
      dirtyLineIdsRef.current.clear();
      return;
    }

    const linesToHydrate = session.lines.filter(line => {
      if (dirtyLineIdsRef.current.has(line.id)) return false;
      const lineKey = `${line.id}:${line.version}:${line.status}`;
      return hydratedLineKeysRef.current.get(line.id) !== lineKey;
    });
    if (linesToHydrate.length === 0) return;

    for (const line of linesToHydrate) {
      hydratedLineKeysRef.current.set(line.id, `${line.id}:${line.version}:${line.status}`);
    }
    const nextLots = { ...draftsRef.current.lotQuantities };
    const nextSerials = { ...draftsRef.current.serialText };
    const nextEmpty = { ...draftsRef.current.emptySerialConfirmed };
    const nextQuantities = { ...draftsRef.current.quantities };
    for (const line of linesToHydrate) {
      nextLots[line.id] = Object.fromEntries(
        (line.identities ?? []).map(identity => [
          identity.code,
          identity.countedQuantity === null ? '' : String(identity.countedQuantity),
        ])
      );
      nextSerials[line.id] = (line.identities ?? [])
        .filter(identity => identity.countedQuantity === 1)
        .map(identity => identity.code)
        .join('\n');
      nextEmpty[line.id] = line.trackingMode === 'serials' && line.countedQuantity === 0;
      nextQuantities[line.id] = line.countedQuantity === null ? '' : String(line.countedQuantity);
    }
    updateDrafts({
      quantities: nextQuantities,
      lotQuantities: nextLots,
      serialText: nextSerials,
      emptySerialConfirmed: nextEmpty,
    });
  }, [session]);

  const invalidate = async (id: string) => {
    await Promise.all([
      utils.inventory.getCountSession.invalidate({ id }),
      utils.inventory.listCountSessions.invalidate(),
      utils.inventory.listMovements.invalidate(),
      utils.inventory.listEntries.invalidate(),
      utils.inventory.listStock.invalidate(),
      utils.inventory.listBalancesBySite.invalidate(),
      utils.inventory.listReplenishmentSuggestions.invalidate(),
      utils.products.list.invalidate(),
      utils.products.search.invalidate(),
      utils.productSerials.list.invalidate(),
      utils.productSerials.lookup.invalidate(),
      utils.inventoryLots.list.invalidate(),
      utils.inventoryLots.expiring.invalidate(),
    ]);
  };

  const saveMutation = useCriticalMutation('inventory.saveCountSession', {
    onError: onErrorToast(toast, t, {
      titleKey: 'inventoryControls:count.toast.saveError',
    }),
  });
  const submitMutation = useCriticalMutation('inventory.submitCountSession', {
    onSuccess: async data => {
      await invalidate(data.id);
      toast.success({ title: t('inventoryControls:count.toast.submitSuccess') });
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'inventoryControls:count.toast.submitError',
    }),
  });
  const approveMutation = useCriticalMutation('inventory.approveCountSession', {
    onSuccess: async data => {
      await invalidate(data.id);
      if (data.status === 'approved') {
        toast.success({ title: t('inventoryControls:count.toast.approveSuccess') });
      } else if (data.recountLineCount > 0) {
        toast.warning({
          title: t('inventoryControls:count.toast.partialApproveTitle'),
          description: t('inventoryControls:count.toast.partialApproveDescription', {
            approved: data.approvedLineCount,
            recount: data.recountLineCount,
          }),
        });
      }
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'inventoryControls:count.toast.approveError',
    }),
  });
  const rejectMutation = useCriticalMutation('inventory.rejectCountSession', {
    onSuccess: async data => {
      await invalidate(data.id);
      toast.success({ title: t('inventoryControls:count.toast.rejectSuccess') });
      setRejectReason('');
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'inventoryControls:count.toast.rejectError',
    }),
  });
  const cancelMutation = useCriticalMutation('inventory.cancelCountSession', {
    onSuccess: async data => {
      await invalidate(data.id);
      toast.success({
        title: t(
          data.approvedLineCount > 0
            ? 'inventoryControls:count.toast.cancelRemainingSuccess'
            : 'inventoryControls:count.toast.cancelSuccess'
        ),
      });
      setCancelReason('');
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'inventoryControls:count.toast.cancelError',
    }),
  });

  const isBlockingAction =
    isActionQueued ||
    submitMutation.isPending ||
    approveMutation.isPending ||
    rejectMutation.isPending ||
    cancelMutation.isPending;

  const enqueueLinesForSave = useCallback(
    (lineIds: string[]): Promise<void> => {
      for (const id of lineIds) pendingLineIdsRef.current.add(id);
      if (!workerRunningRef.current) {
        workerRunningRef.current = true;
        queuePromiseRef.current = (async () => {
          try {
            while (pendingLineIdsRef.current.size > 0) {
              const current = sessionRef.current;
              if (!current || current.status !== 'counting') {
                pendingLineIdsRef.current.clear();
                break;
              }
              const batchIds = [...pendingLineIdsRef.current];
              pendingLineIdsRef.current.clear();

              const linesById = new Map(current.lines.map(line => [line.id, line]));
              const payloadLines: SaveLinePayload[] = [];
              for (const lineId of batchIds) {
                const line = linesById.get(lineId);
                if (!line) continue;
                const payload = buildLinePayload(
                  line,
                  draftsRef.current,
                  versionStateRef.current.lineVersions
                );
                if (payload) payloadLines.push(payload);
              }
              if (payloadLines.length === 0) continue;

              const sentSnapshot = new Map(
                payloadLines.map(item => [item.lineId, JSON.stringify(item)])
              );
              const firstSaveIds = payloadLines
                .map(item => item.lineId)
                .filter(id => {
                  const line = linesById.get(id);
                  return (
                    line !== undefined &&
                    (line.countedQuantity === null || line.status === 'recount_required') &&
                    !savedOnceLineIdsRef.current.has(id)
                  );
                });

              try {
                const saved = await saveMutation.mutateAsync({
                  id: current.id,
                  version: versionStateRef.current.sessionVersion,
                  lines: payloadLines,
                });
                versionStateRef.current.sessionVersion = saved.version;
                for (const savedLine of saved.lines) {
                  versionStateRef.current.lineVersions.set(savedLine.id, savedLine.version);
                  if (savedLine.status === 'pending' && savedLine.countedQuantity !== null) {
                    savedOnceLineIdsRef.current.add(savedLine.id);
                  }
                }
                let failedChanged = false;
                for (const item of payloadLines) {
                  const line = linesById.get(item.lineId);
                  const latestPayload = line
                    ? buildLinePayload(
                        line,
                        draftsRef.current,
                        new Map([[item.lineId, item.version]])
                      )
                    : null;
                  const unchanged =
                    latestPayload !== null &&
                    JSON.stringify(latestPayload) === sentSnapshot.get(item.lineId);
                  if (unchanged) {
                    dirtyLineIdsRef.current.delete(item.lineId);
                  } else {
                    pendingLineIdsRef.current.add(item.lineId);
                  }
                  if (failedFirstSaveRef.current.delete(item.lineId)) {
                    failedChanged = true;
                  }
                }
                if (failedChanged) {
                  setFailedFirstSaveIds(new Set(failedFirstSaveRef.current));
                }
                sessionRef.current = saved;
                utils.inventory.getCountSession.setData?.({ id: saved.id }, saved);
                void utils.inventory.listCountSessions.invalidate();
              } catch {
                // Keep failed lines awaiting explicit reconfirmation, but continue
                // draining any unrelated pending lines queued while this batch ran.
                for (const id of batchIds) {
                  pendingLineIdsRef.current.delete(id);
                }
                let failedChanged = false;
                for (const id of firstSaveIds) {
                  if (!failedFirstSaveRef.current.has(id)) {
                    failedFirstSaveRef.current.add(id);
                    failedChanged = true;
                  }
                }
                if (failedChanged) {
                  setFailedFirstSaveIds(new Set(failedFirstSaveRef.current));
                }
              }
            }
          } finally {
            workerRunningRef.current = false;
          }
        })();
      }
      return queuePromiseRef.current;
    },
    [saveMutation, utils.inventory.getCountSession, utils.inventory.listCountSessions]
  );

  const collectUnsavedSavableLineIds = (current: CountSession): string[] =>
    current.lines
      .filter(
        line =>
          isEditableLine(line) &&
          (line.countedQuantity === null || line.status === 'recount_required') &&
          !savedOnceLineIdsRef.current.has(line.id) &&
          buildLinePayload(line, draftsRef.current, versionStateRef.current.lineVersions) !== null
      )
      .map(line => line.id);

  const markLineDirty = (lineId: string) => {
    dirtyLineIdsRef.current.add(lineId);
  };

  const commitLine = (lineId: string) => {
    if (!dirtyLineIdsRef.current.has(lineId) && !failedFirstSaveRef.current.has(lineId)) return;
    void enqueueLinesForSave([lineId]);
  };

  const runQueuedAction = async (fn: () => Promise<void>) => {
    if (actionQueuedRef.current) return;
    actionQueuedRef.current = true;
    setIsActionQueued(true);
    try {
      await queuePromiseRef.current;
      await fn();
    } catch {
      // Mutation handlers already surface the exact localized failure.
    } finally {
      actionQueuedRef.current = false;
      setIsActionQueued(false);
    }
  };

  const handleSave = async () => {
    if (!session || session.status !== 'counting') return;
    await queuePromiseRef.current;
    const toFlush = [
      ...new Set([
        ...dirtyLineIdsRef.current,
        ...failedFirstSaveRef.current,
        ...collectUnsavedSavableLineIds(sessionRef.current ?? session),
      ]),
    ];
    if (toFlush.length > 0) await enqueueLinesForSave(toFlush);
    if (failedFirstSaveRef.current.size > 0 || dirtyLineIdsRef.current.size > 0) return;
    await invalidate(session.id);
    toast.success({ title: t('inventoryControls:count.toast.saveSuccess') });
  };

  const handleSubmit = () => {
    if (!session || session.status !== 'counting') return;
    return runQueuedAction(async () => {
      // Never let Submit silently flush a line whose first autosave failed;
      // the operator must explicitly reconfirm it first.
      if (failedFirstSaveRef.current.size > 0) return;
      const linesToFlush = [
        ...new Set([
          ...dirtyLineIdsRef.current,
          ...collectUnsavedSavableLineIds(sessionRef.current ?? session),
        ]),
      ].filter(id => !failedFirstSaveRef.current.has(id));
      if (linesToFlush.length > 0) await enqueueLinesForSave(linesToFlush);
      if (failedFirstSaveRef.current.size > 0 || dirtyLineIdsRef.current.size > 0) return;
      await submitMutation.mutateAsync({
        id: session.id,
        version: versionStateRef.current.sessionVersion,
      });
    });
  };

  const handleCancel = () => {
    if (!session || cancelReason.trim().length < 3) return;
    return runQueuedAction(async () => {
      await cancelMutation.mutateAsync({
        id: session.id,
        version: versionStateRef.current.sessionVersion,
        reason: cancelReason.trim(),
      });
    });
  };

  const activeLines = session ? session.lines.filter(isEditableLine) : [];
  const savableActiveLines =
    session?.status === 'counting'
      ? activeLines.filter(line => buildLinePayload(line, drafts) !== null)
      : [];
  const allCounted =
    session?.status === 'counting' &&
    activeLines.length > 0 &&
    savableActiveLines.length === activeLines.length &&
    failedFirstSaveIds.size === 0;
  const showExpectedColumns =
    session !== undefined &&
    (session.approvedLineCount > 0 ||
      session.status === 'submitted' ||
      session.status === 'approved' ||
      session.status === 'rejected');
  const recountLines = session
    ? session.lines.filter(line => line.status === 'recount_required')
    : [];
  const canCancel =
    session !== undefined &&
    (session.status === 'counting' ||
      (session.status === 'submitted' && session.approvedLineCount > 0));
  const canReject = session?.status === 'submitted' && session.approvedLineCount === 0;
  const showLineBadges =
    session !== undefined &&
    (session.approvedLineCount > 0 ||
      session.recountLineCount > 0 ||
      session.cancelledLineCount > 0);

  return (
    <Modal
      isOpen
      onClose={onClose}
      title={t('inventoryControls:count.sessionTitle')}
      size="full"
      footer={
        <>
          {session?.status === 'counting' && (
            <>
              <ModalButton
                onClick={() => void handleSave()}
                disabled={
                  (savableActiveLines.length === 0 && failedFirstSaveIds.size === 0) ||
                  isBlockingAction
                }
              >
                {t('inventoryControls:count.saveProgress')}
              </ModalButton>
              <ModalButton
                variant="primary"
                onClick={() => void handleSubmit()}
                disabled={!allCounted || isBlockingAction}
              >
                {t('inventoryControls:count.submitForReview')}
              </ModalButton>
            </>
          )}
          {session?.status === 'submitted' && (
            <ModalButton
              variant="primary"
              onClick={() =>
                approveMutation.mutate({
                  id: session.id,
                  version: versionStateRef.current.sessionVersion,
                })
              }
              disabled={isBlockingAction}
            >
              {t('inventoryControls:count.approve')}
            </ModalButton>
          )}
          <ModalButton onClick={onClose}>{t('inventoryControls:actions.close')}</ModalButton>
        </>
      }
    >
      {query.isLoading && (
        <p className="text-sm text-secondary-500">{t('inventoryControls:count.loading')}</p>
      )}
      {query.error && (
        <p role="alert" className="text-sm text-danger-600">
          {translateServerError(query.error, t, t('errors:server.unknown'))}
        </p>
      )}
      {session && (
        <div className="space-y-5">
          <div className="grid gap-3 md:grid-cols-4">
            <div className="rounded-xl border border-secondary-200 p-4">
              <p className="text-xs uppercase text-secondary-500">
                {t('inventoryControls:count.site')}
              </p>
              <p className="mt-1 font-medium">{session.siteName}</p>
            </div>
            <div className="rounded-xl border border-secondary-200 p-4">
              <p className="text-xs uppercase text-secondary-500">
                {t('inventoryControls:count.status')}
              </p>
              <Badge className="mt-2" variant={countStatusTone[session.status]}>
                {t(`inventoryControls:count.statuses.${session.status}`)}
              </Badge>
            </div>
            <div className="rounded-xl border border-secondary-200 p-4">
              <p className="text-xs uppercase text-secondary-500">
                {t('inventoryControls:count.progress')}
              </p>
              <p className="mt-1 font-medium">
                {session.countedLineCount}/{session.lineCount}
              </p>
            </div>
            <div className="rounded-xl border border-secondary-200 p-4">
              <p className="text-xs uppercase text-secondary-500">
                {t('inventoryControls:count.created')}
              </p>
              <p className="mt-1 font-medium">{formatDateTime(session.createdAt)}</p>
            </div>
          </div>

          {session.status === 'counting' && (
            <div className="rounded-xl border border-primary-200 bg-primary-50 p-4 text-sm text-primary-900">
              <p className="font-medium">{t('inventoryControls:count.blindActive')}</p>
              <p className="mt-1">{t('inventoryControls:count.blindActiveHelp')}</p>
            </div>
          )}

          {recountLines.length > 0 && (
            <div
              role="status"
              className="rounded-xl border border-warning-200 bg-warning-50 p-4 text-sm text-warning-900"
            >
              <p className="font-medium">
                {t('inventoryControls:count.recountBannerTitle', {
                  count: recountLines.length,
                })}
              </p>
              <ul className="mt-2 space-y-1">
                {recountLines.map(line => (
                  <li key={line.id}>
                    <span className="font-medium">{line.productName}:</span>{' '}
                    {t(
                      `inventoryControls:count.recountReason.${line.recountReasonCode ?? 'default'}`,
                      {
                        defaultValue: t('inventoryControls:count.recountReason.default'),
                      }
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )}

          <div className="overflow-x-auto rounded-xl border border-secondary-200">
            <table className="min-w-full divide-y divide-secondary-200 text-sm">
              <thead className="bg-secondary-50 text-left text-xs uppercase text-secondary-500">
                <tr>
                  <th className="px-4 py-3">{t('inventoryControls:count.product')}</th>
                  {showExpectedColumns && (
                    <th className="px-4 py-3 text-right">
                      {t('inventoryControls:count.expected')}
                    </th>
                  )}
                  <th className="px-4 py-3 text-right">{t('inventoryControls:count.counted')}</th>
                  {showExpectedColumns && (
                    <th className="px-4 py-3 text-right">
                      {t('inventoryControls:count.netVariance')}
                    </th>
                  )}
                </tr>
              </thead>
              <tbody className="divide-y divide-secondary-200 bg-surface">
                {session.lines.map(line => {
                  const editable = session.status === 'counting' && isEditableLine(line);
                  const revealed = line.expectedQuantity !== null;
                  const needsReconfirm = failedFirstSaveIds.has(line.id);
                  return (
                    <tr
                      key={line.id}
                      className={cn(
                        line.status === 'recount_required' && 'bg-warning-50/40',
                        line.status === 'cancelled' && 'opacity-70'
                      )}
                    >
                      <td className="px-4 py-3">
                        <div className="flex flex-wrap items-center gap-2">
                          <p className="font-medium text-secondary-900">{line.productName}</p>
                          {showLineBadges && line.status !== 'pending' && (
                            <Badge variant={lineStatusTone[line.status]}>
                              {t(`inventoryControls:count.lineStatuses.${line.status}`)}
                            </Badge>
                          )}
                        </div>
                        <p className="text-xs text-secondary-500">{line.productSku}</p>
                        {needsReconfirm && (
                          <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-danger-700">
                            <span>{t('inventoryControls:count.reconfirmRequired')}</span>
                            <button
                              type="button"
                              className="btn-ghost h-7 px-2 text-xs font-medium text-danger-700"
                              onClick={() => void enqueueLinesForSave([line.id])}
                              disabled={isBlockingAction}
                            >
                              {t('inventoryControls:count.reconfirmAction')}
                            </button>
                          </div>
                        )}
                        {revealed && <CountIdentityReview identities={line.identities ?? []} />}
                      </td>
                      {showExpectedColumns && (
                        <td className="px-4 py-3 text-right tabular-nums">
                          {revealed ? formatNumber(line.expectedQuantity) : '—'}
                        </td>
                      )}
                      <td className="px-4 py-3 text-right">
                        {editable &&
                        (line.trackingMode === 'lots' || line.trackingMode === 'serials') ? (
                          <CountIdentityEditor
                            name={line.productName}
                            mode={line.trackingMode}
                            identities={line.identities ?? []}
                            lotQuantities={drafts.lotQuantities[line.id] ?? {}}
                            serialText={drafts.serialText[line.id] ?? ''}
                            emptyConfirmed={drafts.emptySerialConfirmed[line.id] ?? false}
                            disabled={isBlockingAction}
                            onLotChange={(code, value) => {
                              markLineDirty(line.id);
                              updateDrafts({
                                ...draftsRef.current,
                                lotQuantities: {
                                  ...draftsRef.current.lotQuantities,
                                  [line.id]: {
                                    ...draftsRef.current.lotQuantities[line.id],
                                    [code]: value,
                                  },
                                },
                              });
                            }}
                            onSerialChange={value => {
                              markLineDirty(line.id);
                              updateDrafts({
                                ...draftsRef.current,
                                serialText: { ...draftsRef.current.serialText, [line.id]: value },
                                emptySerialConfirmed: {
                                  ...draftsRef.current.emptySerialConfirmed,
                                  [line.id]: false,
                                },
                              });
                            }}
                            onEmptyConfirmed={value => {
                              markLineDirty(line.id);
                              updateDrafts({
                                ...draftsRef.current,
                                emptySerialConfirmed: {
                                  ...draftsRef.current.emptySerialConfirmed,
                                  [line.id]: value,
                                },
                              });
                            }}
                            onCommit={() => commitLine(line.id)}
                          />
                        ) : editable ? (
                          <input
                            className="pv-input ml-auto w-32 text-right tabular-nums"
                            type="number"
                            min="0"
                            step="0.001"
                            disabled={isBlockingAction}
                            value={drafts.quantities[line.id] ?? ''}
                            onChange={event => {
                              markLineDirty(line.id);
                              updateDrafts({
                                ...draftsRef.current,
                                quantities: {
                                  ...draftsRef.current.quantities,
                                  [line.id]: event.target.value,
                                },
                              });
                            }}
                            onBlur={() => commitLine(line.id)}
                            onKeyDown={event => {
                              if (event.key === 'Enter') {
                                event.preventDefault();
                                commitLine(line.id);
                              }
                            }}
                            aria-label={t('inventoryControls:count.quantityFor', {
                              name: line.productName,
                            })}
                          />
                        ) : line.countedQuantity !== null ? (
                          formatNumber(line.countedQuantity)
                        ) : (
                          '—'
                        )}
                      </td>
                      {showExpectedColumns && (
                        <td
                          className={cn(
                            'px-4 py-3 text-right font-medium tabular-nums',
                            revealed && (line.discrepancy ?? 0) < 0 && 'text-danger-700',
                            revealed && (line.discrepancy ?? 0) > 0 && 'text-success-700'
                          )}
                        >
                          {revealed && line.discrepancy !== null
                            ? `${line.discrepancy > 0 ? '+' : ''}${formatNumber(line.discrepancy)}`
                            : '—'}
                        </td>
                      )}
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>

          {canReject && (
            <div className="rounded-xl border border-secondary-200 p-4">
              <label className="label" htmlFor="inventory-count-reject-reason">
                {t('inventoryControls:count.rejectReason')}
              </label>
              <div className="mt-2 flex flex-col gap-2 sm:flex-row">
                <input
                  id="inventory-count-reject-reason"
                  className="pv-input flex-1"
                  value={rejectReason}
                  onChange={event => setRejectReason(event.target.value)}
                  placeholder={t('inventoryControls:count.rejectPlaceholder')}
                />
                <Button
                  variant="danger"
                  disabled={rejectReason.trim().length < 3 || isBlockingAction}
                  onClick={() =>
                    rejectMutation.mutate({
                      id: session.id,
                      version: versionStateRef.current.sessionVersion,
                      reason: rejectReason.trim(),
                    })
                  }
                >
                  {t('inventoryControls:count.reject')}
                </Button>
              </div>
            </div>
          )}

          {canCancel && (
            <div className="rounded-xl border border-secondary-200 p-4">
              <label className="label" htmlFor="inventory-count-cancel-reason">
                {t('inventoryControls:count.cancelReason')}
              </label>
              <div className="mt-2 flex flex-col gap-2 sm:flex-row">
                <input
                  id="inventory-count-cancel-reason"
                  className="pv-input flex-1"
                  value={cancelReason}
                  onChange={event => setCancelReason(event.target.value)}
                  placeholder={t('inventoryControls:count.cancelPlaceholder')}
                />
                <Button
                  variant="danger"
                  disabled={cancelReason.trim().length < 3 || isBlockingAction}
                  onClick={() => void handleCancel()}
                >
                  {t(
                    session.approvedLineCount > 0
                      ? 'inventoryControls:count.cancelRemaining'
                      : 'inventoryControls:count.cancel'
                  )}
                </Button>
              </div>
            </div>
          )}

          {session.status === 'rejected' && session.rejectionReason && (
            <div className="rounded-xl border border-danger-200 bg-danger-50 p-4 text-sm text-danger-900">
              <p className="font-medium">{t('inventoryControls:count.rejectedReason')}</p>
              <p className="mt-1">{session.rejectionReason}</p>
            </div>
          )}

          {session.cancellationReason && (
            <div className="rounded-xl border border-secondary-200 bg-secondary-50 p-4 text-sm text-secondary-900">
              <p className="font-medium">{t('inventoryControls:count.cancelledReason')}</p>
              <p className="mt-1">{session.cancellationReason}</p>
            </div>
          )}
        </div>
      )}
    </Modal>
  );
}
