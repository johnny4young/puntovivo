import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';

const INTEGER_PATTERN = /^\d+$/;

function inclusiveLastDate(exclusiveIsoDate: string): string {
  const parts = exclusiveIsoDate.split('-').map(Number);
  if (parts.length !== 3 || parts.some(n => !Number.isInteger(n))) return exclusiveIsoDate;
  const date = new Date(Date.UTC(parts[0]!, parts[1]! - 1, parts[2]! - 1));
  return date.toISOString().slice(0, 10);
}

/** Admin annual SMMLV / transport-assistance confirmation card for provisional Colombia years. */
export function PayrollAnnualPolicyCard() {
  const { t, i18n } = useTranslation(['payroll', 'errors', 'workforceErrors']);
  const utils = trpc.useUtils();
  const statusQuery = trpc.workforce.payroll.policy.status.useQuery(undefined, {
    gcTime: 0,
    staleTime: 0,
  });
  const saveOverride = useCriticalMutation('workforce.payroll.policy.setAnnualOverride', {
    onSuccess: async () => {
      await utils.workforce.payroll.invalidate();
      void utils.auditLogs.invalidate();
      setEditing(false);
      setError(null);
    },
    onError: failure => {
      setError(translateServerError(failure, t, t('policy.saveError')));
    },
  });

  const data = statusQuery.data;
  const provisionalPolicy =
    data?.policies.find(p => p.legalStatus === 'provisional_pending_annual_decree') ?? null;
  const targetYear = provisionalPolicy ? Number(provisionalPolicy.effectiveFrom.slice(0, 4)) : null;
  const override = targetYear !== null ? (data?.overrides[String(targetYear)] ?? null) : null;

  const [editing, setEditing] = useState(false);
  const [smmlv, setSmmlv] = useState('');
  const [transport, setTransport] = useState('');
  const [note, setNote] = useState('');
  const [error, setError] = useState<string | null>(null);

  if (statusQuery.isError) {
    return (
      <div
        role="alert"
        className="rounded-xl border border-danger-200 bg-danger-50 p-4 text-sm text-danger-800"
        data-testid="payroll-annual-policy-error"
      >
        {translateServerError(statusQuery.error, t, t('policy.loadError'))}
      </div>
    );
  }

  if (!data || !provisionalPolicy || targetYear === null) return null;

  const currentWage = override?.minimumMonthlyWage ?? provisionalPolicy.minimumMonthlyWage ?? 0;
  const currentTransport =
    override?.transportAssistance ?? provisionalPolicy.transportAssistance ?? 0;
  const locale = (i18n.resolvedLanguage ?? i18n.language ?? 'es').startsWith('es')
    ? 'es-CO'
    : 'en-US';
  const coveredThrough = inclusiveLastDate(data.horizon.lastEffectiveUntil);

  function openEditor() {
    setSmmlv(String(currentWage));
    setTransport(String(currentTransport));
    setNote('');
    setError(null);
    setEditing(true);
  }

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    if (targetYear === null || saveOverride.isPending) return;
    const rawWage = smmlv.trim();
    const rawTransport = transport.trim();
    if (!INTEGER_PATTERN.test(rawWage)) {
      setError(t('policy.invalidWage'));
      return;
    }
    if (!INTEGER_PATTERN.test(rawTransport)) {
      setError(t('policy.invalidTransport'));
      return;
    }
    const wageValue = Number(rawWage);
    const transportValue = Number(rawTransport);
    if (wageValue < 1_000_000 || wageValue > 10_000_000) {
      setError(t('policy.invalidWage'));
      return;
    }
    if (transportValue < 0 || transportValue > 5_000_000) {
      setError(t('policy.invalidTransport'));
      return;
    }
    if (note.trim().length < 5) {
      setError(t('policy.invalidNote'));
      return;
    }
    try {
      await saveOverride.mutateAsync({
        year: targetYear,
        minimumMonthlyWage: wageValue,
        transportAssistance: transportValue,
        note: note.trim(),
      });
    } catch {
      // Displayed via mutation onError handler.
    }
  }

  return (
    <div
      className={`rounded-xl border p-4 ${
        override ? 'border-line bg-surface-1' : 'border-warning-200 bg-warning-50 text-warning-900'
      }`}
      data-testid="payroll-annual-policy-card"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="space-y-1">
          <p className="text-sm font-semibold">
            {t(override ? 'policy.confirmedTitle' : 'policy.provisionalTitle', {
              year: targetYear,
            })}
          </p>
          <p className="text-sm">
            {t('policy.valuesSummary', {
              wage: currentWage.toLocaleString(locale),
              transport: currentTransport.toLocaleString(locale),
              until: coveredThrough,
            })}
          </p>
          {override?.note && <p className="text-xs text-secondary-600">{override.note}</p>}
        </div>
        {!editing && (
          <Button variant="outline" onClick={openEditor}>
            {t(override ? 'policy.actions.edit' : 'policy.actions.confirm')}
          </Button>
        )}
      </div>

      {editing && (
        <form
          className="mt-4 grid gap-3 sm:grid-cols-3"
          noValidate
          onSubmit={e => void handleSubmit(e)}
        >
          <label className="block">
            <span className="label">{t('policy.fields.minimumMonthlyWage')}</span>
            <input
              type="text"
              inputMode="numeric"
              className="input mt-1 w-full"
              value={smmlv}
              disabled={saveOverride.isPending}
              onChange={e => setSmmlv(e.target.value)}
            />
          </label>
          <label className="block">
            <span className="label">{t('policy.fields.transportAssistance')}</span>
            <input
              type="text"
              inputMode="numeric"
              className="input mt-1 w-full"
              value={transport}
              disabled={saveOverride.isPending}
              onChange={e => setTransport(e.target.value)}
            />
          </label>
          <label className="block">
            <span className="label">{t('policy.fields.note')}</span>
            <input
              type="text"
              maxLength={300}
              className="input mt-1 w-full"
              value={note}
              disabled={saveOverride.isPending}
              onChange={e => setNote(e.target.value)}
            />
          </label>
          {error && (
            <p role="alert" className="text-sm text-danger-700 sm:col-span-3">
              {error}
            </p>
          )}
          <div className="flex gap-2 sm:col-span-3">
            <Button type="submit" disabled={saveOverride.isPending}>
              {t(saveOverride.isPending ? 'actions.saving' : 'actions.save')}
            </Button>
            <Button
              type="button"
              variant="outline"
              disabled={saveOverride.isPending}
              onClick={() => setEditing(false)}
            >
              {t('actions.cancel')}
            </Button>
          </div>
        </form>
      )}
    </div>
  );
}
