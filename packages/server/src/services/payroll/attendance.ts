/** Authoritative attendance evidence shared by payroll preparation and calculation. */
import { and, asc, desc, eq, gt, inArray, isNull, lt, or } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  employeeShiftBreaks,
  employeeShiftCorrections,
  employeeShiftReconciliations,
  employeeShifts,
  sites,
  type PayrollAttendanceClassificationSnapshot,
  type PayrollResultSourceKind,
} from '../../db/schema.js';
import { hashCanonicalInput } from '../idempotency/keyHasher.js';
import {
  classifyAttendanceInWindow,
  laborWeekStartDate,
  type OvertimeShiftInput,
} from '../labor/overtime-calculator.js';
import { zonedWallTimeToIso } from '../labor/timezone.js';
import type { ColombiaPrePayrollBlockerCode } from './calculator.js';

export type PayrollAttendanceClassification = PayrollAttendanceClassificationSnapshot;

/** One immutable source waiting for the employee-result identity. */
export interface PayrollPreparedSource {
  kind: PayrollResultSourceKind;
  sourceId: string;
  sourceVersion: number | null;
  sourceDigest: string;
  sourceSnapshot: Record<string, unknown>;
}

/** Effective attendance rows and provenance for one employee and period. */
export interface PayrollPreparedAttendance {
  workedSeconds: number;
  attendanceIds: string[];
  correctionVersions: Record<string, number>;
  contextAttendanceIds: string[];
  contextAttendanceCorrectionVersions: Record<string, number>;
  reconciliationIds: string[];
  sources: PayrollPreparedSource[];
  blockers: ColombiaPrePayrollBlockerCode[];
  classification: PayrollAttendanceClassification | null;
  requiresOvertimeReview: boolean;
  attendanceReviewReasons: ColombiaPrePayrollBlockerCode[];
}

export function payrollPreparedSource(
  kind: PayrollResultSourceKind,
  sourceId: string,
  sourceVersion: number | null,
  sourceSnapshot: Record<string, unknown>
): PayrollPreparedSource {
  return {
    kind,
    sourceId,
    sourceVersion,
    sourceDigest: hashCanonicalInput(sourceSnapshot),
    sourceSnapshot,
  };
}

function durationSeconds(start: string, end: string): number {
  return Math.max(0, Math.floor((Date.parse(end) - Date.parse(start)) / 1_000));
}

function clippedSeconds(
  start: string,
  end: string,
  from: string,
  until: string,
  breaks: readonly { startedAt: string; endedAt: string | null }[]
): { seconds: number; valid: boolean } {
  const effectiveStart = start < from ? from : start;
  const effectiveEnd = end > until ? until : end;
  if (effectiveEnd <= effectiveStart) return { seconds: 0, valid: true };
  const clippedBreaks = breaks
    .map(item => ({
      start: item.startedAt < effectiveStart ? effectiveStart : item.startedAt,
      end: item.endedAt === null || item.endedAt > effectiveEnd ? effectiveEnd : item.endedAt,
      open: item.endedAt === null,
    }))
    .filter(item => item.end > item.start)
    .sort((left, right) => left.start.localeCompare(right.start));
  let previousEnd: string | null = null;
  let breakSeconds = 0;
  for (const item of clippedBreaks) {
    if (item.open || (previousEnd !== null && item.start < previousEnd)) {
      return { seconds: 0, valid: false };
    }
    previousEnd = item.end;
    breakSeconds += durationSeconds(item.start, item.end);
  }
  const elapsed = durationSeconds(effectiveStart, effectiveEnd);
  return breakSeconds <= elapsed
    ? { seconds: elapsed - breakSeconds, valid: true }
    : { seconds: 0, valid: false };
}

export interface PayrollAttendanceWindow {
  userId: string;
  from: string;
  until: string;
  activeFromDate: string;
  timeZone: string;
  firstDayOfWeek: number;
}

const MAX_EMPLOYEES = 500;
const MAX_EVIDENCE_ROWS = 25_000;
const SQL_CHUNK_SIZE = 800;

function chunks<T>(items: readonly T[], size: number): T[][] {
  const result: T[][] = [];
  for (let index = 0; index < items.length; index += size) {
    result.push(items.slice(index, index + size));
  }
  return result;
}

/** Resolve corrected, clipped attendance in bounded bulk queries for one whole payroll run. */
export function loadPayrollAttendanceForUsers(
  db: DatabaseInstance,
  tenantId: string,
  windows: readonly PayrollAttendanceWindow[],
  options?: { maxEvidenceRows?: number }
): Map<string, PayrollPreparedAttendance> {
  const maxEvidenceRows = Math.max(
    1,
    Math.min(options?.maxEvidenceRows ?? MAX_EVIDENCE_ROWS, MAX_EVIDENCE_ROWS)
  );
  if (windows.length > MAX_EMPLOYEES) throw new RangeError('Payroll attendance employee limit');
  const windowsByUser = new Map<string, PayrollAttendanceWindow>();
  for (const window of windows) {
    if (windowsByUser.has(window.userId) || window.from >= window.until) {
      throw new RangeError('Invalid payroll attendance window');
    }
    windowsByUser.set(window.userId, window);
  }
  if (windows.length === 0) return new Map();
  const userIds = [...windowsByUser.keys()];
  const contextFromByUser = new Map<string, string>();
  for (const window of windows) {
    const laborWeekStart = zonedWallTimeToIso(
      laborWeekStartDate(window.activeFromDate, window.firstDayOfWeek),
      '00:00',
      window.timeZone
    );
    contextFromByUser.set(
      window.userId,
      laborWeekStart < window.from ? laborWeekStart : window.from
    );
  }
  const minWindowFrom = windows.map(window => window.from).sort()[0]!;
  const minContextFrom = [...contextFromByUser.values()].sort()[0]!;
  const until = windows
    .map(window => window.until)
    .sort()
    .at(-1)!;
  const rawCandidates = db
    .select({ id: employeeShifts.id })
    .from(employeeShifts)
    .innerJoin(sites, and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, tenantId)))
    .where(
      and(
        eq(employeeShifts.tenantId, tenantId),
        inArray(employeeShifts.userId, userIds),
        lt(employeeShifts.clockedInAt, until),
        or(isNull(employeeShifts.clockedOutAt), gt(employeeShifts.clockedOutAt, minContextFrom))
      )
    )
    .orderBy(asc(employeeShifts.clockedInAt), asc(employeeShifts.id))
    .limit(maxEvidenceRows + 1)
    .all();
  const correctionCandidates = db
    .select({ id: employeeShiftCorrections.employeeShiftId })
    .from(employeeShiftCorrections)
    .innerJoin(
      employeeShifts,
      and(
        eq(employeeShiftCorrections.employeeShiftId, employeeShifts.id),
        eq(employeeShifts.tenantId, tenantId),
        inArray(employeeShifts.userId, userIds)
      )
    )
    .innerJoin(sites, and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, tenantId)))
    .where(
      and(
        eq(employeeShiftCorrections.tenantId, tenantId),
        lt(employeeShiftCorrections.clockedInAt, until),
        gt(employeeShiftCorrections.clockedOutAt, minContextFrom)
      )
    )
    .orderBy(
      asc(employeeShiftCorrections.employeeShiftId),
      desc(employeeShiftCorrections.version),
      asc(employeeShiftCorrections.id)
    )
    .limit(maxEvidenceRows + 1)
    .all();
  let evidenceLimitExceeded =
    rawCandidates.length > maxEvidenceRows || correctionCandidates.length > maxEvidenceRows;
  const candidateIds = new Set([
    ...rawCandidates.map(row => row.id),
    ...correctionCandidates.map(row => row.id),
  ]);
  if (candidateIds.size > maxEvidenceRows) evidenceLimitExceeded = true;
  const ids = [...candidateIds].sort().slice(0, maxEvidenceRows);
  const rows: Array<typeof employeeShifts.$inferSelect> = [];
  const corrections: Array<typeof employeeShiftCorrections.$inferSelect> = [];
  const rawBreaks: Array<typeof employeeShiftBreaks.$inferSelect> = [];
  for (const idChunk of chunks(ids, SQL_CHUNK_SIZE)) {
    rows.push(
      ...db
        .select()
        .from(employeeShifts)
        .where(and(eq(employeeShifts.tenantId, tenantId), inArray(employeeShifts.id, idChunk)))
        .orderBy(asc(employeeShifts.clockedInAt), asc(employeeShifts.id))
        .all()
    );
    if (corrections.length <= maxEvidenceRows) {
      corrections.push(
        ...db
          .select()
          .from(employeeShiftCorrections)
          .where(
            and(
              eq(employeeShiftCorrections.tenantId, tenantId),
              inArray(employeeShiftCorrections.employeeShiftId, idChunk)
            )
          )
          .orderBy(
            asc(employeeShiftCorrections.employeeShiftId),
            desc(employeeShiftCorrections.version)
          )
          .limit(maxEvidenceRows - corrections.length + 1)
          .all()
      );
    }
    if (rawBreaks.length <= maxEvidenceRows) {
      rawBreaks.push(
        ...db
          .select()
          .from(employeeShiftBreaks)
          .where(
            and(
              eq(employeeShiftBreaks.tenantId, tenantId),
              inArray(employeeShiftBreaks.employeeShiftId, idChunk)
            )
          )
          .orderBy(asc(employeeShiftBreaks.startedAt), asc(employeeShiftBreaks.id))
          .limit(maxEvidenceRows - rawBreaks.length + 1)
          .all()
      );
    }
  }
  if (corrections.length > maxEvidenceRows || rawBreaks.length > maxEvidenceRows) {
    evidenceLimitExceeded = true;
    corrections.length = Math.min(corrections.length, maxEvidenceRows);
    rawBreaks.length = Math.min(rawBreaks.length, maxEvidenceRows);
  }
  rows.sort(
    (left, right) =>
      left.clockedInAt.localeCompare(right.clockedInAt) || left.id.localeCompare(right.id)
  );
  corrections.sort(
    (left, right) =>
      left.employeeShiftId.localeCompare(right.employeeShiftId) || right.version - left.version
  );
  rawBreaks.sort(
    (left, right) =>
      left.startedAt.localeCompare(right.startedAt) || left.id.localeCompare(right.id)
  );
  const reconciliationRows = db
    .select()
    .from(employeeShiftReconciliations)
    .innerJoin(
      sites,
      and(eq(employeeShiftReconciliations.siteId, sites.id), eq(sites.tenantId, tenantId))
    )
    .where(
      and(
        eq(employeeShiftReconciliations.tenantId, tenantId),
        inArray(employeeShiftReconciliations.userId, userIds),
        lt(employeeShiftReconciliations.plannedStartsAt, until),
        gt(employeeShiftReconciliations.plannedEndsAt, minWindowFrom)
      )
    )
    .orderBy(
      asc(employeeShiftReconciliations.plannedStartsAt),
      asc(employeeShiftReconciliations.id)
    )
    .limit(maxEvidenceRows + 1)
    .all();
  if (reconciliationRows.length > maxEvidenceRows) evidenceLimitExceeded = true;
  const reconciliations = reconciliationRows
    .slice(0, maxEvidenceRows)
    .map(row => row.employee_shift_reconciliations)
    .sort(
      (left, right) =>
        left.plannedStartsAt.localeCompare(right.plannedStartsAt) || left.id.localeCompare(right.id)
    );

  const rowsByUser = new Map<string, typeof rows>();
  for (const row of rows) rowsByUser.set(row.userId, [...(rowsByUser.get(row.userId) ?? []), row]);
  const latestCorrection = new Map<string, (typeof corrections)[number]>();
  for (const correction of corrections) {
    const previous = latestCorrection.get(correction.employeeShiftId);
    if (!previous || correction.version > previous.version) {
      latestCorrection.set(correction.employeeShiftId, correction);
    }
  }
  const breaksByShift = new Map<string, typeof rawBreaks>();
  for (const item of rawBreaks) {
    breaksByShift.set(item.employeeShiftId, [
      ...(breaksByShift.get(item.employeeShiftId) ?? []),
      item,
    ]);
  }
  const reconciliationsByUser = new Map<string, typeof reconciliations>();
  for (const row of reconciliations) {
    reconciliationsByUser.set(row.userId, [...(reconciliationsByUser.get(row.userId) ?? []), row]);
  }

  const result = new Map<string, PayrollPreparedAttendance>();
  for (const window of windows) {
    const contextFrom = contextFromByUser.get(window.userId)!;
    const sources: PayrollPreparedSource[] = [];
    const attendanceIds: string[] = [];
    const correctionVersions: Record<string, number> = {};
    const blockers = new Set<ColombiaPrePayrollBlockerCode>();
    const effectiveIntervals: Array<{ start: string; end: string }> = [];
    const contextIntervals: Array<{ start: string; end: string }> = [];
    const inWindowClosedShifts: OvertimeShiftInput[] = [];
    const contextOnlyShifts: OvertimeShiftInput[] = [];
    const contextAttendanceIds: string[] = [];
    const contextAttendanceCorrectionVersions: Record<string, number> = {};
    let hasInWindowShift = false;
    if (evidenceLimitExceeded) blockers.add('attendance_evidence_limit_exceeded');
    let workedSeconds = 0;

    type ContextCandidate = {
      row: (typeof rows)[number];
      correction: (typeof corrections)[number] | undefined;
      effectiveStart: string;
      effectiveEnd: string;
      effectiveBreaks: readonly { startedAt: string; endedAt: string | null }[];
    };
    const contextCandidates: ContextCandidate[] = [];
    const inWindowClosedCandidates: ContextCandidate[] = [];

    for (const row of rowsByUser.get(window.userId) ?? []) {
      const correction = latestCorrection.get(row.id);
      const effectiveStart = correction?.clockedInAt ?? row.clockedInAt;
      const effectiveEnd = correction?.clockedOutAt ?? row.clockedOutAt;
      const rawBreakRows = breaksByShift.get(row.id) ?? [];
      const effectiveBreaks = correction?.breaks ?? rawBreakRows;

      // In-window shifts include any open shift starting before window.until (fail closed).
      if (effectiveStart < window.until && (effectiveEnd === null || effectiveEnd > window.from)) {
        hasInWindowShift = true;
        attendanceIds.push(row.id);
        sources.push(
          payrollPreparedSource('attendance', row.id, null, {
            id: row.id,
            userId: row.userId,
            siteId: row.siteId,
            clockedInAt: row.clockedInAt,
            clockedOutAt: row.clockedOutAt,
            breaks: rawBreakRows.map(item => ({
              id: item.id,
              startedAt: item.startedAt,
              endedAt: item.endedAt,
            })),
            createdAt: row.createdAt,
            updatedAt: row.updatedAt,
          })
        );
        if (correction) {
          correctionVersions[row.id] = correction.version;
          sources.push(
            payrollPreparedSource('attendance_correction', correction.id, correction.version, {
              id: correction.id,
              employeeShiftId: correction.employeeShiftId,
              version: correction.version,
              clockedInAt: correction.clockedInAt,
              clockedOutAt: correction.clockedOutAt,
              breaks: correction.breaks,
              reason: correction.reason,
              createdByUserId: correction.createdByUserId,
              createdAt: correction.createdAt,
            })
          );
        }
        if (effectiveEnd === null) {
          blockers.add('attendance_evidence_incomplete');
          continue;
        }
        const clipped = clippedSeconds(
          effectiveStart,
          effectiveEnd,
          window.from,
          window.until,
          effectiveBreaks
        );
        if (!clipped.valid) {
          blockers.add('attendance_evidence_incomplete');
          continue;
        }
        effectiveIntervals.push({
          start: effectiveStart < window.from ? window.from : effectiveStart,
          end: effectiveEnd > window.until ? window.until : effectiveEnd,
        });
        inWindowClosedCandidates.push({
          row,
          correction,
          effectiveStart,
          effectiveEnd,
          effectiveBreaks,
        });
        const next = workedSeconds + clipped.seconds;
        if (!Number.isSafeInteger(next)) {
          blockers.add('money_range_exceeded');
          continue;
        }
        workedSeconds = next;
      } else if (
        effectiveEnd !== null &&
        effectiveEnd <= window.from &&
        effectiveEnd > contextFrom
      ) {
        contextCandidates.push({
          row,
          correction,
          effectiveStart,
          effectiveEnd,
          effectiveBreaks,
        });
      }
    }

    effectiveIntervals.sort((left, right) => left.start.localeCompare(right.start));
    for (let index = 1; index < effectiveIntervals.length; index += 1) {
      if (effectiveIntervals[index]!.start < effectiveIntervals[index - 1]!.end) {
        blockers.add('attendance_evidence_overlaps');
        break;
      }
    }

    let classification: PayrollAttendanceClassification | null = null;
    let requiresOvertimeReview = false;
    if (!hasInWindowShift) {
      if (blockers.size === 0) {
        classification = {
          regularSeconds: 0,
          overtimeSeconds: 0,
          dayOvertimeSeconds: 0,
          nightOvertimeSeconds: 0,
          ordinaryNightSeconds: 0,
          sundaySeconds: 0,
          holidaySeconds: 0,
          contextAttendanceIds: [],
          contextAttendanceCorrectionVersions: {},
          overtimePolicyIds: [],
          firstDayOfWeek: window.firstDayOfWeek,
        };
      }
    } else {
      for (const candidate of contextCandidates) {
        contextAttendanceIds.push(candidate.row.id);
        if (candidate.correction) {
          contextAttendanceCorrectionVersions[candidate.row.id] = candidate.correction.version;
        }
      }
      // Validate pre-period context shifts and pre-period portions of crossing shifts.
      for (const candidate of [...contextCandidates, ...inWindowClosedCandidates]) {
        const contextCheck = clippedSeconds(
          candidate.effectiveStart,
          candidate.effectiveEnd,
          contextFrom,
          window.until,
          candidate.effectiveBreaks
        );
        if (!contextCheck.valid) {
          blockers.add('attendance_evidence_incomplete');
          continue;
        }
        const clippedStart =
          candidate.effectiveStart < contextFrom ? contextFrom : candidate.effectiveStart;
        const clippedEnd =
          candidate.effectiveEnd > window.until ? window.until : candidate.effectiveEnd;
        if (clippedEnd > clippedStart) {
          contextIntervals.push({ start: clippedStart, end: clippedEnd });
        }
      }
      contextIntervals.sort((left, right) => left.start.localeCompare(right.start));
      for (let index = 1; index < contextIntervals.length; index += 1) {
        if (contextIntervals[index]!.start < contextIntervals[index - 1]!.end) {
          blockers.add('attendance_evidence_overlaps');
          break;
        }
      }

      if (blockers.size === 0) {
        for (const candidate of contextCandidates) {
          contextOnlyShifts.push({
            id: candidate.row.id,
            userId: candidate.row.userId,
            startedAt: candidate.effectiveStart,
            endedAt: candidate.effectiveEnd,
            breaks: candidate.effectiveBreaks.map(item => ({
              startedAt: item.startedAt,
              endedAt: item.endedAt,
            })),
          });
        }
        for (const candidate of inWindowClosedCandidates) {
          inWindowClosedShifts.push({
            id: candidate.row.id,
            userId: candidate.row.userId,
            startedAt: candidate.effectiveStart,
            endedAt: candidate.effectiveEnd,
            breaks: candidate.effectiveBreaks.map(item => ({
              startedAt: item.startedAt,
              endedAt: item.endedAt,
            })),
          });
        }
        const classified = classifyAttendanceInWindow({
          countryCode: 'CO',
          timeZone: window.timeZone,
          firstDayOfWeek: window.firstDayOfWeek,
          windowFrom: window.from,
          windowUntil: window.until,
          shifts: [...contextOnlyShifts, ...inWindowClosedShifts],
        });
        classification = {
          regularSeconds: classified.regularSeconds,
          overtimeSeconds: classified.overtimeSeconds,
          dayOvertimeSeconds: classified.dayOvertimeSeconds,
          nightOvertimeSeconds: classified.nightOvertimeSeconds,
          ordinaryNightSeconds: classified.ordinaryNightSeconds,
          sundaySeconds: classified.sundaySeconds,
          holidaySeconds: classified.holidaySeconds,
          contextAttendanceIds,
          contextAttendanceCorrectionVersions,
          overtimePolicyIds: classified.policyIds,
          firstDayOfWeek: window.firstDayOfWeek,
        };
        requiresOvertimeReview =
          classified.overtimeSeconds > 0 || classified.ordinaryNightSeconds > 0;
      }
    }

    const employeeReconciliations = (reconciliationsByUser.get(window.userId) ?? []).filter(
      row => row.plannedStartsAt < window.until && row.plannedEndsAt > window.from
    );
    for (const row of employeeReconciliations) {
      sources.push(
        payrollPreparedSource('reconciliation', row.id, row.version, {
          id: row.id,
          scheduledShiftId: row.scheduledShiftId,
          employeeShiftId: row.employeeShiftId,
          outcome: row.outcome,
          scheduledShiftVersion: row.scheduledShiftVersion,
          userId: row.userId,
          siteId: row.siteId,
          plannedStartsAt: row.plannedStartsAt,
          plannedEndsAt: row.plannedEndsAt,
          plannedTimeZone: row.plannedTimeZone,
          version: row.version,
        })
      );
    }
    result.set(window.userId, {
      workedSeconds,
      attendanceIds,
      correctionVersions,
      contextAttendanceIds,
      contextAttendanceCorrectionVersions,
      reconciliationIds: employeeReconciliations.map(row => row.id),
      sources,
      blockers: [...blockers].sort(),
      classification,
      requiresOvertimeReview,
      attendanceReviewReasons: [],
    });
  }
  return result;
}
