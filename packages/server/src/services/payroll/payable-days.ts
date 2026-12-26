/** Payable days under Colombia's 30-day commercial month, shared by preparation and review. */
import { and, eq, gt, inArray, isNull, like, lt, ne, notExists, or } from 'drizzle-orm';
import { alias } from 'drizzle-orm/sqlite-core';
import type { DatabaseInstance } from '../../db/index.js';
import {
  employmentContracts,
  payrollConceptLines,
  payrollEmployeeResults,
  payrollPeriods,
  payrollResultSources,
  payrollRunRevisions,
  payrollRuns,
  type PayrollConceptLine,
} from '../../db/schema.js';
import { parsePayrollContractEvidence } from './contract-evidence.js';
import { addCalendarDays } from '../reports/day-window.js';

const COMMERCIAL_MONTH_DAYS = 30;

/** Half-open employment window inside one period. */
export interface PayrollDayWindow {
  activeFrom: string;
  activeUntil: string;
}

const NO_HIRES: ReadonlySet<string> = new Set();

interface EffectiveWindow {
  effectiveFrom: string;
  effectiveUntil: string | null;
}

/** Common half-open interval of a period, a payroll profile and an employment contract. */
export function payrollActiveWindow(
  period: { fromDate: string; untilDate: string },
  profile: EffectiveWindow,
  contract: EffectiveWindow
): { activeFrom: string; activeUntil: string } {
  return {
    activeFrom: [period.fromDate, profile.effectiveFrom, contract.effectiveFrom].sort().at(-1)!,
    activeUntil: [
      period.untilDate,
      profile.effectiveUntil ?? period.untilDate,
      contract.effectiveUntil ?? period.untilDate,
    ].sort()[0]!,
  };
}

/** Days another regular run already settled over the employee's active window in it. */
export interface PriorPayrollDays {
  fromDate: string;
  untilDate: string;
  days: number;
}

/** Salary and transport days are separate: a worker can change pay basis within one month. */
export interface SettledPayrollDays {
  fromDate: string;
  untilDate: string;
  salaryDays: number;
  transportDays: number;
}

function elapsedCommercialDays(date: string): number {
  const [year, month, day] = date.split('-').map(Number) as [number, number, number];
  return year * 360 + (month - 1) * COMMERCIAL_MONTH_DAYS + (day - 1);
}

/** Additive day count: any partition of a calendar month adds up to exactly 30. */
export function commercialDays(from: string, until: string): number {
  return elapsedCommercialDays(until) - elapsedCommercialDays(from);
}

function monthStart(date: string): string {
  return `${date.slice(0, 7)}-01`;
}

function nextMonthStart(date: string): string {
  return monthStart(addCalendarDays(monthStart(date), 31));
}

/** Day 31 adds nothing to a full month, so only someone hired on it borrows day 30. */
function payableFrom(date: string, day31Hires: ReadonlySet<string>): string {
  return day31Hires.has(date) ? `${date.slice(0, 8)}30` : date;
}

function daysByMonth(from: string, until: string): Array<{ month: string; days: number }> {
  const months: Array<{ month: string; days: number }> = [];
  for (let start = from; start < until;) {
    const next = nextMonthStart(start);
    const end = next < until ? next : until;
    months.push({ month: start.slice(0, 7), days: commercialDays(start, end) });
    start = end;
  }
  return months;
}

/** Highest day count one run may settle without paying any calendar month beyond 30 days. */
export function availablePayrollDays(
  window: PayrollDayWindow,
  priorRuns: readonly PriorPayrollDays[],
  day31Hires: ReadonlySet<string> = NO_HIRES
): number {
  const settled = new Map<string, number>();
  for (const prior of priorRuns) {
    const months = daysByMonth(payableFrom(prior.fromDate, day31Hires), prior.untilDate);
    const total = months.reduce((sum, month) => sum + month.days, 0);
    for (const [index, { month, days }] of months.entries()) {
      // The split of a straddling run is unknown: charge only what must belong to this month.
      const charge =
        prior.days > total
          ? days + (index === months.length - 1 ? prior.days - total : 0)
          : Math.max(0, prior.days - (total - days));
      settled.set(month, (settled.get(month) ?? 0) + charge);
    }
  }
  const from = payableFrom(window.activeFrom, day31Hires);
  const available = daysByMonth(from, window.activeUntil).reduce(
    (sum, { month, days }) =>
      sum + Math.min(days, Math.max(0, COMMERCIAL_MONTH_DAYS - (settled.get(month) ?? 0))),
    0
  );
  return Math.min(COMMERCIAL_MONTH_DAYS, available);
}

/** Read the days one result paid; older transport lines carry no quantity. */
export function payrollDaysFromConcepts(
  concepts: readonly Pick<PayrollConceptLine, 'code' | 'unit' | 'quantity'>[]
): {
  salaryDays: number;
  transportDays: number;
} {
  const salary = concepts.find(concept => concept.code === 'base_salary');
  const transport = concepts.find(concept => concept.code === 'transport_assistance');
  const paidByDay = salary?.unit === 'days';
  const salaryDays = paidByDay ? (salary.quantity ?? 0) : 0;
  return {
    salaryDays,
    transportDays: transport
      ? (transport.quantity ?? (paidByDay ? salaryDays : COMMERCIAL_MONTH_DAYS))
      : 0,
  };
}

/** Days paid per employee result in the given revisions. */
export function loadRevisionPayrollDays(
  db: DatabaseInstance,
  tenantId: string,
  revisionIds: readonly string[],
  userIds: readonly string[]
) {
  if (revisionIds.length === 0 || userIds.length === 0) return [];
  const rows = db
    .select({
      revisionId: payrollEmployeeResults.revisionId,
      employeeResultId: payrollEmployeeResults.id,
      userId: payrollEmployeeResults.userId,
      code: payrollConceptLines.code,
      unit: payrollConceptLines.unit,
      quantity: payrollConceptLines.quantity,
    })
    .from(payrollEmployeeResults)
    .innerJoin(
      payrollConceptLines,
      and(
        eq(payrollConceptLines.tenantId, tenantId),
        eq(payrollConceptLines.employeeResultId, payrollEmployeeResults.id),
        eq(payrollConceptLines.category, 'earning'),
        inArray(payrollConceptLines.code, ['base_salary', 'transport_assistance'])
      )
    )
    .where(
      and(
        eq(payrollEmployeeResults.tenantId, tenantId),
        inArray(payrollEmployeeResults.revisionId, [...revisionIds]),
        inArray(payrollEmployeeResults.userId, [...userIds])
      )
    )
    .all();
  const results = new Map<string, typeof rows>();
  for (const row of rows) {
    const concepts = results.get(row.employeeResultId);
    if (concepts) concepts.push(row);
    else results.set(row.employeeResultId, [row]);
  }
  return [...results.values()].map(concepts => ({
    revisionId: concepts[0]!.revisionId,
    userId: concepts[0]!.userId,
    ...payrollDaysFromConcepts(concepts),
  }));
}

/** Frozen profile, contract and review of each employee result in the given revisions. */
export function loadRevisionEvidence(
  db: DatabaseInstance,
  tenantId: string,
  revisionIds: readonly string[]
) {
  if (revisionIds.length === 0) return [];
  return db
    .select({
      revisionId: payrollEmployeeResults.revisionId,
      userId: payrollEmployeeResults.userId,
      sourceSnapshot: payrollEmployeeResults.sourceSnapshot,
      contract: payrollResultSources.sourceSnapshot,
    })
    .from(payrollEmployeeResults)
    .leftJoin(
      payrollResultSources,
      and(
        eq(payrollResultSources.tenantId, tenantId),
        eq(payrollResultSources.employeeResultId, payrollEmployeeResults.id),
        eq(payrollResultSources.kind, 'employment_contract')
      )
    )
    .where(
      and(
        eq(payrollEmployeeResults.tenantId, tenantId),
        inArray(payrollEmployeeResults.revisionId, [...revisionIds])
      )
    )
    .all()
    .map(({ sourceSnapshot, contract, ...row }) => ({
      ...row,
      profile: sourceSnapshot.payrollProfile,
      review: sourceSnapshot.settlementReview,
      contract: parsePayrollContractEvidence(contract)?.terms ?? null,
    }));
}

/** Days other reviewed or approved regular runs already settled in the months the period touches. */
export function loadSettledPayrollDays(
  db: DatabaseInstance,
  tenantId: string,
  scope: { excludeRunId: string; fromDate: string; untilDate: string; userIds: readonly string[] }
): Map<string, SettledPayrollDays[]> {
  const settled = new Map<string, SettledPayrollDays[]>();
  if (scope.userIds.length === 0) return settled;
  // Whole months, not the period dates: periods never overlap, so siblings sit outside them.
  const revisions = db
    .select({
      id: payrollRunRevisions.id,
      fromDate: payrollPeriods.fromDate,
      untilDate: payrollPeriods.untilDate,
    })
    .from(payrollRuns)
    .innerJoin(
      payrollPeriods,
      and(eq(payrollPeriods.tenantId, tenantId), eq(payrollPeriods.id, payrollRuns.periodId))
    )
    .innerJoin(
      payrollRunRevisions,
      and(
        eq(payrollRunRevisions.tenantId, tenantId),
        eq(payrollRunRevisions.runId, payrollRuns.id),
        eq(payrollRunRevisions.revision, payrollRuns.reviewedRevision)
      )
    )
    .where(
      and(
        eq(payrollRuns.tenantId, tenantId),
        eq(payrollRuns.kind, 'regular'),
        inArray(payrollRuns.status, ['reviewed', 'approved']),
        ne(payrollRuns.id, scope.excludeRunId),
        lt(payrollPeriods.fromDate, nextMonthStart(addCalendarDays(scope.untilDate, -1))),
        gt(payrollPeriods.untilDate, monthStart(scope.fromDate))
      )
    )
    .all();
  const periods = new Map(revisions.map(({ id, ...period }) => [id, period]));
  // A run may start before the hire, so its days belong to the employee's window, not the period.
  const windows = new Map<string, { fromDate: string; untilDate: string }>();
  for (const row of loadRevisionEvidence(db, tenantId, [...periods.keys()])) {
    if (!row.profile || !row.contract) continue;
    const window = payrollActiveWindow(periods.get(row.revisionId)!, row.profile, row.contract);
    if (window.activeFrom < window.activeUntil)
      windows.set(`${row.revisionId}/${row.userId}`, {
        fromDate: window.activeFrom,
        untilDate: window.activeUntil,
      });
  }
  for (const row of loadRevisionPayrollDays(db, tenantId, [...periods.keys()], scope.userIds)) {
    const { revisionId, userId, ...days } = row;
    const window = windows.get(`${revisionId}/${userId}`) ?? periods.get(revisionId)!;
    settled.set(userId, [...(settled.get(userId) ?? []), { ...window, ...days }]);
  }
  return settled;
}

/**
 * Dates on day 31 when each employee was hired. A contract that continues another one, by
 * replacement or back to back, is not a hire: its month already counts 30 days. Moving from
 * hourly to monthly pay counts as one, because the hourly contract never paid that day.
 */
export function loadDay31Hires(
  db: DatabaseInstance,
  tenantId: string,
  userIds: readonly string[]
): Map<string, Set<string>> {
  const hires = new Map<string, Set<string>>();
  if (userIds.length === 0) return hires;
  const previous = alias(employmentContracts, 'previous_contract');
  const rows = db
    .select({ userId: employmentContracts.userId, hiredOn: employmentContracts.effectiveFrom })
    .from(employmentContracts)
    .where(
      and(
        eq(employmentContracts.tenantId, tenantId),
        inArray(employmentContracts.userId, [...userIds]),
        isNull(employmentContracts.voidedAt),
        like(employmentContracts.effectiveFrom, '%-31'),
        notExists(
          db
            .select({ id: previous.id })
            .from(previous)
            .where(
              and(
                eq(previous.tenantId, tenantId),
                eq(previous.userId, employmentContracts.userId),
                isNull(previous.voidedAt),
                eq(previous.effectiveUntil, employmentContracts.effectiveFrom),
                or(eq(previous.payBasis, 'monthly'), eq(employmentContracts.payBasis, 'hourly'))
              )
            )
        )
      )
    )
    .all();
  for (const { userId, hiredOn } of rows) {
    hires.set(userId, (hires.get(userId) ?? new Set()).add(hiredOn));
  }
  return hires;
}

/** Salary and transport ceilings for one employee, counting what other runs already settled. */
export function availableDaysByKind(
  window: PayrollDayWindow,
  settled: readonly SettledPayrollDays[],
  day31Hires: ReadonlySet<string> = NO_HIRES
): { maxPayrollDays: number; maxTransportDays: number } {
  return {
    maxPayrollDays: availablePayrollDays(
      window,
      settled.map(prior => ({ ...prior, days: prior.salaryDays })),
      day31Hires
    ),
    maxTransportDays: availablePayrollDays(
      window,
      settled.map(prior => ({ ...prior, days: prior.transportDays })),
      day31Hires
    ),
  };
}
