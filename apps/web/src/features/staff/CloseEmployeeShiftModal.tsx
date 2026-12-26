import { useForm } from 'react-hook-form';
import { AlertTriangle, Clock } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Modal, ModalButton } from '@/components/form-controls/Modal';
import { StatusStrip } from '@/components/ui';
import { formatAttendanceDateTime, formatAttendanceTime } from './attendanceFormat';
import { wallFieldsAt } from './scheduleDate';

const MAX_SHIFT_DURATION_MS = 24 * 60 * 60_000;
const DEFAULT_FORGOTTEN_SHIFT_MS = 8 * 60 * 60_000;

export interface CloseEmployeeShiftFormValues {
  endDate: string;
  endTime: string;
  reason: string;
}

export interface CloseEmployeeShiftModalProps {
  isOpen: boolean;
  isSaving: boolean;
  employeeName: string;
  siteName: string;
  clockedInAt: string;
  hasOpenBreak: boolean;
  openBreakStartedAt: string | null;
  hasOpenCashSession?: boolean | undefined;
  earliestLegalCloseAt?: string | null | undefined;
  timeZone: string;
  error: string | null;
  onClose: () => void;
  onSubmit: (values: CloseEmployeeShiftFormValues) => void;
}

function resolveDefaultCloseInstant(
  clockedInAt: string,
  earliestLegalCloseAt: string | null | undefined
): { targetMs: number; isOverlongEscape: boolean } {
  const clockedInMs = Date.parse(clockedInAt);
  const nowMs = Date.now();
  const parsedEarliest = earliestLegalCloseAt ? Date.parse(earliestLegalCloseAt) : Number.NaN;
  const earliestMs = Number.isFinite(parsedEarliest) ? parsedEarliest : clockedInMs + 1;
  const maxStandardMs = clockedInMs + MAX_SHIFT_DURATION_MS;
  const isOverlongEscape = earliestMs > maxStandardMs;

  if (isOverlongEscape) {
    return { targetMs: Math.min(earliestMs, nowMs), isOverlongEscape: true };
  }
  if (nowMs - clockedInMs <= MAX_SHIFT_DURATION_MS) {
    return { targetMs: Math.max(nowMs, Math.min(earliestMs, nowMs)), isOverlongEscape: false };
  }
  const upperBoundMs = Math.min(nowMs, Math.max(maxStandardMs, earliestMs));
  const preferredMs = clockedInMs + DEFAULT_FORGOTTEN_SHIFT_MS;
  const clampedMs = Math.min(Math.max(preferredMs, earliestMs), upperBoundMs);
  return { targetMs: clampedMs, isOverlongEscape: false };
}

/** Shared modal for manager/admin administrative closing of another employee's open shift. */
export function CloseEmployeeShiftModal({
  isOpen,
  isSaving,
  employeeName,
  siteName,
  clockedInAt,
  hasOpenBreak,
  openBreakStartedAt,
  hasOpenCashSession = false,
  earliestLegalCloseAt,
  timeZone,
  error,
  onClose,
  onSubmit,
}: CloseEmployeeShiftModalProps) {
  const { t, i18n } = useTranslation('schedule');
  const activeLocale = i18n.resolvedLanguage ?? i18n.language;
  const { targetMs, isOverlongEscape } = resolveDefaultCloseInstant(
    clockedInAt,
    earliestLegalCloseAt
  );
  const initialEnd = wallFieldsAt(new Date(targetMs).toISOString(), timeZone);
  const form = useForm<CloseEmployeeShiftFormValues>({
    defaultValues: {
      endDate: initialEnd.date,
      endTime: initialEnd.time,
      reason: '',
    },
  });
  const required = t('attendance.adminClose.required');

  const handleFormSubmit = form.handleSubmit(values => {
    if (hasOpenCashSession) return;
    onSubmit({
      endDate: values.endDate,
      endTime: values.endTime,
      reason: values.reason.trim(),
    });
  });

  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={t('attendance.adminClose.title', { employee: employeeName })}
      size="md"
      closeOnBackdrop={!isSaving}
      closeOnEsc={!isSaving}
      showCloseButton={!isSaving}
      footer={
        <>
          <ModalButton onClick={onClose} disabled={isSaving}>
            {t('attendance.adminClose.cancel')}
          </ModalButton>
          <ModalButton
            variant="primary"
            onClick={() => void handleFormSubmit()}
            disabled={isSaving || hasOpenCashSession}
          >
            {t(isSaving ? 'attendance.adminClose.saving' : 'attendance.adminClose.submit')}
          </ModalButton>
        </>
      }
    >
      <form className="space-y-4" onSubmit={event => void handleFormSubmit(event)}>
        <div className="rounded-xl border border-secondary-200 bg-surface-2 px-3.5 py-2.5 text-xs text-secondary-700">
          {t('attendance.adminClose.shiftContext', {
            site: siteName,
            clockedIn: formatAttendanceDateTime(clockedInAt, timeZone, activeLocale),
          })}
        </div>

        {hasOpenCashSession && (
          <StatusStrip
            tone="danger"
            icon={AlertTriangle}
            title={t('attendance.adminClose.openCashSessionNotice')}
            role="alert"
            data-testid="close-shift-cash-session-blocked"
          />
        )}

        {hasOpenBreak && openBreakStartedAt && (
          <StatusStrip
            tone="warning"
            icon={Clock}
            title={t('attendance.adminClose.openBreakNotice', {
              startedAt: formatAttendanceTime(openBreakStartedAt, timeZone, activeLocale),
            })}
            role="status"
          />
        )}

        {isOverlongEscape && (
          <StatusStrip
            tone="warning"
            icon={AlertTriangle}
            title={t('attendance.adminClose.overlongEscapeNotice')}
            role="status"
          />
        )}

        <div className="grid gap-4 sm:grid-cols-2">
          <label className="block">
            <span className="label">{t('attendance.adminClose.endDate')}</span>
            <input
              type="date"
              className="input mt-1"
              disabled={isSaving || hasOpenCashSession}
              {...form.register('endDate', { required })}
            />
            {form.formState.errors.endDate && (
              <p className="mt-1 text-xs text-danger-700">
                {form.formState.errors.endDate.message}
              </p>
            )}
          </label>
          <label className="block">
            <span className="label">{t('attendance.adminClose.endTime')}</span>
            <input
              type="time"
              className="input mt-1"
              disabled={isSaving || hasOpenCashSession}
              {...form.register('endTime', { required })}
            />
            {form.formState.errors.endTime && (
              <p className="mt-1 text-xs text-danger-700">
                {form.formState.errors.endTime.message}
              </p>
            )}
          </label>
        </div>

        <label className="block">
          <span className="label">{t('attendance.adminClose.reason')}</span>
          <textarea
            className="input mt-1 min-h-24 resize-y"
            maxLength={500}
            disabled={isSaving || hasOpenCashSession}
            placeholder={t('attendance.adminClose.reasonPlaceholder')}
            {...form.register('reason', {
              required,
              validate: value =>
                value.trim().length >= 10 || t('attendance.adminClose.reasonMinimum'),
            })}
          />
          {form.formState.errors.reason && (
            <p className="mt-1 text-xs text-danger-700">{form.formState.errors.reason.message}</p>
          )}
        </label>

        {error && (
          <p role="alert" className="text-sm text-danger-700">
            {error}
          </p>
        )}
      </form>
    </Modal>
  );
}
