/**
 * Admin card for the Colombia (DIAN) fiscal config.
 *
 * Lives in the `Fiscal` tab of `CompanyPage`, replacing the old
 * "coming soon" placeholder. Reads `fiscalSettings.getByCountry({CO})`,
 * writes via `fiscalSettings.updateCo`, and shows a PRESENCE readiness
 * badge for the issuer data emission needs (NIT and DIAN software).
 *
 * DIAN is OPTIONAL: a merchant can keep selling without it. This card
 * captures the issuer config so they are "ready to activate" whenever
 * they choose. Real signing + provider transmission stay mock — this
 * card only captures + probes presence. The software PIN is write-only:
 * the server reports `softwarePinConfigured`, never the PIN itself.
 *
 * Mirrors the structure of `CompanyMxFiscalCard` (uncontrolled FormData
 * + tRPC + readiness badge + EmptyState/reveal). When the tenant is not
 * Colombia the card renders nothing (CompanyPage already dispatches by
 * country; the guard is defensive).
 */
import { useMemo, useState } from 'react';
import { AlertCircle, CheckCircle2, FileSignature } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { EmptyState } from '@/components/feedback/EmptyState';
import { FiscalMaturityBadge } from '@/components/fiscal/FiscalMaturityBadge';
import { SimpleFormField } from '@/components/form-controls/FormField';
import { Badge, Button } from '@/components/ui';
import { useToast } from '@/components/feedback/ToastProvider';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import { nitHint } from './coNit';
function getFormString(formData: FormData, key: string): string {
  const value = formData.get(key);
  return typeof value === 'string' ? value : '';
}

/** A-33 — controlled NIT input remounted when the persisted seed changes. */
function CoNitField({ seed }: { seed: string }) {
  const { t } = useTranslation(['fiscal']);
  const [nitValue, setNitValue] = useState(seed);
  const hint = nitHint(nitValue);
  return (
    <SimpleFormField
      label={t('fiscal:settings.co.fields.nit')}
      htmlFor="fiscal-co-nit"
      helperText={t('fiscal:settings.co.fields.nitHelp')}
    >
      <input
        id="fiscal-co-nit"
        name="nit"
        type="text"
        value={nitValue}
        onChange={event => setNitValue(event.target.value)}
        placeholder={t('fiscal:settings.co.fields.nitPlaceholder')}
        className="pv-input"
        maxLength={20}
      />
      {/* A-33 — live DV hint. `suggest` shows the correct check
          digit for a bare NIT; `mismatch` warns before the admin
          saves and blocks a DIAN rejection at emission time. */}
      {hint.kind === 'suggest' && (
        <p className="mt-1 text-[12px] text-secondary-600" data-testid="co-nit-hint-suggest">
          {t('fiscal:settings.co.fields.nitDvSuggest', {
            nit: hint.nit,
            dv: hint.dv,
          })}
        </p>
      )}
      {hint.kind === 'match' && (
        <p className="mt-1 text-[12px] text-success-700" data-testid="co-nit-hint-match">
          {t('fiscal:settings.co.fields.nitDvMatch')}
        </p>
      )}
      {hint.kind === 'mismatch' && (
        <p className="mt-1 text-[12px] text-danger-600" data-testid="co-nit-hint-mismatch">
          {t('fiscal:settings.co.fields.nitDvMismatch', {
            dv: hint.dv,
          })}
        </p>
      )}
    </SimpleFormField>
  );
}
export function CompanyCoFiscalCard() {
  const { t } = useTranslation(['fiscal', 'errors', 'common']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const localeQuery = trpc.tenantLocale.get.useQuery();
  const tenantCountry = localeQuery.data?.countryCode ?? 'CO';
  const settingsQuery = trpc.fiscalSettings.getByCountry.useQuery(
    {
      countryCode: 'CO',
    },
    {
      enabled: tenantCountry === 'CO',
    }
  );
  const coSettings = settingsQuery.data?.countryCode === 'CO' ? settingsQuery.data.settings : null;

  // "Sin configurar" = no significant field captured yet (DIAN off and
  // every issuer field empty). In that state we show an EmptyState with
  // a "Configure" CTA instead of a blank form; with data we render the
  // form directly.
  const isConfigured = Boolean(
    coSettings &&
    (coSettings.enabled ||
      coSettings.nit ||
      coSettings.softwareId ||
      coSettings.softwarePinConfigured)
  );
  const [revealed, setRevealed] = useState(false);
  const showForm = isConfigured || revealed;
  const nitSeed = coSettings?.nit ?? '';
  const formKey = coSettings
    ? [
        coSettings.enabled,
        coSettings.nit ?? '',
        coSettings.environment,
        coSettings.softwareId ?? '',
        coSettings.softwarePinConfigured,
        coSettings.dianOutageDeclared,
        coSettings.contingencyResolutionNumber ?? '',
        coSettings.contingencyPrefix ?? '',
        coSettings.contingencyRangeFrom ?? '',
        coSettings.contingencyRangeTo ?? '',
      ].join('|')
    : 'empty';
  const updateMutation = trpc.fiscalSettings.updateCo.useMutation({
    onSuccess: async () => {
      toast.success({
        title: t('fiscal:settings.co.toast.saved'),
      });
      await Promise.all([
        utils.fiscalSettings.getByCountry.invalidate({
          countryCode: 'CO',
        }),
        utils.setupReadiness.get.invalidate(),
        utils.setupReadiness.checkout.invalidate(),
        utils.reports.fiscal.list.invalidate(),
      ]);
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'fiscal:settings.co.toast.saveError',
    }),
  });
  const validation = settingsQuery.data?.validation;
  const isReady = validation?.ok ?? false;
  const issueLabels = useMemo(() => {
    if (!validation) return [];
    return validation.issues.map(issue => ({
      code: issue.code,
      label: t(`fiscal:settings.co.issueCodes.${issue.code}`, {
        defaultValue: issue.message,
      }),
    }));
  }, [validation, t]);
  const handleSubmit = async (event: React.FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const formData = new FormData(event.currentTarget);
    const nextNit = getFormString(formData, 'nit').trim();
    const nextEnvironment = getFormString(formData, 'environment');
    const nextSoftwareId = getFormString(formData, 'softwareId').trim();
    const nextSoftwarePin = getFormString(formData, 'softwarePin').trim();
    const nextContingencyResolution = getFormString(formData, 'contingencyResolutionNumber').trim();
    const nextContingencyPrefix = getFormString(formData, 'contingencyPrefix').trim();
    const rawFrom = getFormString(formData, 'contingencyRangeFrom').trim();
    const rawTo = getFormString(formData, 'contingencyRangeTo').trim();
    const parsedFrom = rawFrom.length > 0 ? Number.parseInt(rawFrom, 10) : null;
    const parsedTo = rawTo.length > 0 ? Number.parseInt(rawTo, 10) : null;
    await updateMutation.mutateAsync({
      enabled: formData.get('enabled') === 'on',
      nit: nextNit.length > 0 ? nextNit : null,
      environment: nextEnvironment === 'produccion' ? 'produccion' : 'habilitacion',
      softwareId: nextSoftwareId.length > 0 ? nextSoftwareId : null,
      // Blank keeps the stored PIN: the form never receives it back.
      ...(nextSoftwarePin.length > 0 ? { softwarePin: nextSoftwarePin } : {}),
      dianOutageDeclared: formData.get('dianOutageDeclared') === 'on',
      contingencyResolutionNumber:
        nextContingencyResolution.length > 0 ? nextContingencyResolution : null,
      contingencyPrefix: nextContingencyPrefix.length > 0 ? nextContingencyPrefix : null,
      contingencyRangeFrom:
        parsedFrom !== null && Number.isInteger(parsedFrom) && parsedFrom >= 1 ? parsedFrom : null,
      contingencyRangeTo:
        parsedTo !== null && Number.isInteger(parsedTo) && parsedTo >= 1 ? parsedTo : null,
    });
  };

  // Defensive: CompanyPage dispatches by country, but guard anyway so the
  // card is inert if reused elsewhere with a non-CO tenant.
  if (tenantCountry !== 'CO') {
    return null;
  }
  return (
    <section className="card space-y-6 p-6">
      <div className="flex items-center gap-3">
        <span className="glyph-tile glyph-tile-primary h-11 w-11">
          <FileSignature className="h-5 w-5" aria-hidden="true" />
        </span>
        <div>
          <div className="pv-kicker">{t('fiscal:settings.co.kicker')}</div>
          <h2 className="pv-title text-lg">{t('fiscal:settings.co.title')}</h2>
        </div>
      </div>

      {validation && (
        <div className="space-y-3" aria-live="polite" data-testid="fiscal-co-readiness">
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={isReady ? 'success' : 'danger'}>
              {isReady ? (
                <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />
              ) : (
                <AlertCircle className="h-3.5 w-3.5" aria-hidden="true" />
              )}
              {isReady
                ? t('fiscal:settings.readiness.ready')
                : t('fiscal:settings.readiness.notReady')}
            </Badge>
            {/* honest demo/draft label: DIAN config can be ready,
                but electronic invoicing does not transmit yet (optional). */}
            {settingsQuery.data?.maturity && (
              <FiscalMaturityBadge maturity={settingsQuery.data.maturity} />
            )}
            {coSettings?.dianOutageDeclared && (
              <Badge variant="warning" data-testid="fiscal-co-dian-outage-badge">
                {t('fiscal:settings.co.fields.dianOutageActiveBadge')}
              </Badge>
            )}
          </div>
          {!isReady && issueLabels.length > 0 && (
            <div className="surface-panel-muted">
              {issueLabels.map(issue => (
                <div key={issue.code} className="pv-check">
                  <span className="ic block">
                    <AlertCircle className="h-3.5 w-3.5" aria-hidden="true" />
                  </span>
                  <div className="grow">
                    <div className="t text-sm">{issue.label}</div>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {!showForm ? (
        <div data-testid="fiscal-co-empty">
          <EmptyState
            icon={FileSignature}
            title={t('fiscal:settings.co.emptyTitle')}
            description={t('fiscal:settings.co.emptyDescription')}
            className="px-6 py-8"
            action={
              <Button
                type="button"
                data-testid="fiscal-co-configure"
                onClick={() => setRevealed(true)}
                variant="primary"
              >
                {t('fiscal:settings.co.emptyCta')}
              </Button>
            }
          />
        </div>
      ) : (
        <form key={formKey} onSubmit={handleSubmit} className="space-y-5">
          <label className="flex items-center gap-3 text-sm font-medium text-secondary-800">
            <input
              name="enabled"
              type="checkbox"
              defaultChecked={coSettings?.enabled ?? false}
              className="h-4 w-4 shrink-0 rounded border-line-strong text-primary-600 focus-visible:ring-2 focus-visible:ring-primary-400"
              aria-label={t('fiscal:settings.co.fields.enabled')}
            />
            <span className="flex flex-col gap-0.5">
              <span>{t('fiscal:settings.co.fields.enabled')}</span>
              <span className="text-xs font-normal text-secondary-500">
                {t('fiscal:settings.co.fields.enabledHelp')}
              </span>
            </span>
          </label>

          <div className="grid gap-4 md:grid-cols-2">
            <CoNitField key={nitSeed} seed={nitSeed} />

            <SimpleFormField
              label={t('fiscal:settings.co.fields.environment')}
              htmlFor="fiscal-co-environment"
            >
              <select
                id="fiscal-co-environment"
                name="environment"
                defaultValue={coSettings?.environment ?? 'habilitacion'}
                className="pv-input"
              >
                <option value="habilitacion">
                  {t('fiscal:settings.co.fields.environmentHabilitacion')}
                </option>
                <option value="produccion">
                  {t('fiscal:settings.co.fields.environmentProduccion')}
                </option>
              </select>
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.softwareId')}
              htmlFor="fiscal-co-software-id"
              helperText={t('fiscal:settings.co.fields.softwareIdHelp')}
            >
              <input
                id="fiscal-co-software-id"
                name="softwareId"
                type="text"
                defaultValue={coSettings?.softwareId ?? ''}
                placeholder={t('fiscal:settings.co.fields.softwareIdPlaceholder')}
                className="pv-input"
                maxLength={100}
              />
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.softwarePin')}
              htmlFor="fiscal-co-software-pin"
              helperText={t('fiscal:settings.co.fields.softwarePinHelp')}
            >
              <input
                id="fiscal-co-software-pin"
                name="softwarePin"
                type="password"
                autoComplete="new-password"
                placeholder={
                  coSettings?.softwarePinConfigured
                    ? t('fiscal:settings.co.fields.softwarePinConfiguredPlaceholder')
                    : t('fiscal:settings.co.fields.softwarePinPlaceholder')
                }
                className="pv-input"
                maxLength={100}
              />
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.contingencyResolution')}
              htmlFor="fiscal-co-contingency-resolution"
            >
              <input
                id="fiscal-co-contingency-resolution"
                name="contingencyResolutionNumber"
                type="text"
                defaultValue={coSettings?.contingencyResolutionNumber ?? ''}
                className="pv-input"
                maxLength={60}
              />
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.contingencyPrefix')}
              htmlFor="fiscal-co-contingency-prefix"
            >
              <input
                id="fiscal-co-contingency-prefix"
                name="contingencyPrefix"
                type="text"
                defaultValue={coSettings?.contingencyPrefix ?? ''}
                className="pv-input"
                maxLength={10}
              />
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.contingencyRangeFrom')}
              htmlFor="fiscal-co-contingency-from"
            >
              <input
                id="fiscal-co-contingency-from"
                name="contingencyRangeFrom"
                type="number"
                min={1}
                defaultValue={coSettings?.contingencyRangeFrom ?? ''}
                className="pv-input"
              />
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.contingencyRangeTo')}
              htmlFor="fiscal-co-contingency-to"
            >
              <input
                id="fiscal-co-contingency-to"
                name="contingencyRangeTo"
                type="number"
                min={1}
                defaultValue={coSettings?.contingencyRangeTo ?? ''}
                className="pv-input"
              />
            </SimpleFormField>
          </div>

          <label className="flex items-center gap-3 rounded-lg border border-line bg-surface-subtle p-3 text-sm font-medium text-secondary-800">
            <input
              name="dianOutageDeclared"
              type="checkbox"
              defaultChecked={coSettings?.dianOutageDeclared ?? false}
              className="h-4 w-4 shrink-0 rounded border-line-strong text-primary-600 focus-visible:ring-2 focus-visible:ring-primary-400"
              aria-describedby="fiscal-co-dian-outage-help"
            />
            <span className="flex flex-col gap-0.5">
              <span>{t('fiscal:settings.co.fields.dianOutageDeclared')}</span>
              <span
                id="fiscal-co-dian-outage-help"
                className="text-xs font-normal text-secondary-500"
              >
                {t('fiscal:settings.co.fields.dianOutageHelp')}
              </span>
            </span>
          </label>

          <div className="flex justify-end">
            <Button type="submit" disabled={updateMutation.isPending} variant="primary">
              {updateMutation.isPending
                ? t('fiscal:settings.co.actions.saving')
                : t('fiscal:settings.co.actions.save')}
            </Button>
          </div>
        </form>
      )}
    </section>
  );
}
