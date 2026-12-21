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
import {
  DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS,
  MAX_CLOCK_SKEW_THRESHOLD_SECONDS,
  MIN_CLOCK_SKEW_THRESHOLD_SECONDS,
} from '@puntovivo/shared/fiscal-clock-skew';
import { EmptyState } from '@/components/feedback/EmptyState';
import { FiscalMaturityBadge } from '@/components/fiscal/FiscalMaturityBadge';
import { SimpleFormField } from '@/components/form-controls/FormField';
import { Badge, Button } from '@/components/ui';
import { useToast } from '@/components/feedback/ToastProvider';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import { formatDateTime } from '@/lib/utils';
import { nitHint } from './coNit';

const CO_TAX_LEVEL_CODES = ['O-13', 'O-15', 'O-23', 'O-47', 'R-99-PN'] as const;

interface CoIssuerTextField {
  name:
    | 'merchantRegistration'
    | 'municipalityCode'
    | 'municipalityName'
    | 'departmentCode'
    | 'departmentName'
    | 'addressLine'
    | 'postalZone'
    | 'fiscalEmail';
  id: string;
  /** Same limit as the server schema, so the form never sends what it rejects. */
  maxLength: number;
  type?: 'email';
  pattern?: string;
}

const CO_ISSUER_TEXT_FIELDS: readonly CoIssuerTextField[] = [
  { name: 'merchantRegistration', id: 'fiscal-co-merchant-reg', maxLength: 40 },
  { name: 'departmentCode', id: 'fiscal-co-department-code', maxLength: 2, pattern: '[0-9]{2}' },
  { name: 'departmentName', id: 'fiscal-co-department-name', maxLength: 100 },
  {
    name: 'municipalityCode',
    id: 'fiscal-co-municipality-code',
    maxLength: 5,
    pattern: '[0-9]{5}',
  },
  { name: 'municipalityName', id: 'fiscal-co-municipality-name', maxLength: 100 },
  { name: 'addressLine', id: 'fiscal-co-address-line', maxLength: 200 },
  { name: 'postalZone', id: 'fiscal-co-postal-zone', maxLength: 12 },
  { name: 'fiscalEmail', id: 'fiscal-co-fiscal-email', maxLength: 150, type: 'email' },
];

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
      coSettings.softwarePinConfigured ||
      coSettings.organizationType ||
      coSettings.taxLevelCode ||
      coSettings.taxRegimeCode ||
      coSettings.municipalityCode ||
      coSettings.departmentCode ||
      coSettings.addressLine ||
      coSettings.postalZone ||
      coSettings.merchantRegistration ||
      coSettings.fiscalEmail)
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
        coSettings.organizationType ?? '',
        coSettings.taxLevelCode ?? '',
        coSettings.taxRegimeCode ?? '',
        coSettings.municipalityCode ?? '',
        coSettings.municipalityName ?? '',
        coSettings.departmentCode ?? '',
        coSettings.departmentName ?? '',
        coSettings.addressLine ?? '',
        coSettings.postalZone ?? '',
        coSettings.merchantRegistration ?? '',
        coSettings.fiscalEmail ?? '',
        coSettings.clockSkewThresholdSeconds ?? DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS,
      ].join('|')
    : 'empty';
  const storedTaxLevels = new Set((coSettings?.taxLevelCode ?? '').split(';'));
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
  const checkClockMutation = trpc.fiscalSettings.checkDianClock.useMutation({
    onSuccess: async result => {
      await Promise.all([
        utils.fiscalSettings.getByCountry.invalidate({ countryCode: 'CO' }),
        utils.reports.fiscal.list.invalidate(),
      ]);
      if (!result.reachable || !result.sample) {
        toast.warning({ title: t('fiscal:settings.co.toast.clockCheckUnreachable') });
        return;
      }
      const seconds = Math.round(Math.abs(result.sample.clockSkewMs) / 1000);
      if (result.evaluation.state === 'blocked') {
        toast.error({
          title: t('fiscal:settings.co.toast.clockCheckedBlocked', { seconds }),
        });
      } else {
        toast.success({
          title: t('fiscal:settings.co.toast.clockCheckedOk', { seconds }),
        });
      }
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'fiscal:settings.co.toast.clockCheckError',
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
    const nextOrgType = getFormString(formData, 'organizationType').trim();
    const nextTaxLevel = formData.getAll('taxLevelCode').join(';');
    const nextTaxRegime = getFormString(formData, 'taxRegimeCode').trim();
    const nextMunicipalityCode = getFormString(formData, 'municipalityCode').trim();
    const nextMunicipalityName = getFormString(formData, 'municipalityName').trim();
    const nextDepartmentCode = getFormString(formData, 'departmentCode').trim();
    const nextDepartmentName = getFormString(formData, 'departmentName').trim();
    const nextAddressLine = getFormString(formData, 'addressLine').trim();
    const nextPostalZone = getFormString(formData, 'postalZone').trim();
    const nextMerchantReg = getFormString(formData, 'merchantRegistration').trim();
    const nextFiscalEmail = getFormString(formData, 'fiscalEmail').trim();
    const rawClockSkewThreshold = getFormString(formData, 'clockSkewThresholdSeconds').trim();
    const parsedClockSkewThreshold =
      rawClockSkewThreshold.length > 0 ? Number.parseInt(rawClockSkewThreshold, 10) : undefined;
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
      organizationType: nextOrgType === '1' || nextOrgType === '2' ? nextOrgType : null,
      taxLevelCode: nextTaxLevel.length > 0 ? nextTaxLevel : null,
      taxRegimeCode: nextTaxRegime === '48' || nextTaxRegime === '49' ? nextTaxRegime : null,
      municipalityCode: nextMunicipalityCode.length > 0 ? nextMunicipalityCode : null,
      municipalityName: nextMunicipalityName.length > 0 ? nextMunicipalityName : null,
      departmentCode: nextDepartmentCode.length > 0 ? nextDepartmentCode : null,
      departmentName: nextDepartmentName.length > 0 ? nextDepartmentName : null,
      addressLine: nextAddressLine.length > 0 ? nextAddressLine : null,
      postalZone: nextPostalZone.length > 0 ? nextPostalZone : null,
      merchantRegistration: nextMerchantReg.length > 0 ? nextMerchantReg : null,
      fiscalEmail: nextFiscalEmail.length > 0 ? nextFiscalEmail : null,
      ...(parsedClockSkewThreshold !== undefined &&
      Number.isInteger(parsedClockSkewThreshold) &&
      parsedClockSkewThreshold >= MIN_CLOCK_SKEW_THRESHOLD_SECONDS &&
      parsedClockSkewThreshold <= MAX_CLOCK_SKEW_THRESHOLD_SECONDS
        ? { clockSkewThresholdSeconds: parsedClockSkewThreshold }
        : {}),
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
                  <span className="ic blocker">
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

            <SimpleFormField
              label={t('fiscal:settings.co.fields.organizationType')}
              htmlFor="fiscal-co-org-type"
            >
              <select
                id="fiscal-co-org-type"
                name="organizationType"
                defaultValue={coSettings?.organizationType ?? ''}
                className="pv-input"
              >
                <option value="">—</option>
                <option value="1">{t('fiscal:settings.co.fields.orgJuridica')}</option>
                <option value="2">{t('fiscal:settings.co.fields.orgNatural')}</option>
              </select>
            </SimpleFormField>

            <SimpleFormField
              label={t('fiscal:settings.co.fields.taxRegimeCode')}
              htmlFor="fiscal-co-tax-regime"
            >
              <select
                id="fiscal-co-tax-regime"
                name="taxRegimeCode"
                defaultValue={coSettings?.taxRegimeCode ?? ''}
                className="pv-input"
              >
                <option value="">—</option>
                <option value="48">{t('fiscal:settings.co.fields.regime48')}</option>
                <option value="49">{t('fiscal:settings.co.fields.regime49')}</option>
              </select>
            </SimpleFormField>

            <fieldset className="md:col-span-2">
              <legend className="label">{t('fiscal:settings.co.fields.taxLevelCode')}</legend>
              <div className="flex flex-wrap gap-x-5">
                {CO_TAX_LEVEL_CODES.map(code => (
                  <label key={code} className="flex min-h-11 items-center gap-2 text-sm">
                    <input
                      type="checkbox"
                      name="taxLevelCode"
                      value={code}
                      defaultChecked={storedTaxLevels.has(code)}
                    />
                    {t(`fiscal:settings.co.taxLevels.${code}`)}
                  </label>
                ))}
              </div>
            </fieldset>

            {CO_ISSUER_TEXT_FIELDS.map(field => (
              <SimpleFormField
                key={field.name}
                label={t(`fiscal:settings.co.fields.${field.name}`)}
                htmlFor={field.id}
              >
                <input
                  id={field.id}
                  name={field.name}
                  type={field.type ?? 'text'}
                  inputMode={field.pattern ? 'numeric' : undefined}
                  pattern={field.pattern}
                  defaultValue={coSettings?.[field.name] ?? ''}
                  placeholder={t(`fiscal:settings.co.placeholders.${field.name}`)}
                  className="pv-input"
                  maxLength={field.maxLength}
                />
              </SimpleFormField>
            ))}
          </div>

          <div
            className="rounded-lg border border-line bg-surface-subtle p-3 space-y-3"
            data-testid="fiscal-co-clock-skew"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <p className="text-sm font-medium text-secondary-800">
                  {t('fiscal:settings.co.fields.clockSkewSection')}
                </p>
                <p className="text-xs text-secondary-500">
                  {coSettings?.lastClockSkewMs !== null && coSettings?.lastClockSkewMs !== undefined
                    ? t('fiscal:settings.co.fields.clockSkewMeasured', {
                        seconds: Math.round(Math.abs(coSettings.lastClockSkewMs) / 1000),
                      })
                    : t('fiscal:settings.co.fields.clockSkewUnmeasured')}
                  {coSettings?.lastClockSkewMeasuredAt
                    ? ` · ${t('fiscal:settings.co.fields.clockSkewMeasuredAt', {
                        at: formatDateTime(coSettings.lastClockSkewMeasuredAt),
                      })}`
                    : ''}
                </p>
              </div>
              <Button
                type="button"
                variant="secondary"
                size="compact"
                disabled={checkClockMutation.isPending}
                onClick={() => checkClockMutation.mutate()}
                data-testid="fiscal-co-check-clock-btn"
              >
                {checkClockMutation.isPending
                  ? t('fiscal:settings.co.actions.checkingClock')
                  : t('fiscal:settings.co.actions.checkClock')}
              </Button>
            </div>
            <SimpleFormField
              label={t('fiscal:settings.co.fields.clockSkewThresholdSeconds')}
              htmlFor="fiscal-co-clock-skew-threshold"
            >
              <input
                id="fiscal-co-clock-skew-threshold"
                name="clockSkewThresholdSeconds"
                type="number"
                min={MIN_CLOCK_SKEW_THRESHOLD_SECONDS}
                max={MAX_CLOCK_SKEW_THRESHOLD_SECONDS}
                step={1}
                defaultValue={String(
                  coSettings?.clockSkewThresholdSeconds ?? DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS
                )}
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
