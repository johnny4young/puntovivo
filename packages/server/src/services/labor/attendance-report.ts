import type { UserRole } from '@puntovivo/shared/roles';
import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { sites, users } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import type {
  ExportEmployeeAttendanceInput,
  ListEmployeeAttendanceInput,
} from '../../trpc/schemas/employeeShifts.js';
import { resolveTenantLocale } from '../tenant-locale.js';
import { loadEffectiveAttendanceRows } from './attendance-evidence.js';
import { measureAttendanceForWindow } from './attendance-window.js';
import { managerCanTarget, MAX_LIST_DAYS } from './scheduled-shift-policy.js';
import {
  calculateOvertime,
  laborWeekStartDate,
  type OvertimeShiftAllocation,
  type OvertimeShiftInput,
} from './overtime-calculator.js';
import {
  isOvertimeCountry,
  resolveOvertimePolicy,
  type OvertimePolicyProfile,
} from './overtime-policy.js';
import { addCalendarDays, zonedWallTimeToIso } from './timezone.js';

function assertAttendanceRange(fromDate: string, toDate: string): void {
  try {
    if (addCalendarDays(fromDate, 0) !== fromDate || addCalendarDays(toDate, 0) !== toDate) {
      throw new Error('Non-canonical date');
    }
  } catch {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID',
      message: 'The attendance date range is invalid.',
    });
  }
  if (toDate <= fromDate || addCalendarDays(fromDate, MAX_LIST_DAYS) < toDate) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID',
      message: `Attendance ranges must span 1 to ${MAX_LIST_DAYS} days.`,
    });
  }
}

async function assertAttendanceFilters(
  db: DatabaseInstance,
  tenantId: string,
  actorRole: UserRole,
  input: Pick<ListEmployeeAttendanceInput, 'siteId' | 'userId'>
) {
  if (input.siteId) {
    const site = await db
      .select({ id: sites.id })
      .from(sites)
      .where(and(eq(sites.id, input.siteId), eq(sites.tenantId, tenantId)))
      .get();
    if (!site) {
      throwServerError({
        trpcCode: 'NOT_FOUND',
        errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_SITE_NOT_FOUND',
        message: 'The attendance site was not found.',
      });
    }
  }
  if (input.userId) {
    const employee = await db
      .select({ id: users.id, role: users.role })
      .from(users)
      .where(and(eq(users.id, input.userId), eq(users.tenantId, tenantId)))
      .get();
    if (!employee || !managerCanTarget(actorRole, employee.role)) {
      throwServerError({
        trpcCode: 'NOT_FOUND',
        errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_EMPLOYEE_NOT_FOUND',
        message: 'The attendance employee was not found.',
      });
    }
  }
}

function truncateToWholeSecond(iso: string): string {
  return new Date(Math.floor(Date.parse(iso) / 1_000) * 1_000).toISOString();
}

function profilesInRange(
  countryCode: string,
  fromDate: string,
  toDate: string
): OvertimePolicyProfile[] {
  const profiles = new Map<string, OvertimePolicyProfile>();
  for (let date = fromDate; date < toDate; date = addCalendarDays(date, 1)) {
    const profile = resolveOvertimePolicy(countryCode, date);
    if (profile) profiles.set(profile.id, profile);
  }
  return [...profiles.values()];
}

async function buildEmployeeAttendanceReport(
  db: DatabaseInstance,
  tenantId: string,
  actorRole: UserRole,
  input: ExportEmployeeAttendanceInput,
  pagination: { page: number; perPage: number } | null
) {
  assertAttendanceRange(input.fromDate, input.toDate);
  await assertAttendanceFilters(db, tenantId, actorRole, input);
  const locale = await resolveTenantLocale(db, tenantId);
  const generatedAt = new Date().toISOString();
  const normalizedGeneratedAt = truncateToWholeSecond(generatedAt);
  const from = zonedWallTimeToIso(input.fromDate, '00:00', locale.timezone);
  const to = zonedWallTimeToIso(input.toDate, '00:00', locale.timezone);
  const fromMs = Date.parse(from);
  const generatedAtMs = Date.parse(generatedAt);
  const loadedRows = await loadEffectiveAttendanceRows(db, tenantId, actorRole, {
    from,
    to,
    ...(input.siteId ? { siteId: input.siteId } : {}),
    ...(input.userId ? { userId: input.userId } : {}),
  });
  // Exclude active shifts started earlier that have not yet reached a future queried period.
  const effectiveRows = loadedRows.filter(
    row =>
      !(
        row.clockedOutAt === null &&
        Date.parse(row.clockedInAt) < fromMs &&
        generatedAtMs <= fromMs
      )
  );
  const total = effectiveRows.length;
  const rows = pagination
    ? effectiveRows.slice(
        (pagination.page - 1) * pagination.perPage,
        pagination.page * pagination.perPage
      )
    : effectiveRows;

  const visibleUserIds = [...new Set(rows.map(row => row.userId))];
  const overtimeCountry = isOvertimeCountry(locale.countryCode) ? locale.countryCode : null;
  const supportedCountry = overtimeCountry !== null;
  const calculationFromDate = laborWeekStartDate(input.fromDate, locale.firstDayOfWeek);
  const calculationToDate = addCalendarDays(
    laborWeekStartDate(addCalendarDays(input.toDate, -1), locale.firstDayOfWeek),
    7
  );
  const calculationFrom = zonedWallTimeToIso(calculationFromDate, '00:00', locale.timezone);
  const calculationTo = zonedWallTimeToIso(calculationToDate, '00:00', locale.timezone);
  const calculationFromMs = Date.parse(calculationFrom);
  const calculationToMs = Date.parse(calculationTo);
  const calculationRows =
    supportedCountry && visibleUserIds.length > 0
      ? await loadEffectiveAttendanceRows(db, tenantId, actorRole, {
          from: calculationFrom,
          to: calculationTo,
          userIds: visibleUserIds,
        })
      : [];

  // Truncate calculation inputs once to whole seconds so workedSeconds and overtime buckets match.
  const overtimeShifts: OvertimeShiftInput[] = calculationRows.map(row => {
    const startMs = Math.max(Date.parse(truncateToWholeSecond(row.clockedInAt)), calculationFromMs);
    const observedEnd = truncateToWholeSecond(row.clockedOutAt ?? normalizedGeneratedAt);
    const endMs = Math.min(Date.parse(observedEnd), calculationToMs);
    return {
      id: row.id,
      userId: row.userId,
      startedAt: new Date(startMs).toISOString(),
      endedAt: new Date(Math.max(startMs, endMs)).toISOString(),
      breaks: row.breaks.map(item => ({
        startedAt: truncateToWholeSecond(item.startedAt),
        endedAt: item.endedAt ? truncateToWholeSecond(item.endedAt) : null,
      })),
    };
  });
  const overtimeByShift = overtimeCountry
    ? calculateOvertime({
        countryCode: overtimeCountry,
        timeZone: locale.timezone,
        firstDayOfWeek: locale.firstDayOfWeek,
        shifts: overtimeShifts,
        reportWindow: { from, to },
      })
    : new Map<string, OvertimeShiftAllocation>();
  const policyProfiles = profilesInRange(
    locale.countryCode,
    calculationFromDate,
    calculationToDate
  );
  return {
    timeZone: locale.timezone,
    generatedAt,
    overtimePolicy: {
      supported: supportedCountry,
      countryCode: locale.countryCode,
      calculationFromDate,
      calculationToDate,
      profiles: policyProfiles.map(profile => ({
        id: profile.id,
        effectiveFrom: profile.effectiveFrom === '0001-01-01' ? null : profile.effectiveFrom,
        weeklyRegularSeconds: profile.weeklyRegularSeconds,
        dailyRegularSeconds: profile.dailyRegularSeconds,
      })),
      limitations: [...new Set(policyProfiles.flatMap(profile => profile.limitations))],
      sourceUrls: [...new Set(policyProfiles.flatMap(profile => profile.sourceUrls))],
    },
    ...(pagination ? { page: pagination.page, perPage: pagination.perPage } : {}),
    total,
    rows: rows.map(row => {
      const measured = measureAttendanceForWindow({
        clockedInAt: truncateToWholeSecond(row.clockedInAt),
        clockedOutAt: row.clockedOutAt ? truncateToWholeSecond(row.clockedOutAt) : null,
        breaks: row.breaks.map(breakRow => ({
          startedAt: truncateToWholeSecond(breakRow.startedAt),
          endedAt: breakRow.endedAt ? truncateToWholeSecond(breakRow.endedAt) : null,
        })),
        windowStart: from,
        windowEnd: to,
        observedAt: normalizedGeneratedAt,
      });
      return {
        ...row,
        status: row.clockedOutAt ? ('closed' as const) : ('active' as const),
        elapsedSeconds: measured.elapsedSeconds,
        breakSeconds: measured.breakSeconds,
        workedSeconds: measured.workedSeconds,
        totalElapsedSeconds: measured.totalElapsedSeconds,
        totalBreakSeconds: measured.totalBreakSeconds,
        totalWorkedSeconds: measured.totalWorkedSeconds,
        clipped: measured.clipped,
        overtime: overtimeByShift.get(row.id) ?? null,
      };
    }),
  };
}

/** effective attendance evidence with country overtime classification. */
export async function listEmployeeAttendance(
  db: DatabaseInstance,
  tenantId: string,
  actorRole: UserRole,
  input: ListEmployeeAttendanceInput
) {
  return buildEmployeeAttendanceReport(db, tenantId, actorRole, input, {
    page: input.page,
    perPage: input.perPage,
  });
}

/**
 * one complete, 31-day-bounded evidence snapshot for browser-side
 * CSV/XLSX construction. The server owns filtering, role visibility, timezone,
 * corrections, and overtime; the renderer only serializes these canonical rows.
 */
export async function exportEmployeeAttendance(
  db: DatabaseInstance,
  tenantId: string,
  actorRole: UserRole,
  input: ExportEmployeeAttendanceInput
) {
  return buildEmployeeAttendanceReport(db, tenantId, actorRole, input, null);
}
