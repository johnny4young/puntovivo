import { useTranslation } from 'react-i18next';
import { formatPayrollDuration } from './attendanceFormat';

export interface PayrollHoursClassification {
  regularSeconds: number;
  overtimeSeconds: number;
  dayOvertimeSeconds: number;
  nightOvertimeSeconds: number;
  ordinaryNightSeconds: number;
  sundaySeconds: number;
  holidaySeconds: number;
}

export function PayrollHoursBreakdown({
  classification,
  className = '',
}: {
  classification: PayrollHoursClassification | null | undefined;
  className?: string;
}) {
  const { t } = useTranslation('payroll');
  if (!classification || classification.regularSeconds + classification.overtimeSeconds <= 0) {
    return null;
  }

  const overtimeDetails = [
    classification.dayOvertimeSeconds > 0
      ? t('runs.recalculate.hoursDayOvertime', {
          hours: formatPayrollDuration(classification.dayOvertimeSeconds),
        })
      : null,
    classification.nightOvertimeSeconds > 0
      ? t('runs.recalculate.hoursNightOvertime', {
          hours: formatPayrollDuration(classification.nightOvertimeSeconds),
        })
      : null,
  ].filter(Boolean);

  const subsets = [
    classification.ordinaryNightSeconds > 0
      ? t('runs.recalculate.hoursOrdinaryNight', {
          hours: formatPayrollDuration(classification.ordinaryNightSeconds),
        })
      : null,
    classification.sundaySeconds > 0
      ? t('runs.recalculate.hoursSunday', {
          hours: formatPayrollDuration(classification.sundaySeconds),
        })
      : null,
    classification.holidaySeconds > 0
      ? t('runs.recalculate.hoursHoliday', {
          hours: formatPayrollDuration(classification.holidaySeconds),
        })
      : null,
  ].filter(Boolean);

  return (
    <div
      className={`rounded-lg border border-line bg-surface-2 p-3 text-xs text-ink ${className}`.trim()}
    >
      <p className="font-medium">
        {t('runs.recalculate.hoursSummary', {
          regular: formatPayrollDuration(classification.regularSeconds),
        })}
        {classification.overtimeSeconds > 0 && (
          <>
            {' · '}
            {t('runs.recalculate.hoursOvertime', {
              total: formatPayrollDuration(classification.overtimeSeconds),
            })}
            {overtimeDetails.length > 0 && ` (${overtimeDetails.join(', ')})`}
          </>
        )}
      </p>
      {subsets.length > 0 && (
        <p className="mt-1 opacity-90">
          {t('runs.recalculate.hoursSubsets', { items: subsets.join(' · ') })}
        </p>
      )}
    </div>
  );
}
