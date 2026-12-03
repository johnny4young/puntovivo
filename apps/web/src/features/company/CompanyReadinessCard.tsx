import { useMemo, useState } from 'react';
import { useNavigate, useSearchParams } from 'react-router';
import { useTranslation } from 'react-i18next';
import type { LucideIcon } from 'lucide-react';
import {
  AlertTriangle,
  ArrowRight,
  Banknote,
  Building2,
  Check,
  ChevronDown,
  ChevronRight,
  Landmark,
  MonitorSmartphone,
  PackageCheck,
  Store,
} from 'lucide-react';

import {
  ExpertDetailPanel,
  NextActionCard,
  PrimaryTaskButton,
  SetupStepButton,
  type SetupStepTone,
} from '@/components/experience';
import { PageLoadingState } from '@/components/feedback/LoadingState';
import { QueryErrorState } from '@/components/feedback/QueryErrorState';
import { useToast } from '@/components/feedback/ToastProvider';
import { Button } from '@/components/ui';
import { useSellingRoute } from '@/features/auth/useSellingRoute';
import { onErrorToast } from '@/lib/mutationHelpers';
import { translateServerError } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { cn } from '@/lib/utils';
import { BusinessTypePicker } from './BusinessTypePicker';
import {
  buildCompanyGuidedSteps,
  findNextRequiredSection,
  isCompanyGuidedStepId,
  isDayOnePrimaryGuidedStep,
  isGuidedStepRequired,
  resolveInitialGuidedStep,
  summarizeGuidedSteps,
  type CompanyGuidedStep,
  type CompanyGuidedStepId,
} from './companyGuidedSetup';

const STEP_ICONS: Record<CompanyGuidedStepId, LucideIcon> = {
  businessType: Store,
  business: Building2,
  selling: PackageCheck,
  fiscal: Landmark,
  payments: Banknote,
  devices: MonitorSmartphone,
};

const STEP_TONES: Record<CompanyGuidedStep['status'], SetupStepTone> = {
  ready: 'ready',
  blocker: 'critical',
  warning: 'warning',
  optional: 'neutral',
  'not-applicable': 'muted',
};

function readinessCtaHref(cta: { route: string; tab?: string }): string {
  if (!cta.tab) return cta.route;
  return `${cta.route}?tab=${encodeURIComponent(cta.tab)}`;
}

export interface CompanyReadinessCardProps {
  onAcknowledged?: () => void;
}

/** Six-step, novice-first projection over the canonical readiness payload. */
export function CompanyReadinessCard({ onAcknowledged }: CompanyReadinessCardProps = {}) {
  const { t } = useTranslation(['setupReadiness', 'errors']);
  const { t: tGuide } = useTranslation('companySetupGuide');
  const toast = useToast();
  const utils = trpc.useUtils();
  const navigate = useNavigate();
  const { route: sellingRoute, isResolving: isResolvingSellingRoute } = useSellingRoute();
  const [searchParams, setSearchParams] = useSearchParams();
  const [optionalStepsExpanded, setOptionalStepsExpanded] = useState(false);
  const [prevActiveDeferredOptional, setPrevActiveDeferredOptional] = useState(false);
  const readinessQuery = trpc.setupReadiness.get.useQuery(undefined, {
    staleTime: 60_000,
  });

  const acknowledgeMutation = trpc.companies.acknowledgeSetup.useMutation({
    onSuccess: async () => {
      await utils.setupReadiness.get.invalidate();
      toast.success({ title: t('readiness.acknowledge.toast') });
      onAcknowledged?.();
      navigate(sellingRoute);
    },
    onError: onErrorToast(toast, t, {
      titleKey: 'setupReadiness:readiness.acknowledge.error',
    }),
  });

  const guidedState = useMemo(() => {
    if (!readinessQuery.data) return null;
    const steps = buildCompanyGuidedSteps(readinessQuery.data.sections);
    const nextRequired = findNextRequiredSection(readinessQuery.data.sections);
    return {
      steps,
      nextRequired,
      initialStep: resolveInitialGuidedStep(steps, nextRequired, {
        dayOneCalm: readinessQuery.data.acknowledgedAt === null,
      }),
    };
  }, [readinessQuery.data]);

  if (readinessQuery.isLoading) {
    return <PageLoadingState title={t('readiness.title')} description={t('readiness.loading')} />;
  }

  if (readinessQuery.error) {
    return (
      <QueryErrorState
        title={t('readiness.title')}
        message={translateServerError(readinessQuery.error, t, t('errors:server.unknown'))}
        onRetry={() => {
          void readinessQuery.refetch();
        }}
      />
    );
  }

  if (!readinessQuery.data || !guidedState) {
    return <></>;
  }

  const requestedStep = searchParams.get('step');
  const activeStepId = isCompanyGuidedStepId(requestedStep)
    ? requestedStep
    : guidedState.initialStep;
  const activeStep =
    guidedState.steps.find(step => step.id === activeStepId) ?? guidedState.steps[0];

  if (!activeStep) {
    return <></>;
  }

  const stepCount = guidedState.steps.length;
  const summary = summarizeGuidedSteps(guidedState.steps);
  const progressLabel = [
    tGuide('progress', { ready: summary.requiredReady, total: summary.requiredTotal }),
    ...(summary.toReview > 0 ? [tGuide('progressReview', { count: summary.toReview })] : []),
    ...(summary.optional > 0 ? [tGuide('progressOptional', { count: summary.optional })] : []),
  ].join(' · ');
  const hasBlockers = guidedState.nextRequired !== null;
  const nextRequired = guidedState.nextRequired;
  const selectedSection = activeStep.nextSection;
  const ActiveIcon = STEP_ICONS[activeStep.id];

  const selectStep = (stepId: CompanyGuidedStepId): void => {
    setSearchParams(
      previous => {
        const next = new URLSearchParams(previous);
        // `?tab=readiness` is a supported legacy deep link. Once the operator
        // interacts with the new guide, normalize it to the guided URL shape
        // instead of mixing mutually exclusive tab and step state.
        next.delete('tab');
        next.set('step', stepId);
        return next;
      },
      { replace: true }
    );
  };

  const goTo = (cta: { route: string; tab?: string }): void => {
    navigate(readinessCtaHref(cta));
  };

  const continueToSales = (): void => {
    if (readinessQuery.data.acknowledgedAt === null) {
      acknowledgeMutation.mutate();
      return;
    }
    navigate(sellingRoute);
  };

  const selectedDescription = selectedSection
    ? t(`readiness.sections.${selectedSection.id}.hint`)
    : activeStep.status === 'optional'
      ? tGuide('selected.optional')
      : activeStep.status === 'not-applicable'
        ? tGuide('selected.notApplicable')
        : activeStep.status === 'warning'
          ? tGuide('selected.warning')
          : tGuide('selected.complete');

  const selectedActionLabel = selectedSection
    ? selectedSection.status === 'blocker'
      ? tGuide('selected.actionBlocker')
      : selectedSection.status === 'warning'
        ? tGuide('selected.actionWarning')
        : tGuide('selected.actionOptional')
    : tGuide(`steps.${activeStep.id}.action`);

  const isFirstTimeSetup = readinessQuery.data.acknowledgedAt === null;
  const rawPrimarySteps = isFirstTimeSetup
    ? guidedState.steps.filter(isDayOnePrimaryGuidedStep)
    : guidedState.steps;
  const rawDeferredSteps = isFirstTimeSetup
    ? guidedState.steps.filter(step => !isDayOnePrimaryGuidedStep(step))
    : [];
  const primarySteps = rawPrimarySteps.map((step, index) => ({
    step,
    stepNumber: String(index + 1).padStart(2, '0'),
  }));
  const deferredOptionalSteps = rawDeferredSteps.map((step, index) => ({
    step,
    stepNumber: String(rawPrimarySteps.length + index + 1).padStart(2, '0'),
  }));
  const activeIsDeferredOptional = deferredOptionalSteps.some(
    ({ step }) => step.id === activeStep.id
  );
  if (activeIsDeferredOptional !== prevActiveDeferredOptional) {
    setPrevActiveDeferredOptional(activeIsDeferredOptional);
    if (activeIsDeferredOptional) {
      setOptionalStepsExpanded(true);
    }
  }
  const showDeferredOptionalSteps = optionalStepsExpanded || activeIsDeferredOptional;

  const renderStepButton = ({
    step,
    stepNumber,
  }: {
    step: CompanyGuidedStep;
    stepNumber: string;
  }) => {
    const Icon = STEP_ICONS[step.id];
    const isActive = step.id === activeStep.id;
    return (
      <SetupStepButton
        key={step.id}
        icon={Icon}
        index={stepNumber}
        title={tGuide(`steps.${step.id}.title`)}
        statusLabel={
          step.status === 'optional'
            ? tGuide('kind.optional')
            : step.status === 'blocker'
              ? tGuide('kind.required')
              : `${tGuide(isGuidedStepRequired(step) ? 'kind.required' : 'kind.optional')} · ${tGuide(`status.${step.status}`)}`
        }
        tone={STEP_TONES[step.status]}
        active={isActive}
        status={step.status}
        onClick={() => selectStep(step.id)}
        data-testid={`company-guided-step-${step.id}`}
      />
    );
  };

  return (
    <div className="space-y-5" data-testid="company-readiness-card">
      <section className="overflow-hidden rounded-[1.75rem] border border-primary-200/70 bg-[linear-gradient(135deg,#08263a_0%,#0d3a54_62%,#12506b_100%)] text-white shadow-[0_28px_70px_-48px_rgba(3,15,25,0.8)]">
        <div className="grid gap-6 p-5 sm:p-6 lg:grid-cols-[minmax(0,1fr)_minmax(18rem,0.72fr)] lg:items-end">
          <div className="max-w-[48rem]">
            <p className="text-[0.68rem] font-bold uppercase tracking-[0.2em] text-sky-200">
              {tGuide('kicker')}
            </p>
            <h2 className="mt-2 max-w-[24ch] font-display text-[1.75rem] leading-[1.02] text-white sm:text-[2.2rem]">
              {tGuide('title')}
            </h2>
            <p className="mt-3 max-w-[62ch] text-sm leading-6 text-white/85">
              {tGuide('description', { total: stepCount })}
            </p>
          </div>
          <div className="rounded-2xl border border-white/15 bg-white/10 p-4 backdrop-blur-sm">
            <div className="flex items-center justify-between gap-4">
              <span
                className="text-sm font-semibold text-white"
                data-testid="company-readiness-progress"
              >
                {progressLabel}
              </span>
              {hasBlockers && (
                <span
                  className="rounded-full bg-red-700 px-2.5 py-1 text-xs font-bold text-white"
                  data-testid="company-readiness-blocker-count"
                >
                  {t('readiness.blocker.count', {
                    count: readinessQuery.data.blockerCount,
                  })}
                </span>
              )}
            </div>
            <div
              className="mt-3 h-2 overflow-hidden rounded-full bg-white/15"
              role="progressbar"
              aria-valuemin={0}
              aria-valuemax={summary.requiredTotal}
              aria-valuenow={summary.requiredReady}
              aria-label={progressLabel}
            >
              <div
                className="h-full rounded-full bg-sky-200 transition-[width]"
                style={{ width: `${(summary.requiredReady / summary.requiredTotal) * 100}%` }}
              />
            </div>
          </div>
        </div>

        <NextActionCard
          icon={hasBlockers ? AlertTriangle : Check}
          eyebrow={hasBlockers ? tGuide('next.eyebrow') : tGuide('ready.eyebrow')}
          title={
            hasBlockers && nextRequired
              ? tGuide('next.title', {
                  section: t(`readiness.sections.${nextRequired.id}.label`),
                })
              : tGuide('ready.title')
          }
          description={hasBlockers ? tGuide('next.description') : tGuide('ready.description')}
          tone={hasBlockers ? 'critical' : 'ready'}
          inverse
          className={cn(
            'border-t px-5 py-5 sm:px-6',
            hasBlockers
              ? 'border-danger-300/25 bg-danger-950/20'
              : 'border-success-300/20 bg-success-950/15'
          )}
          testId={hasBlockers ? 'company-readiness-next' : 'company-readiness-ready'}
          action={
            hasBlockers && nextRequired?.cta ? (
              <PrimaryTaskButton
                className="shrink-0 bg-white text-slate-950 hover:bg-slate-100"
                onClick={() => goTo(nextRequired.cta!)}
                data-testid={`company-readiness-cta-${nextRequired.id}`}
              >
                {tGuide('next.action')}
                <ArrowRight aria-hidden="true" />
              </PrimaryTaskButton>
            ) : (
              <PrimaryTaskButton
                className="shrink-0 bg-white text-slate-950 hover:bg-slate-100"
                onClick={continueToSales}
                disabled={acknowledgeMutation.isPending || isResolvingSellingRoute}
                data-testid={
                  readinessQuery.data.acknowledgedAt === null
                    ? 'company-readiness-acknowledge'
                    : 'company-readiness-continue'
                }
              >
                {acknowledgeMutation.isPending ? tGuide('ready.saving') : tGuide('ready.action')}
                <ArrowRight aria-hidden="true" />
              </PrimaryTaskButton>
            )
          }
        />
        {readinessQuery.data.numberingGaps.length > 0 && (
          <div className="border-t border-white/15 px-5 py-4 text-sm text-white/85 sm:px-6">
            <p>{t('readiness.numbering.hint')}</p>
            <ul className="mt-2 list-inside list-disc space-y-1">
              {readinessQuery.data.numberingGaps.map(gap => (
                <li key={gap.siteId}>
                  {t('readiness.numbering.missing', {
                    site: gap.siteName,
                    types: gap.documentTypes
                      .map(type => t(`readiness.numbering.types.${type}`))
                      .join(', '),
                  })}
                </li>
              ))}
            </ul>
          </div>
        )}
      </section>

      <section
        className="rounded-[1.5rem] border border-line bg-card p-3 shadow-[0_22px_60px_-50px_rgba(15,23,42,0.7)]"
        aria-label={tGuide('title')}
      >
        <div
          className={cn(
            'grid gap-2 sm:grid-cols-2',
            primarySteps.length <= 3
              ? 'xl:grid-cols-3'
              : primarySteps.length === 4
                ? 'xl:grid-cols-4'
                : primarySteps.length === 5
                  ? 'xl:grid-cols-5'
                  : 'xl:grid-cols-6'
          )}
        >
          {primarySteps.map(renderStepButton)}
        </div>

        {deferredOptionalSteps.length > 0 && (
          <div className="mt-3 border-t border-line pt-3">
            <button
              type="button"
              className="inline-flex items-center gap-2 rounded-xl px-3 py-2 text-xs font-semibold text-secondary-700 transition-colors hover:bg-secondary-100 hover:text-secondary-950 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary-500"
              aria-expanded={showDeferredOptionalSteps}
              aria-controls={
                showDeferredOptionalSteps ? 'company-guided-optional-steps' : undefined
              }
              data-testid="company-guided-optional-toggle"
              onClick={() => {
                if (activeIsDeferredOptional && showDeferredOptionalSteps) {
                  setOptionalStepsExpanded(false);
                  selectStep(guidedState.initialStep);
                  return;
                }
                setOptionalStepsExpanded(open => !open);
              }}
            >
              <ChevronDown
                className={cn(
                  'h-4 w-4 transition-transform',
                  showDeferredOptionalSteps && 'rotate-180'
                )}
                aria-hidden="true"
              />
              {tGuide(showDeferredOptionalSteps ? 'optionalGroup.hide' : 'optionalGroup.show', {
                count: deferredOptionalSteps.length,
              })}
            </button>

            {showDeferredOptionalSteps && (
              <div
                id="company-guided-optional-steps"
                className="mt-2 grid gap-2 sm:grid-cols-2 xl:grid-cols-3"
                data-testid="company-guided-optional-steps"
              >
                {deferredOptionalSteps.map(renderStepButton)}
              </div>
            )}
          </div>
        )}
      </section>

      {activeStep.id === 'businessType' ? (
        // The business-type step is answered in place: sending the operator
        // to another screen to pick a preset is the friction this step
        // exists to remove.
        <BusinessTypePicker current={readinessQuery.data.businessType} />
      ) : (
        <ExpertDetailPanel
          icon={ActiveIcon}
          eyebrow={tGuide('selected.eyebrow')}
          title={
            selectedSection
              ? t(`readiness.sections.${selectedSection.id}.label`)
              : tGuide(`steps.${activeStep.id}.title`)
          }
          description={selectedDescription}
          tone={STEP_TONES[activeStep.status]}
          className="p-5 sm:p-6"
          testId={`company-guided-detail-${activeStep.id}`}
          action={
            <Button
              variant={selectedSection?.status === 'blocker' ? 'primary' : 'outline'}
              className="w-full justify-between xl:w-auto"
              onClick={() => goTo(selectedSection?.cta ?? activeStep.cta)}
              data-testid={`company-guided-action-${activeStep.id}`}
            >
              {selectedActionLabel}
              <ChevronRight aria-hidden="true" />
            </Button>
          }
        />
      )}
    </div>
  );
}
