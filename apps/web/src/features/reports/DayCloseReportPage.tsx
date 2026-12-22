import { lazy, Suspense, useEffect, useMemo, useState } from 'react';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import {
  AlertTriangle,
  Banknote,
  Bot,
  CheckCircle2,
  FileCheck2,
  Landmark,
  ReceiptText,
  RefreshCw,
  RotateCcw,
  Scale,
  ShoppingBag,
  TrendingUp,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { EmptyState } from '@/components/feedback/EmptyState';
import { useToast } from '@/components/feedback/ToastProvider';
import { KpiTile, StatusStrip, Button } from '@/components/ui';
import { useAuth } from '@/features/auth/AuthProvider';
import { useTenant } from '@/features/tenant/TenantProvider';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import { useIsModuleActive } from '@/features/modules';
import { calendarDayAt, formatDate } from '@/lib/utils';
import { extractServerErrorCode, translateServerError } from '@/lib/translateServerError';
import { DayCloseChecklist } from './DayCloseChecklist';
import { fetchProtectedApi, trpc } from '@/lib/trpc';
import { onErrorToast } from '@/lib/mutationHelpers';
import { isTaskActivationKey, useTaskMeasurementController } from '@/lib/taskMeasurement';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { downloadFile } from '@/services/export/exportService';
import { DayCloseSignoffCard } from './DayCloseSignoffCard';
import { PaymentMethodProfitTable } from './PaymentMethodProfitTable';
import { formatReportMoney, SECTION_CLASS } from './dayCloseReportFormat';
import { Metric, SectionTitle } from './DayCloseReportParts';

const DayCloseTransferPanel = lazy(() =>
  import('./DayCloseTransferPanel').then(module => ({
    default: module.DayCloseTransferPanel,
  }))
);
type DayCloseReport = inferRouterOutputs<AppRouter>['reports']['dayClose']['preview'];
type ReadinessCode = DayCloseReport['readiness']['warnings'][number];
/** -141b — manager report with immutable sign-off evidence. */
export function DayCloseReportPage() {
  const { t, i18n } = useTranslation(['reports', 'errors']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const { user } = useAuth();
  const { tenantSettings } = useTenant();
  const canSeeProfitability =
    user?.role === 'admin' ||
    (user?.role === 'manager' && Boolean(tenantSettings?.cashClose?.allowManagersProfitInDayClose));
  const locale = useResolvedLocale();
  const anomalyModuleActive = useIsModuleActive('anomaly-detection');
  const dayCloseMeasurement = useTaskMeasurementController();
  const today = useMemo(() => calendarDayAt(new Date(), locale.timezone), [locale.timezone]);
  // Keep following the tenant timezone while locale state hydrates. Once the
  // operator picks a date, preserve that explicit choice.
  const [selectedDate, setSelectedDate] = useState<string | null>(null);
  const [isDownloadingPdf, setIsDownloadingPdf] = useState(false);
  const [evidenceChangedNotice, setEvidenceChangedNotice] = useState(false);
  const date = selectedDate ?? today;
  const signoffQuery = trpc.reports.dayClose.signoff.useQuery(
    {
      date,
    },
    {
      staleTime: 30_000,
    }
  );
  const signoff = signoffQuery.data ?? null;
  const reportQuery = trpc.reports.dayClose.preview.useQuery(
    {
      date,
    },
    {
      staleTime: 30_000,
      enabled: signoffQuery.isSuccess && !signoff,
    }
  );
  const report = signoff?.report ?? reportQuery.data;
  // Profitability split queried separately so the signed day-close evidence hash
  // stays untouched; access honors the admin-only default or tenant manager opt-in.
  const profitQuery = trpc.reports.profit.margin.useQuery(
    {
      fromDay: date,
      toDay: date,
      limit: 1,
    },
    {
      enabled: canSeeProfitability && Boolean(report),
      staleTime: 30_000,
    }
  );
  useEffect(() => {
    if (signoffQuery.isSuccess && !signoff) {
      dayCloseMeasurement.ensure('close_day');
    }
    if (report && !signoff) {
      dayCloseMeasurement.markUsableControl();
    }
  }, [dayCloseMeasurement, report, signoff, signoffQuery.isSuccess]);
  const signOffMutation = useCriticalMutation('reports.dayClose.signOff', {
    onSuccess: async (_signed, variables) => {
      setEvidenceChangedNotice(false);
      await utils.reports.dayClose.signoff.invalidate({
        date: variables.date,
      });
      toast.success({
        title: t('reports:dayClose.signoff.successTitle'),
        description: t('reports:dayClose.signoff.successDescription'),
      });
      dayCloseMeasurement.finish('success');
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'reports:dayClose.signoff.errorTitle',
      extra: (_description, error) => {
        dayCloseMeasurement.recordValidationError();
        if (extractServerErrorCode(error) === 'DAY_CLOSE_EVIDENCE_CHANGED') {
          setEvidenceChangedNotice(true);
          void utils.reports.dayClose.preview?.invalidate({ date });
          void utils.reports.dayClose.checklist?.invalidate({ date });
          void reportQuery.refetch();
        }
      },
    }),
  });
  const cashierNoteTimeFormatter = useMemo(
    () =>
      new Intl.DateTimeFormat(i18n.language, {
        hour: 'numeric',
        minute: '2-digit',
        timeZone: report?.timeZone ?? locale.timezone,
      }),
    [i18n.language, locale.timezone, report?.timeZone]
  );
  const isLoading =
    signoffQuery.isPending || (signoffQuery.isSuccess && !signoff && reportQuery.isPending);
  const queryError = signoffQuery.error ?? reportQuery.error;
  const isRefreshing =
    signoffQuery.isFetching ||
    reportQuery.isFetching ||
    (canSeeProfitability && profitQuery.isFetching);
  const refresh = async () => {
    const refreshedSignoff = await signoffQuery.refetch();
    const refreshedReport = refreshedSignoff.data?.report ?? (await reportQuery.refetch()).data;
    if (canSeeProfitability && refreshedReport) await profitQuery.refetch();
  };
  const downloadSignedPdf = async () => {
    if (!signoff?.pdf) return;
    setIsDownloadingPdf(true);
    try {
      const response = await fetchProtectedApi(
        `/api/reports/day-close/artifacts/${encodeURIComponent(signoff.pdf.id)}`
      );
      if (!response.ok) throw new Error(`Day-close PDF download failed with ${response.status}`);
      const contentType = response.headers.get('content-type')?.split(';')[0]?.trim();
      if (contentType !== signoff.pdf.mimeType)
        throw new Error('Unexpected day-close PDF MIME type');
      const bytes = await response.arrayBuffer();
      if (bytes.byteLength !== signoff.pdf.byteSize) throw new Error('Day-close PDF size mismatch');
      const digest = await crypto.subtle.digest('SHA-256', bytes);
      const payloadHash = Array.from(new Uint8Array(digest), byte =>
        byte.toString(16).padStart(2, '0')
      ).join('');
      if (payloadHash !== signoff.pdf.payloadHash) throw new Error('Day-close PDF hash mismatch');
      downloadFile(
        new Blob([bytes], {
          type: signoff.pdf.mimeType,
        }),
        signoff.pdf.filename
      );
      toast.success({
        title: t('reports:dayClose.signoff.pdfDownloadedTitle'),
        description: t('reports:dayClose.signoff.pdfDownloadedDescription'),
      });
    } catch {
      toast.error({
        title: t('reports:dayClose.signoff.pdfDownloadError'),
      });
    } finally {
      setIsDownloadingPdf(false);
    }
  };
  return (
    <div
      className="space-y-6"
      data-testid="day-close-report-page"
      data-task-measurement="close_day"
      onPointerDownCapture={() => dayCloseMeasurement.recordInteraction()}
      onKeyDownCapture={event => {
        if (isTaskActivationKey(event.key)) {
          dayCloseMeasurement.recordInteraction();
        }
      }}
    >
      <header className="flex flex-col gap-4 lg:flex-row lg:items-end lg:justify-between">
        <div>
          <p className="pv-kicker">{t('dayClose.kicker')}</p>
          <h1 data-shell-title className="pv-title text-2xl">
            {t('dayClose.title')}
          </h1>
          <p className="mt-2 max-w-3xl text-sm text-secondary-500">{t('dayClose.description')}</p>
        </div>
        <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
          <label className="block">
            <span className="label">{t('dayClose.dateLabel')}</span>
            <input
              type="date"
              className="input mt-1 min-w-[10.5rem]"
              value={date}
              max={today}
              onChange={event => {
                const nextDate = event.target.value || today;
                if (selectedDate !== null && nextDate !== selectedDate) {
                  dayCloseMeasurement.recordBacktrack();
                }
                setEvidenceChangedNotice(false);
                setSelectedDate(nextDate);
              }}
            />
          </label>
          <Button
            type="button"
            className="justify-center"
            onClick={() => void refresh()}
            disabled={isRefreshing}
            variant="outline"
          >
            <RefreshCw className={isRefreshing ? 'animate-spin' : ''} aria-hidden="true" />
            {t('dayClose.refresh')}
          </Button>
        </div>
      </header>

      {isLoading && (
        <div className="card p-8 text-center text-sm text-secondary-500" role="status">
          {t('dayClose.loading')}
        </div>
      )}

      {queryError && (
        <StatusStrip
          tone="danger"
          icon={AlertTriangle}
          title={translateServerError(queryError, t, t('reports:dayClose.error'))}
          role="alert"
        />
      )}

      {report && (
        <>
          {evidenceChangedNotice && !signoff && (
            <StatusStrip
              tone="warning"
              icon={AlertTriangle}
              title={t('dayClose.signoff.evidenceChanged')}
              role="alert"
              data-testid="day-close-evidence-changed"
            />
          )}
          <DayCloseSignoffCard
            key={`${date}:${signoff?.id ?? 'draft'}`}
            date={date}
            report={report}
            signoff={signoff}
            isSigning={signOffMutation.isPending}
            isDownloadingPdf={isDownloadingPdf}
            onSign={() => {
              dayCloseMeasurement.markFirstProgress();
              signOffMutation.mutate({
                date,
                attestationAccepted: true,
              });
            }}
            onDownloadPdf={() => void downloadSignedPdf()}
          />
          <section
            className={`rounded-2xl border px-4 py-3 ${report.readiness.readyToSign ? 'border-success-300 bg-success-50 text-success-900' : 'border-warning-300 bg-warning-50 text-warning-950'}`}
            data-testid="day-close-readiness"
          >
            <div className="flex items-start gap-3">
              {report.readiness.readyToSign ? (
                <CheckCircle2 className="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
              ) : (
                <AlertTriangle className="mt-0.5 h-5 w-5 shrink-0" aria-hidden="true" />
              )}
              <div>
                <p className="font-semibold">
                  {t(
                    signoff
                      ? 'dayClose.readiness.signed'
                      : report.readiness.readyToSign
                        ? 'dayClose.readiness.ready'
                        : 'dayClose.readiness.blocked'
                  )}
                </p>
                <p className="mt-0.5 text-xs opacity-80">
                  {t('dayClose.readiness.generated', {
                    date: formatDate(`${report.date}T12:00:00.000Z`, {
                      timeZone: 'UTC',
                    }),
                    timeZone: report.timeZone,
                  })}
                </p>
              </div>
            </div>
            <DayCloseChecklist
              report={report}
              frozen={signoff !== null}
              formatAmount={amount => formatReportMoney(amount, report.currencyCode)}
            />
          </section>

          <div
            className={`pv-kpis grid grid-cols-1 sm:grid-cols-2 ${report.fiscal.total > 0 ? 'lg:grid-cols-4' : 'lg:grid-cols-3'}`}
          >
            <KpiTile
              icon={Banknote}
              label={t('dayClose.kpis.netRevenue')}
              value={formatReportMoney(report.sales.netRevenue, report.currencyCode)}
              context={t('dayClose.kpis.netRevenueContext', {
                gross: formatReportMoney(report.sales.grossRevenue, report.currencyCode),
              })}
              tone="primary"
              mono
            />
            <KpiTile
              icon={ShoppingBag}
              label={t('dayClose.kpis.sales')}
              value={String(report.sales.count)}
              context={t('dayClose.kpis.refunds', {
                count: report.adjustments.refunds.count,
                amount: formatReportMoney(report.adjustments.refunds.amount, report.currencyCode),
              })}
              tone="ink"
              mono
            />
            <KpiTile
              icon={Scale}
              label={t('dayClose.kpis.cashVariance')}
              value={formatReportMoney(report.cash.overShort, report.currencyCode)}
              context={[
                t('dayClose.kpis.cashFormula', {
                  counted: formatReportMoney(report.cash.counted, report.currencyCode),
                  expected: formatReportMoney(report.cash.expected, report.currencyCode),
                }),
                ...(report.cash.openSessions > 0
                  ? [t('dayClose.kpis.cashOpenNote', { count: report.cash.openSessions })]
                  : []),
              ].join(' · ')}
              tone={report.cash.discrepancySessions > 0 ? 'warning' : 'success'}
              mono
            />
            {report.fiscal.total > 0 && (
              <KpiTile
                icon={FileCheck2}
                label={t('dayClose.kpis.fiscal')}
                value={String(report.fiscal.total)}
                context={t('dayClose.kpis.fiscalNet', {
                  amount: formatReportMoney(report.fiscal.totalAmount, report.currencyCode),
                })}
                tone={report.fiscal.byStatus.rejected > 0 ? 'danger' : 'success'}
                mono
              />
            )}
          </div>

          <div className="grid gap-6 xl:grid-cols-2">
            <section className={SECTION_CLASS} data-testid="day-close-sales-section">
              <SectionTitle icon={ReceiptText} title={t('dayClose.sections.sales')} />
              <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                <Metric
                  label={t('dayClose.metrics.subtotal')}
                  value={formatReportMoney(report.sales.subtotal, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.discounts')}
                  value={formatReportMoney(report.sales.discounts, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.taxes')}
                  value={formatReportMoney(report.sales.taxes, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.tips')}
                  value={formatReportMoney(report.sales.tips, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.serviceCharges')}
                  value={formatReportMoney(report.sales.serviceCharges, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.refunds')}
                  value={formatReportMoney(report.sales.refundAmount, report.currencyCode)}
                />
              </div>
            </section>

            <section className={SECTION_CLASS} data-testid="day-close-payments-section">
              <SectionTitle icon={Landmark} title={t('dayClose.sections.payments')} />
              <p className="text-xs leading-5 text-secondary-500">{t('dayClose.payments.note')}</p>
              {report.payments.length === 0 ? (
                <EmptyState
                  icon={Landmark}
                  title={t('dayClose.empty.paymentsTitle')}
                  description={t('dayClose.empty.paymentsDescription')}
                />
              ) : (
                <div className="overflow-x-auto">
                  <table className="pv-table [&_td:first-child]:min-w-0 [&_td]:px-2 [&_th:first-child]:min-w-0 [&_th]:px-2 sm:[&_td]:px-3 sm:[&_th]:px-3">
                    <thead>
                      <tr>
                        <th>{t('dayClose.payments.method')}</th>
                        <th className="num">{t('dayClose.payments.transactions')}</th>
                        <th className="num">{t('dayClose.payments.amount')}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {report.payments.map(payment => (
                        <tr key={payment.method}>
                          <td className="pname">
                            {t(`dayClose.paymentMethods.${payment.method}`)}
                          </td>
                          <td className="num">{payment.transactionCount}</td>
                          <td className="num">
                            {formatReportMoney(payment.amount, report.currencyCode)}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </section>

            {canSeeProfitability && (
              <section
                className={`${SECTION_CLASS} xl:col-span-2`}
                data-testid="day-close-payment-profitability-section"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <SectionTitle
                    icon={TrendingUp}
                    title={t('dayClose.sections.paymentProfitability')}
                  />
                  {signoff && (
                    <span
                      className="rounded-full bg-warning-50 px-2 py-0.5 text-xs font-medium text-warning-700"
                      data-testid="day-close-payment-profitability-live"
                    >
                      {t('dayClose.paymentProfitabilityLive')}
                    </span>
                  )}
                </div>
                <p className="text-xs leading-5 text-secondary-500">
                  {t('margin.byPaymentMethod.note')}
                </p>
                {profitQuery.isPending ? (
                  <p className="text-sm text-secondary-500">{t('margin.loading')}</p>
                ) : profitQuery.error ? (
                  <StatusStrip
                    tone="danger"
                    icon={AlertTriangle}
                    title={translateServerError(profitQuery.error, t, t('reports:margin.error'))}
                    role="alert"
                  />
                ) : (profitQuery.data?.byPaymentMethod.length ?? 0) === 0 ? (
                  <EmptyState
                    icon={TrendingUp}
                    title={t('margin.byPaymentMethod.emptyTitle')}
                    description={t('margin.byPaymentMethod.emptyState')}
                  />
                ) : (
                  <PaymentMethodProfitTable
                    rows={profitQuery.data!.byPaymentMethod}
                    channels={profitQuery.data!.byPaymentChannel}
                    summary={profitQuery.data!.summary}
                    formatMoney={amount => formatReportMoney(amount, report.currencyCode)}
                  />
                )}
              </section>
            )}

            {report.transferConfirmations && (
              <Suspense fallback={null}>
                <DayCloseTransferPanel
                  confirmations={report.transferConfirmations}
                  currencyCode={report.currencyCode}
                />
              </Suspense>
            )}

            <section className={SECTION_CLASS} data-testid="day-close-cash-section">
              <SectionTitle icon={Scale} title={t('dayClose.sections.cash')} />
              <div className="grid gap-3 sm:grid-cols-2">
                <Metric
                  label={t('dayClose.metrics.expectedCash')}
                  value={formatReportMoney(report.cash.expected, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.countedCash')}
                  value={formatReportMoney(report.cash.counted, report.currencyCode)}
                />
                <Metric
                  label={t('dayClose.metrics.balancedSessions')}
                  value={`${report.cash.balancedSessions}/${report.cash.closedSessions}`}
                />
                <Metric
                  label={t('dayClose.metrics.openSessions')}
                  value={String(report.cash.openSessions)}
                />
              </div>
              {report.cash.cashierNotes && report.cash.cashierNotes.length > 0 && (
                <div className="mt-4 space-y-2.5" data-testid="day-close-cashier-notes">
                  <p className="text-xs font-semibold uppercase tracking-wide text-secondary-500">
                    {t('dayClose.cashierNotes.title')}
                  </p>
                  <ul className="space-y-2">
                    {report.cash.cashierNotes.map(item => (
                      <li
                        key={item.sessionId}
                        className="rounded-xl border border-secondary-200 bg-secondary-50/70 p-3 text-sm"
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-secondary-600">
                          <span className="font-semibold text-secondary-900">
                            {item.registerName} ·{' '}
                            {item.cashierName ?? t('dayClose.cashierNotes.unknownCashier')}
                          </span>
                          <span className="font-mono tabular-nums">
                            {formatReportMoney(item.overShort, report.currencyCode)} ·{' '}
                            {cashierNoteTimeFormatter.format(new Date(item.recordedAt))}
                          </span>
                        </div>
                        <p className="mt-1 whitespace-pre-wrap text-secondary-900">{item.note}</p>
                        {item.differenceReason && (
                          <p className="mt-1.5 text-xs text-secondary-600">
                            {t('dayClose.cashierNotes.verdict', {
                              reason: t(`dayClose.cashierNotes.reasons.${item.differenceReason}`, {
                                defaultValue: item.differenceReason,
                              }),
                            })}
                            {item.differenceNote ? ` — ${item.differenceNote}` : ''}
                          </p>
                        )}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </section>

            {report.fiscal.total > 0 && (
              <section className={SECTION_CLASS} data-testid="day-close-fiscal-section">
                <SectionTitle icon={FileCheck2} title={t('dayClose.sections.fiscal')} />
                <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
                  {(
                    [
                      'accepted',
                      'pending',
                      'sent',
                      'rejected',
                      'contingency',
                      'voided',
                      'notified_correction',
                      'partial_send',
                    ] as const
                  ).map(status => (
                    <Metric
                      key={status}
                      label={t(`dayClose.fiscalStatuses.${status}`)}
                      value={String(report.fiscal.byStatus[status])}
                    />
                  ))}
                </div>
              </section>
            )}

            <section className={SECTION_CLASS} data-testid="day-close-adjustments-section">
              <SectionTitle icon={RotateCcw} title={t('dayClose.sections.adjustments')} />
              <div className="grid gap-3 sm:grid-cols-2">
                <Metric
                  label={t('dayClose.metrics.voids')}
                  value={formatReportMoney(report.adjustments.voids.amount, report.currencyCode)}
                  detail={t('dayClose.metrics.events', {
                    count: report.adjustments.voids.count,
                  })}
                />
                <Metric
                  label={t('dayClose.metrics.refunds')}
                  value={formatReportMoney(report.adjustments.refunds.amount, report.currencyCode)}
                  detail={t('dayClose.metrics.events', {
                    count: report.adjustments.refunds.count,
                  })}
                />
              </div>
            </section>

            {(anomalyModuleActive || report.anomalies.total > 0) && (
              <section className={SECTION_CLASS} data-testid="day-close-anomalies-section">
                <SectionTitle icon={Bot} title={t('dayClose.sections.anomalies')} />
                <div className="grid gap-3 sm:grid-cols-3">
                  <Metric
                    label={t('dayClose.anomalies.total')}
                    value={String(report.anomalies.total)}
                  />
                  <Metric
                    label={t('dayClose.anomalies.high')}
                    value={String(report.anomalies.high)}
                  />
                  <Metric
                    label={t('dayClose.anomalies.medium')}
                    value={String(report.anomalies.medium)}
                  />
                </div>
                <div className="grid gap-2 sm:grid-cols-2">
                  {(
                    Object.entries(report.anomalies.byKind) as Array<
                      [keyof typeof report.anomalies.byKind, number]
                    >
                  ).map(([kind, count]) => (
                    <div
                      key={kind}
                      className="flex items-center justify-between rounded-xl border border-secondary-200 px-3 py-2 text-xs"
                    >
                      <span className="text-secondary-600">
                        {t(`dayClose.anomalyKinds.${kind}`)}
                      </span>
                      <span className="font-mono font-semibold tabular-nums text-secondary-950">
                        {count}
                      </span>
                    </div>
                  ))}
                </div>
              </section>
            )}
          </div>

          <details className={SECTION_CLASS} data-testid="day-close-capabilities-section">
            <summary className="flex cursor-pointer items-center gap-2 text-base font-semibold text-secondary-950">
              <AlertTriangle className="h-4 w-4 text-primary-600" aria-hidden="true" />
              {t('dayClose.sections.coverage')}
            </summary>
            <p className="text-sm text-secondary-500">{t('dayClose.coverage.description')}</p>
            <div className="grid gap-3 sm:grid-cols-2">
              {(['commissions_not_tracked', 'waste_not_tracked'] as ReadinessCode[]).map(code => (
                <div
                  key={code}
                  className="rounded-2xl border border-dashed border-secondary-300 bg-secondary-50 p-4"
                >
                  <p className="font-medium text-secondary-900">
                    {t(`dayClose.coverage.${code}.title`)}
                  </p>
                  <p className="mt-1 text-xs leading-5 text-secondary-500">
                    {t(`dayClose.coverage.${code}.description`)}
                  </p>
                </div>
              ))}
            </div>
          </details>
        </>
      )}
    </div>
  );
}
