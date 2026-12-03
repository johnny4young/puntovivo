import { useMemo } from 'react';
import { Landmark } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { EmptyState } from '@/components/feedback/EmptyState';
import { deriveDayCloseTransferSection } from './dayCloseTransferSection';
import type { DayCloseTransferConfirmations } from './dayCloseTransferSection';
import { formatReportMoney, SECTION_CLASS } from './dayCloseReportFormat';
import { Metric, SectionTitle } from './DayCloseReportParts';

// Lazy-loaded so the transfer split stays out of the day-close page chunk.
// It only ever explains payments; it never feeds cash or revenue figures.
export function DayCloseTransferPanel({
  confirmations,
  currencyCode,
}: {
  confirmations: DayCloseTransferConfirmations;
  currencyCode: string;
}) {
  const { t } = useTranslation(['reports']);
  const transferSection = useMemo(
    () => deriveDayCloseTransferSection(confirmations),
    [confirmations]
  );
  if (!transferSection) return null;
  return (
    <section className={SECTION_CLASS} data-testid="day-close-transfer-confirmation-section">
      <SectionTitle icon={Landmark} title={t('dayClose.transferConfirmations.title')} />
      <p className="text-xs leading-5 text-secondary-500">
        {t('dayClose.transferConfirmations.description')}
      </p>
      {!transferSection.hasTransfers ? (
        <EmptyState
          icon={Landmark}
          title={t('dayClose.transferConfirmations.emptyTitle')}
          description={t('dayClose.transferConfirmations.emptyDescription')}
        />
      ) : (
        <>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
            {transferSection.figures.map(figure => (
              <Metric
                key={figure.key}
                testId={`day-close-transfer-figure-${figure.key}`}
                label={t(`dayClose.transferConfirmations.${figure.key}`)}
                value={formatReportMoney(figure.amount, currencyCode)}
              />
            ))}
          </div>
          {transferSection.notApplied && (
            <div
              className="space-y-3 rounded-2xl border border-warning-200 bg-warning-50/60 p-4"
              data-testid="day-close-transfer-not-applied"
            >
              <div>
                <p className="text-sm font-semibold text-secondary-950">
                  {t('dayClose.transferConfirmations.notApplied.title')}
                </p>
                <p className="mt-1 text-xs leading-5 text-secondary-600">
                  {t('dayClose.transferConfirmations.notApplied.description')}
                </p>
              </div>
              <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
                <Metric
                  testId="day-close-transfer-not-applied-amount"
                  label={t('dayClose.transferConfirmations.notApplied.amount')}
                  value={formatReportMoney(transferSection.notApplied.amount, currencyCode)}
                  detail={t('dayClose.transferConfirmations.notApplied.count', {
                    count: transferSection.notApplied.count,
                  })}
                />
                {transferSection.notApplied.byReason.map(bucket => (
                  <Metric
                    key={bucket.reason}
                    testId={`day-close-transfer-not-applied-reason-${bucket.reason}`}
                    label={t(`dayClose.transferConfirmations.notApplied.reasons.${bucket.reason}`)}
                    value={formatReportMoney(bucket.amount, currencyCode)}
                    detail={t('dayClose.transferConfirmations.notApplied.count', {
                      count: bucket.count,
                    })}
                  />
                ))}
              </div>
            </div>
          )}
          {transferSection.destinations.length > 0 && (
            <div className="overflow-x-auto" data-testid="day-close-transfer-destinations">
              <table className="pv-table [&_td:first-child]:min-w-0 [&_td]:px-2 [&_th:first-child]:min-w-0 [&_th]:px-2 sm:[&_td]:px-3 sm:[&_th]:px-3">
                <thead>
                  <tr>
                    <th>{t('dayClose.transferConfirmations.destination')}</th>
                    <th className="num">{t('dayClose.transferConfirmations.transfers')}</th>
                    <th className="num">{t('dayClose.transferConfirmations.confirmed')}</th>
                    <th className="num">{t('dayClose.transferConfirmations.pending')}</th>
                    <th>{t('dayClose.transferConfirmations.references')}</th>
                  </tr>
                </thead>
                <tbody>
                  {transferSection.destinations.map(destination => (
                    <tr
                      key={destination.key}
                      data-testid={`day-close-transfer-destination-${destination.key}`}
                    >
                      <td className="pname">
                        {destination.label?.trim()
                          ? destination.label
                          : t('dayClose.transferConfirmations.unknownDestination')}
                      </td>
                      <td className="num">
                        {t('dayClose.transferConfirmations.count', {
                          count: destination.count,
                        })}
                      </td>
                      <td className="num">
                        {formatReportMoney(destination.confirmed, currencyCode)}
                      </td>
                      <td className="num">
                        {formatReportMoney(destination.pending, currencyCode)}
                      </td>
                      <td className="text-xs text-secondary-500">
                        {destination.references.length > 0
                          ? destination.references.join(' · ')
                          : '—'}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}
    </section>
  );
}
