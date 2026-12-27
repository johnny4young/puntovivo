/** Effective-dated Colombia pre-payroll facts with explicit legal and capability limits. */
import { z } from 'zod';
import type {
  PayrollAnnualParameterOverride,
  PayrollPolicySegmentSnapshot,
  PayrollPolicySnapshot,
} from '../../db/schema.js';
import { addCalendarDays } from '../reports/day-window.js';

export const colombiaPayrollLimitationCodes = [
  'holiday_calendar_required',
  'employee_rest_day_required',
  'employee_classification_required',
  'contribution_exemption_review_required',
  'withholding_profile_required',
  'benefits_policy_required',
  'electronic_provider_not_validated',
  'minimum_wage_judicial_review_pending',
] as const;
export const PROVISIONAL_ANNUAL_DECREE_LIMITATION = 'annual_decree_values_provisional' as const;
/** Missing legal or employee evidence that prevents a payroll-final result. */
export type ColombiaPayrollLimitationCode =
  | (typeof colombiaPayrollLimitationCodes)[number]
  | typeof PROVISIONAL_ANNUAL_DECREE_LIMITATION;

/** Admin-confirmed annual wage & transport overrides keyed by 4-digit year string (e.g. '2027'). */
export type PayrollAnnualOverrideMap = Readonly<Record<string, PayrollAnnualParameterOverride>>;

/** Source-backed policy snapshot selected by the period's business date. */
export interface ColombiaPayrollPolicy extends PayrollPolicySnapshot {
  limitations: ColombiaPayrollLimitationCode[];
}

const DATE = z.iso.date().refine(value => !value.startsWith('0000-'));

const OFFICIAL_SOURCES = [
  'https://www.suin-juriscol.gov.co/viewDocument.asp?id=30056106',
  'https://www.suin-juriscol.gov.co/clp/contenidos.dll/Decretos/30055941',
  'https://www.funcionpublica.gov.co/eva/gestornormativo/norma.php?i=260676',
  'https://www.dian.gov.co/impuestos/Paginas/Sistema-de-Factura-Electronica/Documento-Soporte-de-Pago-de-Nomina-Electronica.aspx',
  'https://www.ugpp.gov.co/wp-content/uploads/2026/02/ABC-Trabajadores-dependientes-que-devengan-salario-integral.pdf',
  'https://www.ugpp.gov.co/sites/default/files/Parafiscales/Cartilla-anexo-detallado-empleadores-V4.pdf',
  'https://normograma.dian.gov.co/dian/compilacion/docs/oficio_dian_14753_2025.htm',
  'https://www.ugpp.gov.co/sites/default/files/Normas/Decreto-1072-de-2015-Sector-Trabajo-Gestor-Normativo.pdf',
] as const;

const COMMON_2026_POLICY = {
  countryCode: 'CO',
  legalStatus: 'transitional_pending_judicial_review',
  sourceUrls: [...OFFICIAL_SOURCES],
  reviewedAt: '2026-09-04T00:00:00.000Z',
  minimumMonthlyWage: 1_750_905,
  transportAssistance: 249_095,
  dayStartMinute: 6 * 60,
  nightStartMinute: 19 * 60,
  ordinaryNightPremiumRate: 0.35,
  dayOvertimePremiumRate: 0.25,
  nightOvertimePremiumRate: 0.75,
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
    { fromMinimumWageMultiples: 4, fromInclusive: true, upToMinimumWageMultiples: 16, rate: 0.01 },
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
  limitations: [...colombiaPayrollLimitationCodes],
} as const satisfies Omit<
  ColombiaPayrollPolicy,
  | 'policyVersion'
  | 'effectiveFrom'
  | 'effectiveUntil'
  | 'weeklyRegularSeconds'
  | 'restDayPremiumRate'
>;

const POLICIES: readonly ColombiaPayrollPolicy[] = [
  {
    ...COMMON_2026_POLICY,
    policyVersion: 'co-prepayroll-2026-h1-transitional-v2',
    effectiveFrom: '2026-01-01',
    effectiveUntil: '2026-07-01',
    weeklyRegularSeconds: 44 * 60 * 60,
    restDayPremiumRate: 0.8,
  },
  {
    ...COMMON_2026_POLICY,
    policyVersion: 'co-prepayroll-2026-rest90-transitional-v2',
    effectiveFrom: '2026-07-01',
    effectiveUntil: '2026-07-15',
    weeklyRegularSeconds: 44 * 60 * 60,
    restDayPremiumRate: 0.9,
  },
  {
    ...COMMON_2026_POLICY,
    policyVersion: 'co-prepayroll-2026-42h-transitional-v2',
    effectiveFrom: '2026-07-15',
    effectiveUntil: '2027-01-01',
    weeklyRegularSeconds: 42 * 60 * 60,
    restDayPremiumRate: 0.9,
  },
  // Ley 2101 de 2021 completes the 42h workweek reduction in July 2026; Ley 2466 de 2025
  // keeps rest-day premium at 90% through June 2027 and moves it to 100% on 2027-07-01.
  // SMMLV and transport assistance remain provisional until the 2027 decree or admin override.
  {
    ...COMMON_2026_POLICY,
    legalStatus: 'provisional_pending_annual_decree',
    policyVersion: 'co-prepayroll-2027-h1-provisional-v1',
    effectiveFrom: '2027-01-01',
    effectiveUntil: '2027-07-01',
    weeklyRegularSeconds: 42 * 60 * 60,
    restDayPremiumRate: 0.9,
    limitations: [...colombiaPayrollLimitationCodes, PROVISIONAL_ANNUAL_DECREE_LIMITATION],
  },
  {
    ...COMMON_2026_POLICY,
    legalStatus: 'provisional_pending_annual_decree',
    policyVersion: 'co-prepayroll-2027-h2-provisional-v1',
    effectiveFrom: '2027-07-01',
    effectiveUntil: '2028-01-01',
    weeklyRegularSeconds: 42 * 60 * 60,
    restDayPremiumRate: 1.0,
    limitations: [...colombiaPayrollLimitationCodes, PROVISIONAL_ANNUAL_DECREE_LIMITATION],
  },
] as const;

export const PROVISIONAL_OVERRIDE_ALLOWED_YEARS = new Set<number>(
  POLICIES.filter(p => p.legalStatus === 'provisional_pending_annual_decree').map(p =>
    Number(p.effectiveFrom.slice(0, 4))
  )
);

function applyAnnualOverride(
  policy: ColombiaPayrollPolicy,
  localDate: string,
  overrides?: PayrollAnnualOverrideMap
): ColombiaPayrollPolicy {
  if (policy.legalStatus !== 'provisional_pending_annual_decree') return policy;
  const yearKey = localDate.slice(0, 4);
  const override = overrides?.[yearKey];
  if (!override) return policy;
  return {
    ...policy,
    policyVersion: `${policy.policyVersion}-confirmed`,
    legalStatus: 'admin_confirmed_annual_decree',
    minimumMonthlyWage: override.minimumMonthlyWage,
    transportAssistance: override.transportAssistance,
    limitations: policy.limitations.filter(code => code !== PROVISIONAL_ANNUAL_DECREE_LIMITATION),
    annualOverrideApplied: { ...override },
  };
}

/** Resolve the newest reviewed profile effective on one Colombia business date. */
export function resolveColombiaPayrollPolicy(
  localDate: string,
  overrides?: PayrollAnnualOverrideMap
): ColombiaPayrollPolicy | null {
  DATE.parse(localDate);
  const candidates = POLICIES.filter(
    profile =>
      profile.effectiveFrom <= localDate &&
      (profile.effectiveUntil === null || localDate < profile.effectiveUntil)
  );
  const resolved = candidates.sort((left, right) =>
    right.effectiveFrom.localeCompare(left.effectiveFrom)
  )[0];
  if (!resolved) return null;
  return applyAnnualOverride(structuredClone(resolved), localDate, overrides);
}

/** Freeze a JSON-owned policy snapshot so callers cannot mutate the registry. */
export function freezeColombiaPayrollPolicy(
  localDate: string,
  overrides?: PayrollAnnualOverrideMap
): ColombiaPayrollPolicy | null {
  const policy = resolveColombiaPayrollPolicy(localDate, overrides);
  return policy === null ? null : structuredClone(policy);
}

export interface ColombiaPayrollPolicySegment {
  fromDate: string;
  untilDate: string;
  days: number;
  policy: ColombiaPayrollPolicy;
}

export type ColombiaPayrollPolicyWindowResult =
  | {
      ok: true;
      segments: ColombiaPayrollPolicySegment[];
      primaryPolicy: ColombiaPayrollPolicy;
    }
  | {
      ok: false;
      missingDate: string;
    };

/**
 * Split a half-open `[fromDate, untilDate)` period into contiguous policy
 * tranches so periods crossing statutory transitions (e.g. 2027-07-01 rest-day
 * premium change) stay valid while any uncovered date fails closed with the exact date.
 */
export function resolveColombiaPayrollPolicySegments(
  fromDate: string,
  untilDate: string,
  overrides?: PayrollAnnualOverrideMap
): ColombiaPayrollPolicyWindowResult {
  DATE.parse(fromDate);
  DATE.parse(untilDate);
  if (fromDate >= untilDate) {
    return { ok: false, missingDate: fromDate };
  }

  const segments: ColombiaPayrollPolicySegment[] = [];
  let cursor = fromDate;
  while (cursor < untilDate) {
    const policy = resolveColombiaPayrollPolicy(cursor, overrides);
    if (!policy) {
      return { ok: false, missingDate: cursor };
    }
    const nextDay = addCalendarDays(cursor, 1);
    const current = segments.at(-1);
    if (current && current.policy.policyVersion === policy.policyVersion) {
      current.untilDate = nextDay;
      current.days += 1;
    } else {
      segments.push({ fromDate: cursor, untilDate: nextDay, days: 1, policy });
    }
    cursor = nextDay;
  }

  const first = segments[0]!;
  // Reject periods spanning a calendar year boundary or differing SMMLV/transport:
  // the calculator takes one scalar payrollDays/workedSeconds per run, and a
  // cross-year period would also brick once a provisional year's override is saved.
  // Mid-year statutory transitions (e.g. 2027-07-01 rest-day premium step) stay
  // inside the same calendar year and split cleanly into segments.
  const firstYear = first.fromDate.slice(0, 4);
  for (const segment of segments.slice(1)) {
    if (
      segment.fromDate.slice(0, 4) !== firstYear ||
      segment.policy.minimumMonthlyWage !== first.policy.minimumMonthlyWage ||
      segment.policy.transportAssistance !== first.policy.transportAssistance
    ) {
      return { ok: false, missingDate: segment.fromDate };
    }
  }
  const policySegments: PayrollPolicySegmentSnapshot[] = segments.map(segment => ({
    fromDate: segment.fromDate,
    untilDate: segment.untilDate,
    days: segment.days,
    policyVersion: segment.policy.policyVersion,
    weeklyRegularSeconds: segment.policy.weeklyRegularSeconds,
    restDayPremiumRate: segment.policy.restDayPremiumRate,
    minimumMonthlyWage: segment.policy.minimumMonthlyWage,
    transportAssistance: segment.policy.transportAssistance,
  }));
  const primaryPolicy: ColombiaPayrollPolicy = structuredClone(first.policy);
  if (policySegments.length > 1) {
    primaryPolicy.policySegments = policySegments;
  }

  return { ok: true, segments, primaryPolicy };
}

/** Return owned copies of every built-in Colombia payroll policy window. */
export function listColombiaPayrollPolicies(): ColombiaPayrollPolicy[] {
  return POLICIES.map(policy => structuredClone(policy));
}

function diffCalendarDays(fromIsoDate: string, untilIsoDate: string): number {
  const fromMs = Date.parse(`${fromIsoDate}T00:00:00.000Z`);
  const untilMs = Date.parse(`${untilIsoDate}T00:00:00.000Z`);
  return Math.round((untilMs - fromMs) / 86_400_000);
}

/** Measure remaining days before the last built-in policy window expires. */
export function getColombiaPayrollPolicyHorizon(referenceDate: string): {
  lastEffectiveUntil: string;
  daysRemaining: number;
} {
  DATE.parse(referenceDate);
  const boundedEnds = POLICIES.map(p => p.effectiveUntil).filter(
    (value): value is string => value !== null
  );
  const lastEffectiveUntil = boundedEnds.sort().at(-1);
  if (!lastEffectiveUntil) {
    return { lastEffectiveUntil: '9999-12-31', daysRemaining: Number.POSITIVE_INFINITY };
  }
  return {
    lastEffectiveUntil,
    daysRemaining: diffCalendarDays(referenceDate, lastEffectiveUntil),
  };
}

/** CI horizon guard: fail when fewer than `minDaysAhead` days remain before policy expiry. */
export function assertColombiaPayrollPolicyHorizon(
  referenceDate: string,
  minDaysAhead = 30
): { lastEffectiveUntil: string; daysRemaining: number } {
  const horizon = getColombiaPayrollPolicyHorizon(referenceDate);
  if (horizon.daysRemaining < minDaysAhead) {
    throw new Error(
      `Colombia payroll policy registry expires on ${horizon.lastEffectiveUntil} ` +
        `(${horizon.daysRemaining} days remaining from ${referenceDate}, minimum required: ${minDaysAhead} days). ` +
        `Publish the next annual policy window in packages/server/src/services/payroll/policy.ts.`
    );
  }
  return horizon;
}
