import { describe, expect, it } from 'vitest';
import {
  PROVISIONAL_ANNUAL_DECREE_LIMITATION,
  assertColombiaPayrollPolicyHorizon,
  colombiaPayrollLimitationCodes,
  freezeColombiaPayrollPolicy,
  resolveColombiaPayrollPolicy,
  resolveColombiaPayrollPolicySegments,
} from './policy.js';

describe('Colombia pre-payroll policy provenance', () => {
  it('fails closed outside reviewed policy windows', () => {
    expect(resolveColombiaPayrollPolicy('2025-12-31')).toBeNull();
    expect(resolveColombiaPayrollPolicy('2028-01-01')).toBeNull();
  });

  it('rejects malformed or year-zero business dates', () => {
    for (const date of ['2026-02-30', '0000-01-01', '2026/01/01']) {
      expect(() => resolveColombiaPayrollPolicy(date)).toThrow();
    }
  });

  it('resolves the transitional 2026 facts and keeps every limitation explicit', () => {
    const policy = resolveColombiaPayrollPolicy('2026-09-04');
    expect(policy).toMatchObject({
      policyVersion: 'co-prepayroll-2026-42h-transitional-v2',
      countryCode: 'CO',
      legalStatus: 'transitional_pending_judicial_review',
      minimumMonthlyWage: 1_750_905,
      transportAssistance: 249_095,
      weeklyRegularSeconds: 151_200,
      nightStartMinute: 1_140,
      restDayPremiumRate: 0.9,
    });
    expect(policy?.limitations).toEqual(colombiaPayrollLimitationCodes);
    expect(policy?.sourceUrls).toHaveLength(8);
    expect(policy?.sourceUrls.every(url => url.startsWith('https://'))).toBe(true);
  });

  it('switches rest-day and weekly-hour rules on their exact statutory dates', () => {
    expect(resolveColombiaPayrollPolicy('2026-06-30')).toMatchObject({
      policyVersion: 'co-prepayroll-2026-h1-transitional-v2',
      weeklyRegularSeconds: 44 * 60 * 60,
      restDayPremiumRate: 0.8,
    });
    expect(resolveColombiaPayrollPolicy('2026-07-01')).toMatchObject({
      policyVersion: 'co-prepayroll-2026-rest90-transitional-v2',
      weeklyRegularSeconds: 44 * 60 * 60,
      restDayPremiumRate: 0.9,
    });
    expect(resolveColombiaPayrollPolicy('2026-07-15')).toMatchObject({
      policyVersion: 'co-prepayroll-2026-42h-transitional-v2',
      weeklyRegularSeconds: 42 * 60 * 60,
      restDayPremiumRate: 0.9,
    });
  });

  it('freezes source-backed contribution and IBC parameters', () => {
    expect(resolveColombiaPayrollPolicy('2026-09-04')).toMatchObject({
      employeeHealthRate: 0.04,
      employerHealthRate: 0.085,
      employeePensionRate: 0.04,
      employerPensionRate: 0.12,
      compensationFundRate: 0.04,
      senaRate: 0.02,
      icbfRate: 0.03,
      integralSalaryIbcRate: 0.7,
      integralSalaryMinimumWageMultiples: 13,
      maximumIbcMinimumWageMultiples: 25,
      transportAssistanceMaximumWageMultiples: 2,
      arlRiskRates: {
        '1': 0.00522,
        '2': 0.01044,
        '3': 0.02436,
        '4': 0.0435,
        '5': 0.0696,
      },
      solidarityPensionBrackets: [
        {
          fromMinimumWageMultiples: 4,
          fromInclusive: true,
          upToMinimumWageMultiples: 16,
          rate: 0.01,
        },
        {
          fromMinimumWageMultiples: 16,
          fromInclusive: false,
          upToMinimumWageMultiples: 17,
          rate: 0.012,
        },
        {
          fromMinimumWageMultiples: 17,
          fromInclusive: false,
          upToMinimumWageMultiples: 18,
          rate: 0.014,
        },
        {
          fromMinimumWageMultiples: 18,
          fromInclusive: false,
          upToMinimumWageMultiples: 19,
          rate: 0.016,
        },
        {
          fromMinimumWageMultiples: 19,
          fromInclusive: false,
          upToMinimumWageMultiples: 20,
          rate: 0.018,
        },
        {
          fromMinimumWageMultiples: 20,
          fromInclusive: false,
          upToMinimumWageMultiples: null,
          rate: 0.02,
        },
      ],
    });
  });

  it('returns owned copies instead of exposing the policy registry', () => {
    const first = freezeColombiaPayrollPolicy('2026-09-04');
    expect(first).not.toBeNull();
    first!.limitations.pop();
    first!.sourceUrls.length = 0;
    const next = freezeColombiaPayrollPolicy('2026-09-04');
    expect(next?.limitations).toHaveLength(colombiaPayrollLimitationCodes.length);
    expect(next?.sourceUrls).toHaveLength(8);
  });

  it('resolves 2027 H1 and 2027 H2 (100% rest-day premium) policies and applies admin annual overrides', () => {
    const h1 = resolveColombiaPayrollPolicy('2027-01-02');
    expect(h1).toMatchObject({
      policyVersion: 'co-prepayroll-2027-h1-provisional-v1',
      legalStatus: 'provisional_pending_annual_decree',
      weeklyRegularSeconds: 42 * 60 * 60,
      restDayPremiumRate: 0.9,
    });
    expect(h1?.limitations).toContain(PROVISIONAL_ANNUAL_DECREE_LIMITATION);

    const h2 = resolveColombiaPayrollPolicy('2027-07-02');
    expect(h2).toMatchObject({
      policyVersion: 'co-prepayroll-2027-h2-provisional-v1',
      legalStatus: 'provisional_pending_annual_decree',
      weeklyRegularSeconds: 42 * 60 * 60,
      restDayPremiumRate: 1.0,
    });

    const overridden = resolveColombiaPayrollPolicy('2027-02-15', {
      '2027': {
        year: 2027,
        minimumMonthlyWage: 1_900_000,
        transportAssistance: 270_000,
        note: 'Decreto SMMLV 2027 confirmado',
        updatedAt: '2026-12-30T15:00:00.000Z',
        updatedByUserId: 'admin-1',
      },
    });
    expect(overridden).toMatchObject({
      policyVersion: 'co-prepayroll-2027-h1-provisional-v1-confirmed',
      legalStatus: 'admin_confirmed_annual_decree',
      minimumMonthlyWage: 1_900_000,
      transportAssistance: 270_000,
      annualOverrideApplied: {
        year: 2027,
        minimumMonthlyWage: 1_900_000,
        transportAssistance: 270_000,
      },
    });
    expect(overridden?.limitations).not.toContain(PROVISIONAL_ANNUAL_DECREE_LIMITATION);

    // Already-decreed 2026 policies ignore annual overrides.
    const unchanged2026 = resolveColombiaPayrollPolicy('2026-08-15', {
      '2026': {
        year: 2026,
        minimumMonthlyWage: 2_500_000,
        transportAssistance: 300_000,
        note: 'Should not override 2026',
        updatedAt: '2026-08-01T00:00:00.000Z',
        updatedByUserId: 'admin-1',
      },
    });
    expect(unchanged2026?.minimumMonthlyWage).toBe(1_750_905);
  });

  it('splits a period crossing 2027-07-01 into two policy tranches and fails closed across annual SMMLV changes', () => {
    const split = resolveColombiaPayrollPolicySegments('2027-06-25', '2027-07-10');
    expect(split.ok).toBe(true);
    if (!split.ok) return;
    expect(split.segments).toHaveLength(2);
    expect(split.segments[0]).toMatchObject({
      fromDate: '2027-06-25',
      untilDate: '2027-07-01',
      days: 6,
      policy: { policyVersion: 'co-prepayroll-2027-h1-provisional-v1', restDayPremiumRate: 0.9 },
    });
    expect(split.segments[1]).toMatchObject({
      fromDate: '2027-07-01',
      untilDate: '2027-07-10',
      days: 9,
      policy: { policyVersion: 'co-prepayroll-2027-h2-provisional-v1', restDayPremiumRate: 1.0 },
    });
    expect(split.primaryPolicy.policySegments).toHaveLength(2);

    const threeTranches = resolveColombiaPayrollPolicySegments('2026-06-25', '2026-07-20');
    expect(threeTranches.ok).toBe(true);
    if (threeTranches.ok) {
      expect(threeTranches.segments).toHaveLength(3);
    }

    const crossYearWithoutOverride = resolveColombiaPayrollPolicySegments(
      '2026-12-20',
      '2027-01-10'
    );
    expect(crossYearWithoutOverride).toEqual({ ok: false, missingDate: '2027-01-01' });

    const crossYearDifferentRates = resolveColombiaPayrollPolicySegments(
      '2026-12-20',
      '2027-01-10',
      {
        '2027': {
          year: 2027,
          minimumMonthlyWage: 1_900_000,
          transportAssistance: 270_000,
          note: 'Decreto SMMLV 2027 confirmado',
          updatedAt: '2026-12-15T00:00:00.000Z',
          updatedByUserId: 'admin-1',
        },
      }
    );
    expect(crossYearDifferentRates).toEqual({ ok: false, missingDate: '2027-01-01' });

    const uncovered = resolveColombiaPayrollPolicySegments('2027-12-25', '2028-01-05');
    expect(uncovered).toEqual({ ok: false, missingDate: '2028-01-01' });
  });

  it('enforces a 30-day CI horizon before the last policy window expires', () => {
    const todayIso = new Date().toISOString().slice(0, 10);
    expect(assertColombiaPayrollPolicyHorizon(todayIso, 30).daysRemaining).toBeGreaterThanOrEqual(
      30
    );
    expect(assertColombiaPayrollPolicyHorizon('2027-12-02', 30).daysRemaining).toBe(30);
    expect(() => assertColombiaPayrollPolicyHorizon('2027-12-03', 30)).toThrow(/2028-01-01/);
  });
});
