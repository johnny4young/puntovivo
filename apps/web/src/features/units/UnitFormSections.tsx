import { AlertTriangle, Ruler } from 'lucide-react';
import type { UseFormReturn } from 'react-hook-form';
import { useTranslation } from 'react-i18next';
import {
  METRIC_POUND_GRAMS,
  REFERENCE_FACTOR_MAX,
  REFERENCE_FACTOR_MIN,
  UNIT_DIMENSIONS,
  isLegacyAvoirdupoisPoundUnit,
  lookupUnitStandard,
} from '@puntovivo/shared/units';

import { QuickFormSection } from '@/components/experience/QuickFormSection';
import { Button, StatusStrip } from '@/components/ui';
import { useResolvedLocale } from '@/features/locale/LocaleProvider';
import type { Unit, UnitDimension } from '@/types';
import {
  REFERENCE_SYMBOL_BY_DIMENSION,
  formatReferenceEquivalence,
  type UnitFormValues,
} from './unitForm.types';

interface UnitEssentialSectionProps {
  form: UseFormReturn<UnitFormValues>;
  editingUnit?: Unit | null;
}

export function UnitEssentialSection({
  form,
  editingUnit = null,
}: UnitEssentialSectionProps): React.ReactElement {
  const { t } = useTranslation(['settings', 'units']);
  const localeContext = useResolvedLocale();
  const watchedName = form.watch('name');
  const watchedAbbreviation = form.watch('abbreviation');
  const watchedDimension = form.watch('dimension');
  const watchedReferenceFactor = form.watch('referenceFactor');

  const inferredStandard = lookupUnitStandard(watchedAbbreviation, localeContext);
  const effectiveDimension: UnitDimension | null =
    watchedDimension !== '' ? watchedDimension : (inferredStandard?.dimension ?? null);
  const parsedFactor =
    watchedReferenceFactor.trim() !== '' ? Number(watchedReferenceFactor.trim()) : null;
  const hasExplicitValidFactor =
    parsedFactor !== null &&
    Number.isFinite(parsedFactor) &&
    parsedFactor >= REFERENCE_FACTOR_MIN &&
    parsedFactor <= REFERENCE_FACTOR_MAX;
  const canUseInferredFactor =
    inferredStandard !== null &&
    (watchedDimension === '' || watchedDimension === inferredStandard.dimension);
  const effectiveFactor = hasExplicitValidFactor
    ? parsedFactor
    : canUseInferredFactor
      ? inferredStandard.referenceFactor
      : null;

  const equivalenceText = formatReferenceEquivalence(
    effectiveDimension,
    effectiveFactor,
    localeContext.locale
  );
  const displayUnitLabel = watchedName.trim() || watchedAbbreviation.trim();

  const showLegacyPoundNotice =
    editingUnit !== null &&
    isLegacyAvoirdupoisPoundUnit(editingUnit, localeContext) &&
    !(hasExplicitValidFactor && Math.abs(parsedFactor - METRIC_POUND_GRAMS) <= 0.001);

  const handleApplyMetricPound = () => {
    form.setValue('dimension', 'mass', { shouldDirty: true, shouldValidate: true });
    form.setValue('referenceFactor', String(METRIC_POUND_GRAMS), {
      shouldDirty: true,
      shouldValidate: true,
    });
    form.setValue('standardCode', '', { shouldDirty: true, shouldValidate: true });
  };

  return (
    <QuickFormSection
      icon={Ruler}
      eyebrow={t('units.form.essential.eyebrow')}
      title={t('units.form.essential.title')}
      description={t('units.form.essential.description')}
      headingLevel={4}
    >
      <div className="grid gap-4 md:grid-cols-[minmax(0,1fr)_10rem]">
        <div>
          <label htmlFor="unit-name" className="label">
            {t('units.form.fields.name')}
          </label>
          <input
            id="unit-name"
            className="input mt-1"
            autoComplete="off"
            {...form.register('name', {
              required: t('units.form.fields.nameRequired'),
            })}
          />
          {form.formState.errors.name ? (
            <p className="mt-1 text-sm text-danger-500">{form.formState.errors.name.message}</p>
          ) : null}
        </div>

        <div>
          <label htmlFor="unit-abbreviation" className="label">
            {t('units.form.fields.abbreviation')}
          </label>
          <input
            id="unit-abbreviation"
            className="input mt-1"
            autoComplete="off"
            {...form.register('abbreviation', {
              required: t('units.form.fields.abbreviationRequired'),
            })}
          />
          {form.formState.errors.abbreviation ? (
            <p className="mt-1 text-sm text-danger-500">
              {form.formState.errors.abbreviation.message}
            </p>
          ) : null}
        </div>
      </div>

      {equivalenceText && displayUnitLabel ? (
        <p
          className="text-xs font-medium text-secondary-700"
          data-testid="unit-equivalence-preview"
        >
          {t('units:equivalencePreview', {
            unit: displayUnitLabel,
            equivalence: equivalenceText,
          })}
        </p>
      ) : null}

      {showLegacyPoundNotice ? (
        <StatusStrip
          tone="warning"
          icon={AlertTriangle}
          title={
            editingUnit.referenceFactor == null
              ? t('units:legacyPound.formTitleUnset')
              : t('units:legacyPound.formTitle')
          }
          action={
            <Button
              type="button"
              size="compact"
              variant="secondary"
              className="whitespace-nowrap shrink-0"
              onClick={handleApplyMetricPound}
            >
              {t('units:legacyPound.formFillAction')}
            </Button>
          }
        >
          {t('units:legacyPound.formBody')}
        </StatusStrip>
      ) : null}
    </QuickFormSection>
  );
}

interface UnitAdvancedFieldsProps {
  form: UseFormReturn<UnitFormValues>;
}

export function UnitAdvancedFields({ form }: UnitAdvancedFieldsProps): React.ReactElement {
  const { t } = useTranslation(['settings', 'units']);
  const localeContext = useResolvedLocale();
  const watchedAbbreviation = form.watch('abbreviation');
  const watchedDimension = form.watch('dimension');

  const inferredStandard = lookupUnitStandard(watchedAbbreviation, localeContext);
  const effectiveDimension: UnitDimension | null =
    watchedDimension !== '' ? watchedDimension : (inferredStandard?.dimension ?? null);
  const referenceSymbol = effectiveDimension
    ? REFERENCE_SYMBOL_BY_DIMENSION[effectiveDimension]
    : undefined;
  const autoFactorPlaceholder =
    inferredStandard && (watchedDimension === '' || watchedDimension === inferredStandard.dimension)
      ? String(inferredStandard.referenceFactor)
      : t('units:referenceFactor.placeholder');

  return (
    <>
      <fieldset className="grid gap-4 rounded-xl border border-line bg-card p-4">
        <legend className="px-1 text-sm font-semibold text-secondary-900">
          {t('units.form.advanced.classificationTitle')}
        </legend>

        <div>
          <label htmlFor="unit-dimension" className="label">
            {t('units.form.fields.dimension')}
          </label>
          <select id="unit-dimension" className="input mt-1" {...form.register('dimension')}>
            <option value="">{t('units.form.fields.dimensionAuto')}</option>
            {UNIT_DIMENSIONS.map(dimension => (
              <option key={dimension} value={dimension}>
                {t(`units.dimensions.${dimension}`)}
              </option>
            ))}
          </select>
          <p className="mt-1 text-xs leading-5 text-secondary-500">
            {t('units.form.fields.dimensionHint')}
          </p>
        </div>

        <div>
          <label htmlFor="unit-reference-factor" className="label">
            {referenceSymbol
              ? t('units:referenceFactor.labelWithUnit', { unit: referenceSymbol })
              : t('units:referenceFactor.label')}
          </label>
          <input
            id="unit-reference-factor"
            type="number"
            step="any"
            min={REFERENCE_FACTOR_MIN}
            max={REFERENCE_FACTOR_MAX}
            className="input mt-1"
            placeholder={autoFactorPlaceholder}
            autoComplete="off"
            {...form.register('referenceFactor', {
              validate: value => {
                const trimmed = value.trim();
                if (trimmed === '') return true;
                const parsed = Number(trimmed);
                if (
                  !Number.isFinite(parsed) ||
                  parsed < REFERENCE_FACTOR_MIN ||
                  parsed > REFERENCE_FACTOR_MAX
                ) {
                  return t('units:referenceFactor.invalid', {
                    min: REFERENCE_FACTOR_MIN.toFixed(6),
                    max: new Intl.NumberFormat(localeContext.locale).format(REFERENCE_FACTOR_MAX),
                  });
                }
                return true;
              },
            })}
          />
          {form.formState.errors.referenceFactor ? (
            <p className="mt-1 text-sm text-danger-500">
              {form.formState.errors.referenceFactor.message}
            </p>
          ) : (
            <p className="mt-1 text-xs leading-5 text-secondary-500">
              {t('units:referenceFactor.hint')}
            </p>
          )}
        </div>

        <div>
          <label htmlFor="unit-standard-code" className="label">
            {t('units.form.fields.standardCode')}
          </label>
          <input
            id="unit-standard-code"
            className="input mt-1"
            placeholder={t('units.form.fields.standardCodePlaceholder')}
            autoComplete="off"
            {...form.register('standardCode')}
          />
          <p className="mt-1 text-xs leading-5 text-secondary-500">
            {t('units.form.fields.standardCodeHint')}
          </p>
        </div>
      </fieldset>

      <fieldset className="rounded-xl border border-line bg-card p-4">
        <legend className="px-1 text-sm font-semibold text-secondary-900">
          {t('units.form.advanced.statusTitle')}
        </legend>
        <label className="flex items-center gap-3 text-sm text-secondary-700">
          <input
            type="checkbox"
            className="h-4 w-4 rounded border-secondary-300"
            {...form.register('isActive')}
          />
          {t('units.form.fields.isActive')}
        </label>
      </fieldset>
    </>
  );
}
