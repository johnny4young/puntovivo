import type { UserRole } from '@puntovivo/shared/roles';
import { and, asc, desc, eq, gt, inArray, isNull, lt, ne, or } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  employeeShiftBreaks,
  employeeShiftCorrections,
  employeeShifts,
  sites,
  users,
  type EmployeeShiftCorrectionBreak,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import type {
  CreateEmployeeAttendanceCorrectionInput,
  ListEmployeeAttendanceCorrectionsInput,
} from '../../trpc/schemas/employeeShifts.js';
import { writeAuditLog } from '../audit-logs.js';
import { resolveTenantLocale } from '../tenant-locale.js';
import { managerCanTarget, MAX_SHIFT_DURATION_MS } from './scheduled-shift-policy.js';
import { wallTimeInTimeZone, zonedWallTimeCandidatesToIso } from './timezone.js';

interface CorrectionActor {
  id: string;
  role: UserRole;
}

export type AttendanceCorrectionPermission =
  'allowed' | 'sole_admin_self' | 'self_forbidden' | 'not_found';

interface CorrectionCommandContext {
  db: DatabaseInstance;
  tenantId: string;
  actor: CorrectionActor;
  operationId: string;
  now?: () => Date;
}

export function hasOtherActiveAdmin(
  db: DatabaseInstance,
  tenantId: string,
  actorId: string
): boolean {
  return (
    db
      .select({ id: users.id })
      .from(users)
      .where(
        and(
          eq(users.tenantId, tenantId),
          eq(users.role, 'admin'),
          eq(users.isActive, true),
          ne(users.id, actorId)
        )
      )
      .get() !== undefined
  );
}

/**
 * Segregation-of-duties rule for attendance corrections.
 * Only a sole active admin in the tenant may self-correct (managers cannot target admins).
 */
export function resolveAttendanceCorrectionPermission(args: {
  actor: CorrectionActor;
  targetUserId: string;
  targetUserRole: UserRole;
  hasOtherActiveAdmin: boolean;
}): AttendanceCorrectionPermission {
  if (!managerCanTarget(args.actor.role, args.targetUserRole)) return 'not_found';
  if (args.targetUserId !== args.actor.id) return 'allowed';
  if (args.actor.role === 'admin' && !args.hasOtherActiveAdmin) return 'sole_admin_self';
  return 'self_forbidden';
}

const shiftSelection = {
  id: employeeShifts.id,
  userId: employeeShifts.userId,
  userName: users.name,
  userRole: users.role,
  siteId: employeeShifts.siteId,
  siteName: sites.name,
  clockedInAt: employeeShifts.clockedInAt,
  clockedOutAt: employeeShifts.clockedOutAt,
} as const;

function throwCorrectionNotFound(): never {
  throwServerError({
    trpcCode: 'NOT_FOUND',
    errorCode: 'EMPLOYEE_SHIFT_CORRECTION_NOT_FOUND',
    message: 'The attendance shift is not available for correction.',
  });
}

function getManageableShift(
  db: DatabaseInstance,
  tenantId: string,
  actorRole: UserRole,
  shiftId: string
) {
  const row = db
    .select(shiftSelection)
    .from(employeeShifts)
    .innerJoin(users, and(eq(employeeShifts.userId, users.id), eq(users.tenantId, tenantId)))
    .innerJoin(sites, and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, tenantId)))
    .where(and(eq(employeeShifts.id, shiftId), eq(employeeShifts.tenantId, tenantId)))
    .get();
  if (!row || !managerCanTarget(actorRole, row.userRole)) throwCorrectionNotFound();
  return row;
}

function latestCorrection(db: DatabaseInstance, tenantId: string, shiftId: string) {
  return db
    .select({
      id: employeeShiftCorrections.id,
      version: employeeShiftCorrections.version,
      clockedInAt: employeeShiftCorrections.clockedInAt,
      clockedOutAt: employeeShiftCorrections.clockedOutAt,
      breaks: employeeShiftCorrections.breaks,
      reason: employeeShiftCorrections.reason,
      createdByUserId: employeeShiftCorrections.createdByUserId,
      createdAt: employeeShiftCorrections.createdAt,
    })
    .from(employeeShiftCorrections)
    .where(
      and(
        eq(employeeShiftCorrections.tenantId, tenantId),
        eq(employeeShiftCorrections.employeeShiftId, shiftId)
      )
    )
    .orderBy(desc(employeeShiftCorrections.version))
    .get();
}

function rawBreaks(db: DatabaseInstance, tenantId: string, shiftId: string) {
  return db
    .select({
      id: employeeShiftBreaks.id,
      startedAt: employeeShiftBreaks.startedAt,
      endedAt: employeeShiftBreaks.endedAt,
    })
    .from(employeeShiftBreaks)
    .where(
      and(
        eq(employeeShiftBreaks.tenantId, tenantId),
        eq(employeeShiftBreaks.employeeShiftId, shiftId)
      )
    )
    .orderBy(asc(employeeShiftBreaks.startedAt), asc(employeeShiftBreaks.id))
    .all();
}

function throwStaleCorrection(suppliedVersion: number): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'STALE_VERSION',
    message: `Stale attendance correction version: expected ${suppliedVersion}.`,
    details: { entity: 'employeeShiftCorrection', suppliedVersion },
  });
}

const ONE_DAY_MS = 24 * 60 * 60_000;

function sameUtcMinute(leftMs: number, rightMs: number): boolean {
  return (
    Number.isFinite(leftMs) &&
    Number.isFinite(rightMs) &&
    Math.floor(leftMs / 60_000) === Math.floor(rightMs / 60_000)
  );
}

function matchesExistingWallTime(
  existingIso: string | undefined,
  date: string,
  time: string,
  timeZone: string
): existingIso is string {
  if (!existingIso || !Number.isFinite(Date.parse(existingIso))) return false;
  const existingWall = wallTimeInTimeZone(existingIso, timeZone);
  return existingWall.date === date && existingWall.time === time;
}

function utcOffsetMsAt(instantMs: number, timeZone: string): number {
  const wall = wallTimeInTimeZone(new Date(instantMs).toISOString(), timeZone);
  const [year, month, day] = wall.date.split('-').map(Number);
  const [hour, minute] = wall.time.split(':').map(Number);
  const wallMinuteMs = Date.UTC(year!, month! - 1, day!, hour!, minute!);
  return wallMinuteMs - Math.floor(instantMs / 60_000) * 60_000;
}

/**
 * When a repeated DST fall-back minute yields multiple valid UTC candidates, keep
 * the existing endpoint's offset if the edit stays within 24 hours.
 */
function pickMatchingOffsetCandidate(
  candidates: ReadonlyArray<string>,
  timeZone: string,
  existingIso: string | undefined
): string | undefined {
  if (candidates.length <= 1 || !existingIso) return undefined;
  const existingMs = Date.parse(existingIso);
  if (!Number.isFinite(existingMs)) return undefined;
  const existingOffset = utcOffsetMsAt(existingMs, timeZone);
  return candidates.find(candidate => {
    const candidateMs = Date.parse(candidate);
    return (
      Math.abs(candidateMs - existingMs) <= ONE_DAY_MS &&
      utcOffsetMsAt(candidateMs, timeZone) === existingOffset
    );
  });
}

function pickStartCandidate(
  candidates: ReadonlyArray<string>,
  timeZone: string,
  existingStartIso: string | undefined,
  endDate: string,
  endTime: string,
  existingEndIso: string | undefined
): string | undefined {
  const matched = pickMatchingOffsetCandidate(candidates, timeZone, existingStartIso);
  if (!matched) return candidates[0];
  if (matchesExistingWallTime(existingEndIso, endDate, endTime, timeZone)) return matched;
  const endCandidates = zonedWallTimeCandidatesToIso(endDate, endTime, timeZone);
  const maxEndMs = Math.max(...endCandidates.map(candidate => Date.parse(candidate)));
  return Date.parse(matched) < maxEndMs ? matched : candidates[0];
}

/**
 * Match untouched HH:mm inputs against the stored instant in tenant local time
 * before converting, so repeated DST fall-back hours and sub-minute seconds stay intact.
 */
function resolveEndpointInstant(
  date: string,
  time: string,
  timeZone: string,
  existingIso: string | undefined,
  pickCandidate?: (candidates: ReadonlyArray<string>) => string | undefined
): { iso: string; preserved: boolean } {
  if (matchesExistingWallTime(existingIso, date, time, timeZone)) {
    return { iso: existingIso, preserved: true };
  }
  const candidates = zonedWallTimeCandidatesToIso(date, time, timeZone);
  return { iso: pickCandidate?.(candidates) ?? candidates[0]!, preserved: false };
}

function resolveWindow(
  input: Pick<
    CreateEmployeeAttendanceCorrectionInput,
    'startDate' | 'startTime' | 'endDate' | 'endTime'
  >,
  timeZone: string,
  existingWindow: { clockedInAt: string; clockedOutAt: string }
) {
  try {
    const start = resolveEndpointInstant(
      input.startDate,
      input.startTime,
      timeZone,
      existingWindow.clockedInAt,
      candidates =>
        pickStartCandidate(
          candidates,
          timeZone,
          existingWindow.clockedInAt,
          input.endDate,
          input.endTime,
          existingWindow.clockedOutAt
        )
    );
    const startMs = Date.parse(start.iso);
    const end = resolveEndpointInstant(
      input.endDate,
      input.endTime,
      timeZone,
      existingWindow.clockedOutAt,
      candidates => {
        const afterStart = candidates.filter(candidate => Date.parse(candidate) > startMs);
        return (
          pickMatchingOffsetCandidate(afterStart, timeZone, existingWindow.clockedOutAt) ??
          afterStart[0]
        );
      }
    );
    const endMs = Date.parse(end.iso);
    const duration = endMs - startMs;
    if (
      duration <= 0 ||
      duration > MAX_SHIFT_DURATION_MS ||
      ((!start.preserved || !end.preserved) && sameUtcMinute(startMs, endMs))
    ) {
      throw new Error('Invalid duration');
    }
    return { clockedInAt: start.iso, clockedOutAt: end.iso };
  } catch {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'EMPLOYEE_SHIFT_CORRECTION_WINDOW_INVALID',
      message: 'The corrected shift must be a valid local-time interval of at most 24 hours.',
    });
  }
}

function resolveBreaks(
  input: CreateEmployeeAttendanceCorrectionInput,
  timeZone: string,
  window: { clockedInAt: string; clockedOutAt: string },
  existingBreaks: ReadonlyArray<EmployeeShiftCorrectionBreak>
): EmployeeShiftCorrectionBreak[] {
  const existingById = new Map(existingBreaks.map(item => [item.id, item] as const));
  const windowStartMs = Date.parse(window.clockedInAt);
  const windowEndMs = Date.parse(window.clockedOutAt);
  try {
    const breaks = input.breaks.map(item => {
      const existing = item.id ? existingById.get(item.id) : undefined;
      const start = resolveEndpointInstant(
        item.startDate,
        item.startTime,
        timeZone,
        existing?.startedAt,
        candidates => {
          const valid = candidates.filter(candidate => {
            const candidateMs = Date.parse(candidate);
            return (
              (candidateMs >= windowStartMs || sameUtcMinute(candidateMs, windowStartMs)) &&
              candidateMs < windowEndMs
            );
          });
          return pickStartCandidate(
            valid,
            timeZone,
            existing?.startedAt,
            item.endDate,
            item.endTime,
            existing?.endedAt
          );
        }
      );
      let startedAt = start.iso;
      let startMs = Date.parse(startedAt);

      // Align same-minute sub-minute collisions to the shift window without mutating the window.
      if (!start.preserved && startMs < windowStartMs && sameUtcMinute(startMs, windowStartMs)) {
        startedAt = window.clockedInAt;
        startMs = windowStartMs;
      }
      const end = resolveEndpointInstant(
        item.endDate,
        item.endTime,
        timeZone,
        existing?.endedAt,
        candidates => {
          const valid = candidates.filter(candidate => {
            const candidateMs = Date.parse(candidate);
            return candidateMs > startMs && candidateMs <= windowEndMs;
          });
          return pickMatchingOffsetCandidate(valid, timeZone, existing?.endedAt) ?? valid[0];
        }
      );
      let endedAt = end.iso;
      let endMs = Date.parse(endedAt);

      if (endMs > windowEndMs && sameUtcMinute(endMs, windowEndMs)) {
        endedAt = window.clockedOutAt;
        endMs = windowEndMs;
      }
      if (
        startMs < windowStartMs ||
        endMs > windowEndMs ||
        endMs <= startMs ||
        ((!start.preserved || !end.preserved) && sameUtcMinute(startMs, endMs))
      ) {
        throw new Error('Break outside shift');
      }
      return {
        id: existing ? existing.id : nanoid(),
        startedAt,
        endedAt,
        startMs,
        endMs,
        startedPreserved: start.preserved,
      };
    });
    if (new Set(breaks.map(item => item.id)).size !== breaks.length) {
      throw new Error('Duplicate break id');
    }
    breaks.sort(
      (left, right) =>
        Math.floor(left.startMs / 60_000) - Math.floor(right.startMs / 60_000) ||
        left.endMs - right.endMs ||
        left.startMs - right.startMs ||
        left.id.localeCompare(right.id)
    );
    for (let index = 1; index < breaks.length; index += 1) {
      const previous = breaks[index - 1]!;
      const current = breaks[index]!;
      if (
        !current.startedPreserved &&
        current.startMs < previous.endMs &&
        sameUtcMinute(current.startMs, previous.endMs)
      ) {
        current.startedAt = previous.endedAt;
        current.startMs = previous.endMs;
      }
      if (current.endMs <= current.startMs || current.startMs < previous.endMs) {
        throw new Error('Overlapping breaks');
      }
    }
    return breaks.map(({ id, startedAt, endedAt }) => ({ id, startedAt, endedAt }));
  } catch {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID',
      message: 'Corrected breaks must be valid, non-overlapping intervals inside the shift.',
    });
  }
}

interface OverlappingShiftConflict {
  id: string;
  clockedInAt: string;
  clockedOutAt: string | null;
}

/**
 * Synchronous effective-interval overlap check for BEGIN IMMEDIATE transactions.
 * Evaluates each candidate shift's latest correction (or raw interval) across all tenant sites.
 */
function findOverlappingEffectiveShift(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    userId: string;
    excludeShiftId: string;
    clockedInAt: string;
    clockedOutAt: string;
  }
): OverlappingShiftConflict | null {
  const rawCandidates = tx
    .select({ id: employeeShifts.id })
    .from(employeeShifts)
    .where(
      and(
        eq(employeeShifts.tenantId, args.tenantId),
        eq(employeeShifts.userId, args.userId),
        ne(employeeShifts.id, args.excludeShiftId),
        lt(employeeShifts.clockedInAt, args.clockedOutAt),
        or(isNull(employeeShifts.clockedOutAt), gt(employeeShifts.clockedOutAt, args.clockedInAt))!
      )
    )
    .all();

  const correctionCandidates = tx
    .select({ id: employeeShiftCorrections.employeeShiftId })
    .from(employeeShiftCorrections)
    .innerJoin(
      employeeShifts,
      and(
        eq(employeeShiftCorrections.employeeShiftId, employeeShifts.id),
        eq(employeeShifts.tenantId, args.tenantId)
      )
    )
    .where(
      and(
        eq(employeeShiftCorrections.tenantId, args.tenantId),
        eq(employeeShifts.tenantId, args.tenantId),
        eq(employeeShifts.userId, args.userId),
        ne(employeeShifts.id, args.excludeShiftId),
        lt(employeeShiftCorrections.clockedInAt, args.clockedOutAt),
        gt(employeeShiftCorrections.clockedOutAt, args.clockedInAt)
      )
    )
    .all();

  const candidateIds = [
    ...new Set([...rawCandidates.map(row => row.id), ...correctionCandidates.map(row => row.id)]),
  ];
  if (candidateIds.length === 0) return null;

  const rawRows = tx
    .select({
      id: employeeShifts.id,
      clockedInAt: employeeShifts.clockedInAt,
      clockedOutAt: employeeShifts.clockedOutAt,
    })
    .from(employeeShifts)
    .where(
      and(
        eq(employeeShifts.tenantId, args.tenantId),
        eq(employeeShifts.userId, args.userId),
        inArray(employeeShifts.id, candidateIds)
      )
    )
    .all();

  const corrections = tx
    .select({
      employeeShiftId: employeeShiftCorrections.employeeShiftId,
      version: employeeShiftCorrections.version,
      clockedInAt: employeeShiftCorrections.clockedInAt,
      clockedOutAt: employeeShiftCorrections.clockedOutAt,
    })
    .from(employeeShiftCorrections)
    .where(
      and(
        eq(employeeShiftCorrections.tenantId, args.tenantId),
        inArray(employeeShiftCorrections.employeeShiftId, candidateIds)
      )
    )
    .orderBy(asc(employeeShiftCorrections.employeeShiftId), desc(employeeShiftCorrections.version))
    .all();

  const latestByShift = new Map<string, (typeof corrections)[number]>();
  for (const correction of corrections) {
    if (!latestByShift.has(correction.employeeShiftId)) {
      latestByShift.set(correction.employeeShiftId, correction);
    }
  }

  const targetStartMs = Date.parse(args.clockedInAt);
  const targetEndMs = Date.parse(args.clockedOutAt);
  const conflicts: OverlappingShiftConflict[] = [];

  for (const raw of rawRows) {
    const latest = latestByShift.get(raw.id);
    const effectiveIn = latest?.clockedInAt ?? raw.clockedInAt;
    const effectiveOut = latest?.clockedOutAt ?? raw.clockedOutAt;
    const effectiveStartMs = Date.parse(effectiveIn);
    const effectiveEndMs = effectiveOut === null ? null : Date.parse(effectiveOut);
    if (
      effectiveStartMs < targetEndMs &&
      (effectiveEndMs === null || effectiveEndMs > targetStartMs)
    ) {
      conflicts.push({
        id: raw.id,
        clockedInAt: effectiveIn,
        clockedOutAt: effectiveOut,
      });
    }
  }

  conflicts.sort(
    (left, right) =>
      Date.parse(left.clockedInAt) - Date.parse(right.clockedInAt) ||
      left.id.localeCompare(right.id)
  );
  return conflicts[0] ?? null;
}

function isVersionConstraint(error: unknown): boolean {
  return (
    error instanceof Error &&
    /idx_employee_shift_corrections_tenant_shift_version|EMPLOYEE_SHIFT_CORRECTION_VERSION/i.test(
      error.message
    )
  );
}

export async function createEmployeeAttendanceCorrection(
  context: CorrectionCommandContext,
  input: CreateEmployeeAttendanceCorrectionInput
) {
  const locale = await resolveTenantLocale(context.db, context.tenantId);
  const reason = input.reason.trim();
  const correctionId = nanoid();
  let createdVersion = 0;

  try {
    context.db.transaction(
      tx => {
        const shift = getManageableShift(
          tx,
          context.tenantId,
          context.actor.role,
          input.employeeShiftId
        );
        const otherActiveAdmin =
          shift.userId === context.actor.id && context.actor.role === 'admin'
            ? hasOtherActiveAdmin(tx, context.tenantId, context.actor.id)
            : false;
        const permission = resolveAttendanceCorrectionPermission({
          actor: context.actor,
          targetUserId: shift.userId,
          targetUserRole: shift.userRole,
          hasOtherActiveAdmin: otherActiveAdmin,
        });
        if (permission === 'self_forbidden') {
          throwServerError({
            trpcCode: 'FORBIDDEN',
            errorCode: 'EMPLOYEE_SHIFT_CORRECTION_SELF_FORBIDDEN',
            message: 'You cannot correct your own attendance shift.',
          });
        }
        if (permission === 'not_found') throwCorrectionNotFound();

        if (!shift.clockedOutAt) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'EMPLOYEE_SHIFT_CORRECTION_ACTIVE',
            message: 'An active attendance shift cannot be corrected.',
          });
        }
        const current = latestCorrection(tx, context.tenantId, shift.id);
        const currentVersion = current?.version ?? 0;
        if (currentVersion !== input.expectedVersion) throwStaleCorrection(input.expectedVersion);

        const existingWindow = {
          clockedInAt: current?.clockedInAt ?? shift.clockedInAt,
          clockedOutAt: current?.clockedOutAt ?? shift.clockedOutAt,
        };
        const window = resolveWindow(input, locale.timezone, existingWindow);
        const now = (context.now ?? (() => new Date()))();
        if (Date.parse(window.clockedOutAt) > now.getTime()) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'EMPLOYEE_SHIFT_CORRECTION_FUTURE',
            message: 'An attendance correction cannot end in the future.',
          });
        }

        const conflict = findOverlappingEffectiveShift(tx, {
          tenantId: context.tenantId,
          userId: shift.userId,
          excludeShiftId: shift.id,
          clockedInAt: window.clockedInAt,
          clockedOutAt: window.clockedOutAt,
        });
        if (conflict) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'EMPLOYEE_SHIFT_CORRECTION_OVERLAP',
            message: 'The corrected shift overlaps another attendance shift for the same employee.',
            details: {
              conflictingShiftId: conflict.id,
              conflictingClockedInAt: conflict.clockedInAt,
              conflictingClockedOutAt: conflict.clockedOutAt,
            },
          });
        }

        const originalBreakRows = rawBreaks(tx, context.tenantId, shift.id);
        const currentBreaks =
          current?.breaks ??
          originalBreakRows.flatMap(item =>
            item.endedAt ? [{ id: item.id, startedAt: item.startedAt, endedAt: item.endedAt }] : []
          );
        const breaks = resolveBreaks(input, locale.timezone, window, currentBreaks);
        createdVersion = currentVersion + 1;
        const createdAt = now.toISOString();

        tx.insert(employeeShiftCorrections)
          .values({
            id: correctionId,
            tenantId: context.tenantId,
            employeeShiftId: shift.id,
            version: createdVersion,
            ...window,
            breaks,
            reason,
            createdByUserId: context.actor.id,
            createdAt,
          })
          .run();
        writeAuditLog({
          tx,
          tenantId: context.tenantId,
          actorId: context.actor.id,
          action: 'employee_shift.correct',
          resourceType: 'employee_shift',
          resourceId: shift.id,
          before: {
            version: currentVersion,
            clockedInAt: existingWindow.clockedInAt,
            clockedOutAt: existingWindow.clockedOutAt,
            breaks: currentBreaks,
          },
          after: { version: createdVersion, ...window, breaks, reason },
          metadata: {
            correctionId,
            employeeName: shift.userName,
            siteId: shift.siteId,
            siteName: shift.siteName,
            ...(permission === 'sole_admin_self'
              ? { selfCorrection: true, soleAdminException: true }
              : {}),
          },
          operationId: context.operationId,
        });
      },
      { behavior: 'immediate' }
    );
  } catch (error) {
    if (isVersionConstraint(error)) throwStaleCorrection(input.expectedVersion);
    throw error;
  }

  const created = context.db
    .select()
    .from(employeeShiftCorrections)
    .where(
      and(
        eq(employeeShiftCorrections.id, correctionId),
        eq(employeeShiftCorrections.tenantId, context.tenantId)
      )
    )
    .get();
  if (!created || created.version !== createdVersion) {
    throwServerError({
      trpcCode: 'INTERNAL_SERVER_ERROR',
      errorCode: 'EMPLOYEE_SHIFT_CORRECTION_PERSIST_FAILED',
      message: 'The attendance correction could not be reloaded.',
    });
  }
  return created;
}

export function listEmployeeAttendanceCorrections(
  db: DatabaseInstance,
  tenantId: string,
  actorRole: UserRole,
  input: ListEmployeeAttendanceCorrectionsInput
) {
  getManageableShift(db, tenantId, actorRole, input.employeeShiftId);
  const rows = db
    .select({
      id: employeeShiftCorrections.id,
      version: employeeShiftCorrections.version,
      clockedInAt: employeeShiftCorrections.clockedInAt,
      clockedOutAt: employeeShiftCorrections.clockedOutAt,
      breaks: employeeShiftCorrections.breaks,
      reason: employeeShiftCorrections.reason,
      createdByUserId: employeeShiftCorrections.createdByUserId,
      createdAt: employeeShiftCorrections.createdAt,
    })
    .from(employeeShiftCorrections)
    .where(
      and(
        eq(employeeShiftCorrections.tenantId, tenantId),
        eq(employeeShiftCorrections.employeeShiftId, input.employeeShiftId)
      )
    )
    .orderBy(desc(employeeShiftCorrections.version))
    .all();
  const creatorIds = [...new Set(rows.map(row => row.createdByUserId))];
  const creatorNames = new Map(
    creatorIds.length === 0
      ? []
      : db
          .select({ id: users.id, name: users.name })
          .from(users)
          .where(and(eq(users.tenantId, tenantId), inArray(users.id, creatorIds)))
          .all()
          .map(row => [row.id, row.name] as const)
  );
  return rows.map(row => ({
    ...row,
    createdByName: creatorNames.get(row.createdByUserId) ?? row.createdByUserId,
  }));
}
