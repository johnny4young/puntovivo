import { describe, expect, it } from 'vitest';
import {
  buildCompanyGuidedSteps,
  findNextRequiredSection,
  findGuidedStepForSection,
  isCompanyGuidedStepId,
  isDayOnePrimaryGuidedStep,
  resolveInitialGuidedStep,
  summarizeGuidedSteps,
  type CompanyGuidedStep,
  type CompanyReadinessSection,
} from './companyGuidedSetup';

function section(
  id: CompanyReadinessSection['id'],
  status: CompanyReadinessSection['status'],
  route = '/company',
  tab?: string
): CompanyReadinessSection {
  return {
    id,
    status,
    cta: status === 'not-applicable' ? null : { route, ...(tab ? { tab } : {}) },
  };
}

describe('companyGuidedSetup', () => {
  it('reduces the readiness matrix to six operator-facing steps', () => {
    const steps = buildCompanyGuidedSteps([
      section('businessType', 'ready', '/company', 'readiness'),
      section('locale', 'ready', '/company', 'locale'),
      section('sites', 'ready', '/sites'),
      section('users', 'optional-pending', '/users'),
      section('catalog', 'ready', '/products'),
      section('cashSession', 'optional-pending', '/sales'),
      section('fiscal', 'not-applicable'),
      section('payments', 'optional-pending', '/company', 'payments'),
      section('peripherals', 'optional-pending', '/peripherals'),
    ]);

    expect(steps.map(step => step.id)).toEqual([
      'businessType',
      'business',
      'selling',
      'fiscal',
      'payments',
      'devices',
    ]);
    expect(steps.map(step => step.status)).toEqual([
      'ready',
      'ready',
      'ready',
      'not-applicable',
      'optional',
      'optional',
    ]);
    expect(steps.find(step => step.id === 'selling')?.cta).toEqual({
      route: '/sales',
    });
  });

  it('selects one required decision in stable operating order', () => {
    const sections = [
      section('catalog', 'blocker', '/products'),
      section('sites', 'blocker', '/sites'),
      section('locale', 'blocker', '/company', 'locale'),
      section('fiscal', 'blocker', '/company', 'fiscal'),
    ];

    const nextRequired = findNextRequiredSection(sections);
    const steps = buildCompanyGuidedSteps(sections);

    expect(nextRequired?.id).toBe('locale');
    expect(resolveInitialGuidedStep(steps, nextRequired)).toBe('business');
    expect(steps.find(step => step.id === 'business')?.nextSection?.id).toBe('locale');
  });

  it('promotes warnings before optional configuration when no blocker remains', () => {
    const steps = buildCompanyGuidedSteps([
      section('locale', 'ready', '/company', 'locale'),
      section('sites', 'ready', '/sites'),
      section('catalog', 'ready', '/products'),
      section('fiscal', 'warning', '/company', 'fiscal'),
      section('payments', 'optional-pending', '/company', 'payments'),
    ]);

    expect(resolveInitialGuidedStep(steps, null)).toBe('fiscal');
    expect(steps.find(step => step.id === 'fiscal')?.status).toBe('warning');
  });

  it('keeps selling blocked and selects its numbering decision until sale numbering exists', () => {
    const sections = [
      section('catalog', 'ready', '/products'),
      section('sequentials', 'blocker', '/sequentials'),
    ];
    const steps = buildCompanyGuidedSteps(sections);
    expect(steps.find(step => step.id === 'selling')).toMatchObject({
      status: 'blocker',
      nextSection: { id: 'sequentials' },
    });
    expect(resolveInitialGuidedStep(steps, findNextRequiredSection(sections))).toBe('selling');
    const optionalDocuments = buildCompanyGuidedSteps([
      section('catalog', 'ready'),
      section('sequentials', 'optional-pending'),
    ]);
    expect(optionalDocuments.find(step => step.id === 'selling')?.status).toBe('ready');
  });

  it('keeps an empty readiness payload deterministic', () => {
    const steps = buildCompanyGuidedSteps([]);

    expect(steps).toHaveLength(6);
    expect(findNextRequiredSection([])).toBeNull();
    expect(resolveInitialGuidedStep(steps, null)).toBe('businessType');
  });

  it('rejects invalid guided step ids and leaves expert-only sections ungrouped', () => {
    expect(isCompanyGuidedStepId('devices')).toBe(true);
    expect(isCompanyGuidedStepId('ai')).toBe(false);
    expect(isCompanyGuidedStepId(null)).toBe(false);
    expect(findGuidedStepForSection('modules')).toBeNull();
  });

  it('counts only required steps as progress', () => {
    const step = (id: CompanyGuidedStep['id'], status: CompanyGuidedStep['status']) =>
      ({ id, status, sections: [], nextSection: null, cta: { route: '/' } }) as CompanyGuidedStep;

    expect(
      summarizeGuidedSteps([
        step('businessType', 'optional'),
        step('business', 'ready'),
        step('selling', 'ready'),
        step('fiscal', 'warning'),
        step('payments', 'optional'),
        step('devices', 'optional'),
      ])
    ).toEqual({ requiredReady: 2, requiredTotal: 2, toReview: 1, optional: 3 });
  });

  it('treats a blocked step as required even when it usually is not', () => {
    const fiscal = {
      id: 'fiscal',
      status: 'blocker',
      sections: [],
      nextSection: null,
      cta: { route: '/' },
    } as CompanyGuidedStep;

    expect(summarizeGuidedSteps([fiscal])).toEqual({
      requiredReady: 0,
      requiredTotal: 1,
      toReview: 0,
      optional: 0,
    });
  });

  it('keeps Day-1 initial step on the primary short path when secondary optional steps remain', () => {
    const steps = buildCompanyGuidedSteps([
      section('businessType', 'ready', '/company', 'readiness'),
      section('locale', 'ready', '/company', 'locale'),
      section('sites', 'ready', '/sites'),
      section('catalog', 'ready', '/products'),
      section('fiscal', 'not-applicable'),
      section('payments', 'optional-pending', '/company', 'payments'),
      section('peripherals', 'optional-pending', '/peripherals'),
    ]);

    expect(steps.filter(isDayOnePrimaryGuidedStep).map(step => step.id)).toEqual([
      'businessType',
      'business',
      'selling',
    ]);
    expect(resolveInitialGuidedStep(steps, null, { dayOneCalm: true })).toBe('selling');
    expect(resolveInitialGuidedStep(steps, null, { dayOneCalm: false })).toBe('payments');
  });
});
