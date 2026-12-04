import type { inferRouterOutputs } from '@trpc/server';
import type { AppRouter } from '@puntovivo/server';

export type CompanyReadiness = inferRouterOutputs<AppRouter>['setupReadiness']['get'];
export type CompanyReadinessSection = CompanyReadiness['sections'][number];
export type CompanyReadinessStatus = CompanyReadinessSection['status'];

export const COMPANY_GUIDED_STEP_IDS = [
  // step zero: what does this business sell? Applying the
  // matching preset is what turns the right surfaces on, so it comes
  // before every other setup decision.
  'businessType',
  'business',
  'selling',
  'fiscal',
  'payments',
  'devices',
] as const;

export type CompanyGuidedStepId = (typeof COMPANY_GUIDED_STEP_IDS)[number];
export type CompanyGuidedStepStatus =
  'ready' | 'blocker' | 'warning' | 'optional' | 'not-applicable';

interface GuidedStepDefinition {
  id: CompanyGuidedStepId;
  sectionIds: readonly CompanyReadinessSection['id'][];
  optionalAffectsStatus: boolean;
  fallbackCta: { route: string; tab?: string };
}

const GUIDED_STEP_DEFINITIONS: readonly GuidedStepDefinition[] = [
  {
    id: 'businessType',
    sectionIds: ['businessType'],
    // Surface the unanswered state as `optional` so the guide still points
    // at it without it ever counting as a blocker.
    optionalAffectsStatus: true,
    fallbackCta: { route: '/company', tab: 'readiness' },
  },
  {
    id: 'business',
    sectionIds: ['locale', 'sites', 'users'],
    optionalAffectsStatus: false,
    fallbackCta: { route: '/company', tab: 'general' },
  },
  {
    id: 'selling',
    sectionIds: ['catalog', 'sequentials', 'cashSession'],
    optionalAffectsStatus: false,
    fallbackCta: { route: '/sales' },
  },
  {
    id: 'fiscal',
    sectionIds: ['fiscal'],
    optionalAffectsStatus: true,
    fallbackCta: { route: '/company', tab: 'fiscal' },
  },
  {
    id: 'payments',
    sectionIds: ['payments'],
    optionalAffectsStatus: true,
    fallbackCta: { route: '/company', tab: 'payments' },
  },
  {
    id: 'devices',
    sectionIds: ['peripherals'],
    optionalAffectsStatus: true,
    fallbackCta: { route: '/peripherals' },
  },
];

const REQUIRED_SECTION_ORDER: readonly CompanyReadinessSection['id'][] = [
  'locale',
  'sites',
  'catalog',
  'sequentials',
  'fiscal',
];

// Every other step can wait until the business needs it.
const REQUIRED_STEP_IDS: readonly CompanyGuidedStepId[] = ['business', 'selling'];

export interface CompanyGuidedStep {
  id: CompanyGuidedStepId;
  status: CompanyGuidedStepStatus;
  sections: CompanyReadinessSection[];
  nextSection: CompanyReadinessSection | null;
  cta: { route: string; tab?: string };
}

function resolveStepStatus(
  sections: CompanyReadinessSection[],
  optionalAffectsStatus: boolean
): CompanyGuidedStepStatus {
  if (sections.some(section => section.status === 'blocker')) {
    return 'blocker';
  }
  if (sections.some(section => section.status === 'warning')) {
    return 'warning';
  }
  if (sections.length > 0 && sections.every(section => section.status === 'not-applicable')) {
    return 'not-applicable';
  }
  if (optionalAffectsStatus && sections.some(section => section.status === 'optional-pending')) {
    return 'optional';
  }
  return 'ready';
}

function resolveNextSection(
  sections: CompanyReadinessSection[],
  optionalAffectsStatus: boolean
): CompanyReadinessSection | null {
  return (
    sections.find(section => section.status === 'blocker') ??
    sections.find(section => section.status === 'warning') ??
    (optionalAffectsStatus
      ? sections.find(section => section.status === 'optional-pending')
      : undefined) ??
    null
  );
}

export function buildCompanyGuidedSteps(sections: CompanyReadinessSection[]): CompanyGuidedStep[] {
  return GUIDED_STEP_DEFINITIONS.map(definition => {
    const stepSections = definition.sectionIds
      .map(id => sections.find(section => section.id === id))
      .filter((section): section is CompanyReadinessSection => section !== undefined);
    const nextSection = resolveNextSection(stepSections, definition.optionalAffectsStatus);

    return {
      id: definition.id,
      status: resolveStepStatus(stepSections, definition.optionalAffectsStatus),
      sections: stepSections,
      nextSection,
      cta: nextSection?.cta ?? definition.fallbackCta,
    };
  });
}

export function isGuidedStepRequired(step: CompanyGuidedStep): boolean {
  return REQUIRED_STEP_IDS.includes(step.id) || step.status === 'blocker';
}

/**
 * Steps shown upfront during first-time (unacknowledged) setup: business type,
 * core required steps (`business`, `selling`), and any step with a blocker or
 * warning. Purely optional/settled secondary steps stay one click away.
 */
export function isDayOnePrimaryGuidedStep(step: CompanyGuidedStep): boolean {
  return step.id === 'businessType' || isGuidedStepRequired(step) || step.status === 'warning';
}

/** Only required steps count as progress; the rest never reads as missing work. */
export function summarizeGuidedSteps(steps: readonly CompanyGuidedStep[]) {
  const required = steps.filter(isGuidedStepRequired);
  const others = steps.filter(step => !isGuidedStepRequired(step));
  const toReview = others.filter(step => step.status === 'warning').length;
  return {
    requiredReady: required.filter(step => step.status === 'ready').length,
    requiredTotal: required.length,
    toReview,
    optional: others.length - toReview,
  };
}

export function findNextRequiredSection(
  sections: CompanyReadinessSection[]
): CompanyReadinessSection | null {
  for (const id of REQUIRED_SECTION_ORDER) {
    const section = sections.find(candidate => candidate.id === id);
    if (section?.status === 'blocker') {
      return section;
    }
  }
  return sections.find(section => section.status === 'blocker') ?? null;
}

export function findGuidedStepForSection(
  sectionId: CompanyReadinessSection['id']
): CompanyGuidedStepId | null {
  return (
    GUIDED_STEP_DEFINITIONS.find(definition => definition.sectionIds.includes(sectionId))?.id ??
    null
  );
}

export function resolveInitialGuidedStep(
  steps: CompanyGuidedStep[],
  nextRequired: CompanyReadinessSection | null,
  options?: { dayOneCalm?: boolean }
): CompanyGuidedStepId {
  // Fall back to step zero rather than mid-guide: when nothing else
  // points somewhere, the beginning is where a new operator belongs.
  if (nextRequired) {
    return findGuidedStepForSection(nextRequired.id) ?? 'businessType';
  }
  const firstWarning = steps.find(step => step.status === 'warning')?.id;
  if (firstWarning) {
    return firstWarning;
  }
  if (options?.dayOneCalm) {
    return (
      steps.find(step => isDayOnePrimaryGuidedStep(step) && step.status === 'optional')?.id ??
      steps.find(step => step.id === 'selling')?.id ??
      'businessType'
    );
  }
  return steps.find(step => step.status === 'optional')?.id ?? 'businessType';
}

export function isCompanyGuidedStepId(value: string | null): value is CompanyGuidedStepId {
  return value !== null && (COMPANY_GUIDED_STEP_IDS as readonly string[]).includes(value);
}
