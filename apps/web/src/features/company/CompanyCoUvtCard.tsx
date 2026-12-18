/**
 * Colombia (DIAN) annual UVT schedule card under Company -> Fiscal.
 * Displays built-in annual UVT values and lets an administrator confirm the
 * final value for provisional years (such as 2027) once DIAN publishes the
 * definitive resolution, without waiting for an application release.
 */
import { useState, type FormEvent } from 'react';
import { CalendarDays, CheckCircle2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useToast } from '@/components/feedback/ToastProvider';
import { SimpleFormField } from '@/components/form-controls/FormField';
import { Badge, Button } from '@/components/ui';
import type { BadgeVariant } from '@/components/ui/Badge';
import { onErrorToast } from '@/lib/mutationHelpers';
import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';
import { trpc } from '@/lib/trpc';

type RouterOutputs = inferRouterOutputs<AppRouter>;
type UvtEntry = RouterOutputs['fiscalSettings']['getCoUvtSchedule']['schedule'][number];

const STATUS_VARIANT: Record<UvtEntry['status'], BadgeVariant> = {
  official: 'success',
  tenant_confirmed: 'info',
  provisional_pending_resolution: 'warning',
};

const CO_UVT_MIN_COP = 20_000;
const CO_UVT_MAX_COP = 500_000;

function formatCop(value: number, language: string): string {
  const locale = language.startsWith('en') ? 'en-US' : 'es-CO';
  return `$ ${new Intl.NumberFormat(locale, { maximumFractionDigits: 0 }).format(value)}`;
}

function formatVariation(value: number | null, language: string): string {
  if (value === null) return '—';
  const locale = language.startsWith('en') ? 'en-US' : 'es-CO';
  return `+${new Intl.NumberFormat(locale, {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(value)} %`;
}

export function CompanyCoUvtCard() {
  const { t, i18n } = useTranslation(['fiscal', 'errors', 'common']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const scheduleQuery = trpc.fiscalSettings.getCoUvtSchedule.useQuery();

  const [editingYear, setEditingYear] = useState<number | null>(null);
  const [valueInput, setValueInput] = useState('');
  const [resolutionInput, setResolutionInput] = useState('');
  const [formError, setFormError] = useState<string | null>(null);

  const overrideMutation = trpc.fiscalSettings.setCoUvtOverride.useMutation({
    onSuccess: async () => {
      toast.success({ title: t('fiscal:uvt.toast.saved') });
      setEditingYear(null);
      setFormError(null);
      await utils.fiscalSettings.getCoUvtSchedule.invalidate();
    },
    onError: onErrorToast(toast, t, { titleKey: 'fiscal:uvt.toast.saveError' }),
  });

  if (scheduleQuery.isSuccess && scheduleQuery.data.countryCode !== 'CO') {
    return null;
  }

  const schedule = scheduleQuery.data?.schedule ?? [];
  const editingEntry =
    editingYear !== null ? (schedule.find(item => item.year === editingYear) ?? null) : null;

  const openEditor = (entry: UvtEntry) => {
    setEditingYear(entry.year);
    setValueInput(String(entry.valueCop));
    setResolutionInput(entry.override?.resolutionNote ?? '');
    setFormError(null);
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!editingEntry) return;

    const trimmedValue = valueInput.trim();
    if (!/^\d+$/.test(trimmedValue)) {
      setFormError(t('fiscal:uvt.validation.integerRequired'));
      return;
    }
    const parsedValue = Number(trimmedValue);
    if (parsedValue < CO_UVT_MIN_COP || parsedValue > CO_UVT_MAX_COP) {
      setFormError(
        t('fiscal:uvt.validation.outOfRange', {
          min: formatCop(CO_UVT_MIN_COP, i18n.language),
          max: formatCop(CO_UVT_MAX_COP, i18n.language),
        })
      );
      return;
    }

    const trimmedNote = resolutionInput.trim();
    if (trimmedNote.length < 5) {
      setFormError(t('fiscal:uvt.validation.resolutionRequired'));
      return;
    }

    setFormError(null);
    overrideMutation.mutate({
      year: editingEntry.year,
      valueCop: parsedValue,
      resolutionNote: trimmedNote,
    });
  };

  return (
    <section className="card space-y-5 p-6" data-testid="fiscal-co-uvt">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <span className="glyph-tile glyph-tile-primary h-11 w-11">
            <CalendarDays className="h-5 w-5" aria-hidden="true" />
          </span>
          <div>
            <div className="pv-kicker">{t('fiscal:uvt.kicker')}</div>
            <h2 className="pv-title text-lg">{t('fiscal:uvt.title')}</h2>
          </div>
        </div>
      </div>

      {schedule.length > 0 && (
        <div className="overflow-x-auto rounded-lg border border-line">
          <table className="min-w-full text-left text-sm">
            <caption className="sr-only">{t('fiscal:uvt.table.caption')}</caption>
            <thead className="bg-surface-2 text-xs uppercase tracking-wide text-secondary-500">
              <tr>
                <th className="px-3 py-2 font-semibold" scope="col">
                  {t('fiscal:uvt.table.year')}
                </th>
                <th className="px-3 py-2 font-semibold" scope="col">
                  {t('fiscal:uvt.table.value')}
                </th>
                <th className="px-3 py-2 font-semibold" scope="col">
                  {t('fiscal:uvt.table.variation')}
                </th>
                <th className="px-3 py-2 font-semibold" scope="col">
                  {t('fiscal:uvt.table.reference')}
                </th>
                <th className="px-3 py-2 font-semibold" scope="col">
                  {t('fiscal:uvt.table.status')}
                </th>
                <th className="px-3 py-2 font-semibold" scope="col">
                  <span className="sr-only">{t('fiscal:uvt.table.actions')}</span>
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {schedule.map(entry => (
                <tr key={entry.year} data-testid={`uvt-row-${entry.year}`}>
                  <td className="whitespace-nowrap px-3 py-2.5 font-semibold text-secondary-950 tabular-nums">
                    {entry.year}
                  </td>
                  <td className="whitespace-nowrap px-3 py-2.5 font-medium text-secondary-900 tabular-nums">
                    {formatCop(entry.valueCop, i18n.language)}
                  </td>
                  <td className="whitespace-nowrap px-3 py-2.5 text-secondary-600 tabular-nums">
                    {formatVariation(entry.variationPercent, i18n.language)}
                  </td>
                  <td className="px-3 py-2.5 text-secondary-700">{entry.resolutionRef}</td>
                  <td className="whitespace-nowrap px-3 py-2.5">
                    <Badge variant={STATUS_VARIANT[entry.status]}>
                      {t(`fiscal:uvt.status.${entry.status}`)}
                    </Badge>
                  </td>
                  <td className="whitespace-nowrap px-3 py-2.5 text-right">
                    {entry.canOverride && (
                      <Button
                        type="button"
                        variant="outline"
                        size="compact"
                        onClick={() => openEditor(entry)}
                        data-testid={`uvt-edit-${entry.year}`}
                      >
                        {entry.status === 'tenant_confirmed'
                          ? t('fiscal:uvt.actions.update')
                          : t('fiscal:uvt.actions.confirm')}
                      </Button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {editingEntry && (
        <form
          onSubmit={handleSubmit}
          className="space-y-4 rounded-lg border border-line bg-surface-subtle p-4"
          data-testid="uvt-override-form"
          noValidate
        >
          <div className="flex items-center gap-2 text-sm font-semibold text-secondary-950">
            <CheckCircle2 className="h-4 w-4 text-primary-600" aria-hidden="true" />
            <span>{t('fiscal:uvt.form.heading', { year: editingEntry.year })}</span>
          </div>

          <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
            <SimpleFormField label={t('fiscal:uvt.form.valueLabel')} htmlFor="fiscal-co-uvt-value">
              <input
                id="fiscal-co-uvt-value"
                type="text"
                inputMode="numeric"
                value={valueInput}
                onChange={event => setValueInput(event.target.value)}
                placeholder={t('fiscal:uvt.form.valuePlaceholder')}
                className="pv-input tabular-nums"
              />
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:uvt.form.resolutionLabel')}
              htmlFor="fiscal-co-uvt-resolution"
            >
              <input
                id="fiscal-co-uvt-resolution"
                type="text"
                value={resolutionInput}
                onChange={event => setResolutionInput(event.target.value)}
                placeholder={t('fiscal:uvt.form.resolutionPlaceholder')}
                className="pv-input"
                maxLength={300}
              />
            </SimpleFormField>
          </div>

          {formError && (
            <p className="text-xs font-medium text-danger-600" role="alert">
              {formError}
            </p>
          )}

          <div className="flex justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              size="compact"
              onClick={() => {
                setEditingYear(null);
                setFormError(null);
              }}
            >
              {t('common:actions.cancel')}
            </Button>
            <Button
              type="submit"
              variant="primary"
              size="compact"
              disabled={overrideMutation.isPending}
              data-testid="uvt-override-submit"
            >
              {overrideMutation.isPending
                ? t('fiscal:uvt.actions.saving')
                : t('fiscal:uvt.actions.save')}
            </Button>
          </div>
        </form>
      )}
    </section>
  );
}
