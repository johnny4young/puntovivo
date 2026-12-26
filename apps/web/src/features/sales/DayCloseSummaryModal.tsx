import { useEffect, useId, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Flame, MessageSquareText, Scale, ShoppingBag, TrendingUp } from 'lucide-react';
import { useToast } from '@/components/feedback/ToastProvider';
import { ModalButton } from '@/components/form-controls/Modal';
import {
  UnsavedChangesActions,
  UnsavedChangesBody,
} from '@/components/navigation/UnsavedChangesPrompt';
import { useUnsavedChangesGuard } from '@/components/navigation/useUnsavedChangesGuard';
import { Overlay } from '@/components/overlay/Overlay';
import { extractServerErrorCode, translateServerError } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { formatCurrency, formatDate } from '@/lib/utils';
import { DayClosePulseCard } from './DayClosePulseCard';
import { buildDayPulseText, buildWhatsAppShareUrl, formatDayCloseMarginNote } from './dayPulse';

/**
 * Props for {@link DayCloseSummaryModal}.
 *
 * The modal is additive to the close flow: it mounts AFTER
 * `cashSessions.close` succeeds (the toast stays intact) and fetches the
 * ritual payload itself. Role gating is server-side — when the viewer is a
 * cashier the payload arrives with `margin: null` and profit-less top
 * products, so the component simply renders what it gets.
 */
interface DayCloseSummaryModalProps {
  /** The just-closed session; the parent only mounts the modal when set. */
  sessionId: string;
  onClose: () => void;
}

/** Cuadre semaphore state derived from the session's signed over/short. */
function balanceStateOf(overShort: number | null, balanced: boolean) {
  if (balanced) return 'balanced' as const;
  return (overShort ?? 0) > 0 ? ('over' as const) : ('short' as const);
}

const BALANCE_TONES = {
  balanced: 'border-success-300 bg-success-50 text-success-800',
  over: 'border-warning-300 bg-warning-50 text-warning-800',
  short: 'border-danger-300 bg-danger-50 text-danger-800',
} as const;

const TILE_CLASS = 'rounded-[16px] border border-line bg-surface p-4';
const TILE_LABEL_CLASS =
  'text-[10px] font-semibold uppercase tracking-[0.22em] text-muted-foreground';
const CASHIER_NOTE_MIN_LENGTH = 3;
const CASHIER_NOTE_MAX_LENGTH = 500;

export function DayCloseSummaryModal({ sessionId, onClose }: DayCloseSummaryModalProps) {
  const { t, i18n } = useTranslation(['sales', 'errors', 'common']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const noteInputId = useId();
  const [noteDraft, setNoteDraft] = useState('');
  const [noteError, setNoteError] = useState<string | null>(null);
  const [submittedNote, setSubmittedNote] = useState<{
    note: string;
    recordedAt: string;
  } | null>(null);

  const summaryQuery = trpc.cashSessions.dayCloseSummary.useQuery({ sessionId });
  const summary = summaryQuery.data;

  const submitNoteMutation = useCriticalMutation('cashSessions.submitCashierClosingNote', {
    onSuccess: async saved => {
      setNoteError(null);
      setNoteDraft('');
      setSubmittedNote({
        note: saved.cashierClosingNote,
        recordedAt: saved.cashierClosingNoteAt,
      });
      await Promise.all([
        utils.cashSessions.dayCloseSummary.invalidate({ sessionId }),
        utils.reports.dayClose.checklist.invalidate(),
      ]);
      toast.success({ title: t('sales:cashSession.dayClose.cashierNote.savedTitle') });
    },
    onError: error => {
      setNoteError(
        translateServerError(error, t, t('sales:cashSession.dayClose.cashierNote.errorTitle'))
      );
      // The server will never accept this note, so let it withdraw the form.
      if (extractServerErrorCode(error)?.startsWith('CASHIER_CLOSING_NOTE_')) {
        void utils.cashSessions.dayCloseSummary.invalidate({ sessionId });
      }
    },
  });

  const formatTime = useMemo(() => {
    const formatter = new Intl.DateTimeFormat(i18n.language, {
      hour: 'numeric',
      minute: '2-digit',
    });
    return (iso: string) => formatter.format(new Date(iso));
  }, [i18n.language]);

  const balanceState = summary
    ? balanceStateOf(summary.session.overShort, summary.session.balanced)
    : null;
  const recordedCashierNote = summary?.session.cashierClosingNote ?? submittedNote?.note ?? null;
  const recordedCashierNoteAt =
    summary?.session.cashierClosingNoteAt ?? submittedNote?.recordedAt ?? null;
  const canSubmitCashierNote =
    Boolean(summary && !summary.session.balanced && summary.session.canSubmitCashierClosingNote) &&
    recordedCashierNote === null;

  const isSavingNote = submitNoteMutation.isPending && submittedNote === null;
  const { requestClose, isExitConfirmationOpen, keepEditing, discardChanges } =
    useUnsavedChangesGuard({ when: canSubmitCashierNote && noteDraft.trim() !== '', onClose });
  const handleRequestClose = () => {
    if (!isSavingNote) requestClose();
  };

  const keepEditingId = `${noteInputId}-keep-editing`;
  const wasExitConfirmationOpen = useRef(false);
  useEffect(() => {
    if (wasExitConfirmationOpen.current === isExitConfirmationOpen) return;
    wasExitConfirmationOpen.current = isExitConfirmationOpen;
    document.getElementById(isExitConfirmationOpen ? keepEditingId : noteInputId)?.focus();
  }, [isExitConfirmationOpen, keepEditingId, noteInputId]);

  return (
    <Overlay
      isOpen
      onClose={handleRequestClose}
      closeOnBackdrop={!isSavingNote && !isExitConfirmationOpen}
      closeOnEsc={!isSavingNote && !isExitConfirmationOpen}
      showCloseButton={!isExitConfirmationOpen}
      size="lg"
      kicker={t('cashSession.dayClose.kicker')}
      title={t('cashSession.dayClose.title')}
      description={
        summary
          ? t('cashSession.dayClose.subtitle', {
              registerName: summary.session.registerName,
              date: formatDate(summary.session.closedAt),
            })
          : undefined
      }
      footer={
        isExitConfirmationOpen ? (
          <UnsavedChangesActions
            keepEditingId={keepEditingId}
            keepEditingLabel={t('common:unsavedChanges.keepEditingAction')}
            discardLabel={t('common:unsavedChanges.discardAction')}
            onKeepEditing={keepEditing}
            onDiscard={discardChanges}
          />
        ) : (
          <ModalButton
            variant="primary"
            onClick={handleRequestClose}
            disabled={isSavingNote}
            className="sm:min-w-[10rem]"
          >
            {t('cashSession.dayClose.finish')}
          </ModalButton>
        )
      }
    >
      {isExitConfirmationOpen && (
        <UnsavedChangesBody
          summary={t('common:unsavedChanges.summary')}
          message={t('common:unsavedChanges.message')}
        />
      )}
      <div
        hidden={isExitConfirmationOpen}
        className="space-y-4 rounded-[20px] bg-surface-2 p-4 text-ink sm:p-5"
        data-testid="day-close-summary"
        aria-busy={summaryQuery.isPending}
      >
        {summaryQuery.isPending && (
          <p role="status" className="animate-pulse py-8 text-center text-sm text-muted-foreground">
            {t('cashSession.dayClose.loading')}
          </p>
        )}

        {summaryQuery.isError && (
          <p
            role="alert"
            className="rounded-2xl border border-danger-300 bg-danger-50 px-4 py-3 text-sm text-danger-800"
          >
            {t('cashSession.dayClose.error')}
          </p>
        )}

        {summary && balanceState && (
          <>
            <section
              className={`grid gap-3 sm:grid-cols-2 ${summary.margin ? 'lg:grid-cols-4' : 'lg:grid-cols-3'}`}
            >
              <div className={TILE_CLASS}>
                <p className={TILE_LABEL_CLASS}>
                  <ShoppingBag className="mr-1.5 inline h-3 w-3" aria-hidden="true" />
                  {t('cashSession.dayClose.salesTitle')}
                </p>
                <p className="mt-1.5 font-display text-2xl tabular-nums tracking-[-0.02em] text-ink">
                  {formatCurrency(summary.day.revenue)}
                </p>
                <p className="mt-0.5 text-[11.5px] text-muted-foreground">
                  {t('cashSession.dayClose.salesCount', { count: summary.day.salesCount })}
                </p>
              </div>

              <div
                className={`rounded-[16px] border p-4 ${BALANCE_TONES[balanceState]}`}
                data-testid="day-close-balance"
              >
                <p className="text-[10px] font-semibold uppercase tracking-[0.22em]">
                  <Scale className="mr-1.5 inline h-3 w-3" aria-hidden="true" />
                  {t('cashSession.dayClose.balanceTitle')}
                </p>
                <p className="mt-1.5 font-display text-lg tracking-[-0.01em]">
                  {t(`cashSession.dayClose.balance.${balanceState}`, {
                    amount: formatCurrency(Math.abs(summary.session.overShort ?? 0)),
                  })}
                </p>
                <p className="mt-0.5 text-[11.5px] opacity-85">
                  {t('cashSession.dayClose.counted', {
                    amount: formatCurrency(summary.session.actualCount ?? 0),
                  })}
                </p>
              </div>

              {summary.margin && (
                <div className={TILE_CLASS} data-testid="day-close-margin">
                  <p className={TILE_LABEL_CLASS}>
                    <TrendingUp className="mr-1.5 inline h-3 w-3" aria-hidden="true" />
                    {t('cashSession.dayClose.marginTitle')}
                  </p>
                  <p className="mt-1.5 font-display text-2xl tabular-nums tracking-[-0.02em] text-ink">
                    {summary.margin.grossProfit === null || summary.margin.grossMarginPct === null
                      ? t('cashSession.dayClose.marginNoCost')
                      : formatCurrency(summary.margin.grossProfit)}
                  </p>
                  <p className="mt-0.5 text-[11.5px] text-muted-foreground">
                    {summary.margin.grossMarginPct === null
                      ? t('cashSession.dayClose.marginNoCostDetail')
                      : `${t('cashSession.dayClose.marginDetail', {
                          percent: summary.margin.grossMarginPct.toFixed(1),
                        })}${formatDayCloseMarginNote(summary.margin.uncostedRevenue, t)}`}
                  </p>
                </div>
              )}

              <div className={TILE_CLASS} data-testid="day-close-streak">
                <p className={TILE_LABEL_CLASS}>
                  <Flame className="mr-1.5 inline h-3 w-3" aria-hidden="true" />
                  {t('cashSession.dayClose.streakTitle')}
                </p>
                {summary.streakDays > 0 ? (
                  <p className="mt-1.5 font-display text-2xl tabular-nums tracking-[-0.02em] text-ink">
                    <span aria-hidden="true">🔥 </span>
                    {t('cashSession.dayClose.streakDays', { count: summary.streakDays })}
                  </p>
                ) : (
                  <p className="mt-1.5 text-[12.5px] leading-5 text-muted-foreground">
                    {t('cashSession.dayClose.streakZero')}
                  </p>
                )}
              </div>
            </section>

            {!summary.session.balanced && recordedCashierNote && (
              <section
                className="rounded-[16px] border border-line bg-surface p-4"
                data-testid="day-close-cashier-note-readonly"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <p className={TILE_LABEL_CLASS}>
                    <MessageSquareText className="mr-1.5 inline h-3 w-3" aria-hidden="true" />
                    {t('cashSession.dayClose.cashierNote.title')}
                  </p>
                  {recordedCashierNoteAt && (
                    <span className="text-[11.5px] text-muted-foreground">
                      {t('cashSession.dayClose.cashierNote.savedMeta', {
                        time: formatTime(recordedCashierNoteAt),
                      })}
                    </span>
                  )}
                </div>
                <p className="mt-2 whitespace-pre-wrap text-[13.5px] leading-5 text-ink">
                  {recordedCashierNote}
                </p>
              </section>
            )}

            {canSubmitCashierNote && (
              <form
                className="rounded-[16px] border border-warning-400/50 bg-surface p-4"
                data-testid="day-close-cashier-note-form"
                onSubmit={event => {
                  event.preventDefault();
                  const trimmed = noteDraft.trim();
                  if (trimmed.length < CASHIER_NOTE_MIN_LENGTH || submitNoteMutation.isPending) {
                    return;
                  }
                  setNoteError(null);
                  submitNoteMutation.mutate({ sessionId, note: trimmed });
                }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <label htmlFor={noteInputId} className={TILE_LABEL_CLASS}>
                    <MessageSquareText className="mr-1.5 inline h-3 w-3" aria-hidden="true" />
                    {t('cashSession.dayClose.cashierNote.label')}
                  </label>
                  <span
                    className="font-mono text-[11px] tabular-nums text-muted-foreground"
                    data-testid="day-close-cashier-note-counter"
                  >
                    {t('cashSession.dayClose.cashierNote.counter', {
                      count: noteDraft.length,
                      max: CASHIER_NOTE_MAX_LENGTH,
                    })}
                  </span>
                </div>
                <textarea
                  id={noteInputId}
                  rows={3}
                  maxLength={CASHIER_NOTE_MAX_LENGTH}
                  value={noteDraft}
                  onChange={event => {
                    setNoteDraft(event.target.value);
                    if (noteError) setNoteError(null);
                  }}
                  placeholder={t('cashSession.dayClose.cashierNote.placeholder')}
                  className="mt-2.5 w-full rounded-xl border border-line-strong bg-surface-2 px-3 py-2 text-sm text-ink placeholder:text-fg3 focus:border-primary-400 focus:outline-none focus:ring-2 focus:ring-primary-400/30"
                  data-testid="day-close-cashier-note-input"
                  disabled={submitNoteMutation.isPending}
                />
                <div className="mt-3 flex flex-wrap justify-end gap-2">
                  <ModalButton
                    type="button"
                    variant="secondary"
                    onClick={handleRequestClose}
                    disabled={isSavingNote}
                    testId="day-close-cashier-note-skip"
                  >
                    {t('cashSession.dayClose.cashierNote.skip')}
                  </ModalButton>
                  <ModalButton
                    type="submit"
                    variant="primary"
                    disabled={
                      submitNoteMutation.isPending ||
                      noteDraft.trim().length < CASHIER_NOTE_MIN_LENGTH
                    }
                    testId="day-close-cashier-note-submit"
                  >
                    {submitNoteMutation.isPending
                      ? t('cashSession.dayClose.cashierNote.saving')
                      : t('cashSession.dayClose.cashierNote.save')}
                  </ModalButton>
                </div>
              </form>
            )}

            {noteError && (
              <p
                role="alert"
                className="rounded-xl border border-danger-300 bg-danger-50 px-3 py-2 text-xs text-danger-800"
                data-testid="day-close-cashier-note-error"
              >
                {noteError}
              </p>
            )}

            {summary.pulse && summary.margin && (
              // the card's share anchor uses the canonical
              // buildDayPulseText payload (aggregate metrics only).
              <DayClosePulseCard
                shareUrl={buildWhatsAppShareUrl(buildDayPulseText(summary, t))}
                date={summary.day.date}
                salesCount={summary.day.salesCount}
                revenue={summary.day.revenue}
                averageTicket={summary.pulse.averageTicket}
                previousWeekRevenue={summary.pulse.previousWeekRevenue}
                revenueChangePct={summary.pulse.revenueChangePct}
                grossProfit={summary.margin.grossProfit}
                grossMarginPct={summary.margin.grossMarginPct}
                uncostedRevenue={summary.margin.uncostedRevenue}
              />
            )}

            <section className={TILE_CLASS} data-testid="day-close-top-products">
              <p className={TILE_LABEL_CLASS}>{t('cashSession.dayClose.topProductsTitle')}</p>
              <p className="mt-1 text-xs text-muted-foreground">
                {t('cashSession.dayClose.topProductsBasis')}
              </p>
              {summary.topProducts.length === 0 ? (
                <p className="mt-2 text-[12.5px] text-muted-foreground">
                  {t('cashSession.dayClose.noSales')}
                </p>
              ) : (
                <ul className="mt-2 space-y-2">
                  {summary.topProducts.map((product, index) => (
                    <li
                      key={product.productId}
                      className="flex items-center justify-between gap-3 rounded-[10px] border border-line bg-surface-2/60 px-3 py-2"
                    >
                      <span className="flex min-w-0 items-center gap-2.5">
                        <span className="font-mono text-[11px] text-muted-foreground">
                          {index + 1}
                        </span>
                        <span className="truncate text-[13px] text-ink">{product.name}</span>
                      </span>
                      <span className="flex shrink-0 items-baseline gap-3 font-mono text-[12px] tabular-nums">
                        <span className="text-secondary-700">
                          {formatCurrency(product.revenue)}
                        </span>
                        {product.grossProfit !== null && (
                          <span
                            className={
                              product.grossProfit < 0 ? 'text-danger-700' : 'text-success-700'
                            }
                          >
                            {t(
                              product.grossProfit < 0
                                ? 'cashSession.dayClose.lossShort'
                                : 'cashSession.dayClose.profitShort',
                              { amount: formatCurrency(Math.abs(product.grossProfit)) }
                            )}
                          </span>
                        )}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </section>
          </>
        )}
      </div>
    </Overlay>
  );
}
