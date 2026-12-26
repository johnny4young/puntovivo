import { MANAGER_OR_ADMIN_ROLES, type UserRole } from '@puntovivo/shared/roles';
import { and, asc, eq, isNotNull, isNull } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  cashSessions,
  employeeShiftBreaks,
  employeeShifts,
  sites,
  tenants,
  users,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import type { CriticalCommandContext } from '../../trpc/middleware/commandEnvelope.js';
import type { CloseEmployeeShiftForEmployeeInput } from '../../trpc/schemas/employeeShifts.js';
import { writeAuditLog } from '../audit-logs.js';
import { resolveTenantLocale } from '../tenant-locale.js';
import {
  computeEarliestLegalCloseMs,
  employeeShiftSelection,
  getOpenCashSessionForEmployee,
  throwCashSessionOpen,
} from './attendance-state.js';
import { managerCanTarget, MAX_SHIFT_DURATION_MS } from './scheduled-shift-policy.js';
import { zonedWallTimeCandidatesMs } from './timezone.js';

interface AdminCloseContext {
  db: DatabaseInstance;
  tenantId: string;
  actor: { id: string; role: UserRole };
  operationId: string;
  completeInTransaction: CriticalCommandContext['completeInTransaction'];
}

const targetShiftSelection = {
  id: employeeShifts.id,
  userId: employeeShifts.userId,
  userName: users.name,
  userRole: users.role,
  siteId: employeeShifts.siteId,
  siteName: sites.name,
  clockedInAt: employeeShifts.clockedInAt,
  clockedOutAt: employeeShifts.clockedOutAt,
} as const;

function resolveCloseMinuteCandidatesMs(
  endDate: string,
  endTime: string,
  timeZone: string
): number[] {
  try {
    const candidates = zonedWallTimeCandidatesMs(endDate, endTime, timeZone);
    if (candidates.length === 0 || candidates.some(ms => !Number.isFinite(ms))) {
      throw new Error('Invalid instant');
    }
    return candidates;
  } catch {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID',
      message: 'The shift close date and time are not valid in the business time zone.',
    });
  }
}

/**
 * Pick the earliest legal UTC close instant among wall-time candidates (one on
 * ordinary minutes, two on DST fall-back repeated minutes), applying exact
 * sub-minute clamping when `earliestLegalCloseMs` falls inside a candidate minute.
 */
function selectCloseInstantMs(
  candidatesMs: readonly number[],
  bounds: {
    clockedInMs: number;
    nowMs: number;
    earliestLegalCloseMs: number;
  }
): number {
  const { clockedInMs, nowMs, earliestLegalCloseMs } = bounds;
  const maxStandardCloseMs = clockedInMs + MAX_SHIFT_DURATION_MS;
  const isOverlongEscape = earliestLegalCloseMs > maxStandardCloseMs;

  const effectiveCandidates = candidatesMs.map(minuteStartMs =>
    minuteStartMs <= earliestLegalCloseMs &&
    earliestLegalCloseMs <= minuteStartMs + 59_999 &&
    earliestLegalCloseMs <= nowMs
      ? earliestLegalCloseMs
      : minuteStartMs
  );

  for (const candidateMs of effectiveCandidates) {
    if (
      candidateMs > clockedInMs &&
      candidateMs <= nowMs &&
      candidateMs >= earliestLegalCloseMs &&
      (candidateMs - clockedInMs <= MAX_SHIFT_DURATION_MS ||
        (isOverlongEscape && candidateMs === earliestLegalCloseMs))
    ) {
      return candidateMs;
    }
  }

  return (
    effectiveCandidates.find(candidateMs => candidateMs > clockedInMs && candidateMs <= nowMs) ??
    effectiveCandidates[0]!
  );
}

function throwShiftNotFound(): never {
  throwServerError({
    trpcCode: 'NOT_FOUND',
    errorCode: 'EMPLOYEE_SHIFT_NOT_FOUND',
    message: 'The employee shift was not found.',
  });
}

function throwAlreadyClosed(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_ALREADY_CLOSED',
    message: 'The employee shift is already closed.',
  });
}

function throwWindowInvalid(message: string): never {
  throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID',
    message,
  });
}

/**
 * Administratively close another employee's open shift (and any active break)
 * within an immediate transaction so attendance triggers and audit logs stay atomic.
 */
export async function closeEmployeeShiftForEmployee(
  context: AdminCloseContext,
  input: CloseEmployeeShiftForEmployeeInput
) {
  const locale = await resolveTenantLocale(context.db, context.tenantId);
  const candidateMinutesMs = resolveCloseMinuteCandidatesMs(
    input.endDate,
    input.endTime,
    locale.timezone
  );
  const reason = input.reason.trim();

  try {
    return context.db.transaction(
      tx => {
        const actorRow = tx
          .select({ role: users.role })
          .from(users)
          .where(
            and(
              eq(users.tenantId, context.tenantId),
              eq(users.id, context.actor.id),
              eq(users.isActive, true)
            )
          )
          .get();
        const tenantRow = tx
          .select({ id: tenants.id })
          .from(tenants)
          .where(and(eq(tenants.id, context.tenantId), eq(tenants.isActive, true)))
          .get();
        if (
          !tenantRow ||
          !actorRow ||
          actorRow.role !== context.actor.role ||
          !MANAGER_OR_ADMIN_ROLES.some(role => role === actorRow.role)
        ) {
          throwServerError({
            trpcCode: 'UNAUTHORIZED',
            errorCode: 'AUTH_IDENTITY_CHANGED',
            message: 'The authenticated user or device changed while this command was running',
          });
        }

        const shift = tx
          .select(targetShiftSelection)
          .from(employeeShifts)
          .innerJoin(
            users,
            and(eq(employeeShifts.userId, users.id), eq(users.tenantId, context.tenantId))
          )
          .innerJoin(
            sites,
            and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, context.tenantId))
          )
          .where(
            and(
              eq(employeeShifts.id, input.employeeShiftId),
              eq(employeeShifts.tenantId, context.tenantId)
            )
          )
          .get();

        if (!shift || !managerCanTarget(context.actor.role, shift.userRole)) {
          throwShiftNotFound();
        }
        if (shift.userId === context.actor.id) {
          throwServerError({
            trpcCode: 'FORBIDDEN',
            errorCode: 'EMPLOYEE_SHIFT_CLOSE_SELF_FORBIDDEN',
            message: 'Use your own clock-out control to close your own shift.',
          });
        }
        if (shift.clockedOutAt !== null) {
          throwAlreadyClosed();
        }

        const activeCashSession = getOpenCashSessionForEmployee(tx, context.tenantId, shift.userId);
        if (activeCashSession) {
          throwCashSessionOpen(activeCashSession);
        }

        const shiftBreaks = tx
          .select({
            id: employeeShiftBreaks.id,
            startedAt: employeeShiftBreaks.startedAt,
            endedAt: employeeShiftBreaks.endedAt,
          })
          .from(employeeShiftBreaks)
          .where(
            and(
              eq(employeeShiftBreaks.tenantId, context.tenantId),
              eq(employeeShiftBreaks.employeeShiftId, shift.id)
            )
          )
          .orderBy(asc(employeeShiftBreaks.startedAt), asc(employeeShiftBreaks.id))
          .all();

        const openBreak = shiftBreaks.find(item => item.endedAt === null) ?? null;
        let maxCompletedBreakEndedAt: string | null = null;
        for (const item of shiftBreaks) {
          if (item.endedAt === null) continue;
          if (
            maxCompletedBreakEndedAt === null ||
            Date.parse(item.endedAt) > Date.parse(maxCompletedBreakEndedAt)
          ) {
            maxCompletedBreakEndedAt = item.endedAt;
          }
        }

        const closedCashRows = tx
          .select({ closedAt: cashSessions.closedAt })
          .from(cashSessions)
          .where(
            and(
              eq(cashSessions.tenantId, context.tenantId),
              eq(cashSessions.employeeShiftId, shift.id),
              isNotNull(cashSessions.closedAt)
            )
          )
          .all();
        let latestCashSessionClosedAt: string | null = null;
        for (const row of closedCashRows) {
          if (!row.closedAt) continue;
          if (
            latestCashSessionClosedAt === null ||
            Date.parse(row.closedAt) > Date.parse(latestCashSessionClosedAt)
          ) {
            latestCashSessionClosedAt = row.closedAt;
          }
        }

        const clockedInMs = Date.parse(shift.clockedInAt);
        const nowMs = Date.now();
        const earliestLegalCloseMs = computeEarliestLegalCloseMs({
          clockedInAt: shift.clockedInAt,
          openBreakStartedAt: openBreak?.startedAt ?? null,
          maxCompletedBreakEndedAt,
          latestCashSessionClosedAt,
        });

        const clockedOutMs = selectCloseInstantMs(candidateMinutesMs, {
          clockedInMs,
          nowMs,
          earliestLegalCloseMs,
        });

        if (clockedOutMs <= clockedInMs || clockedOutMs > nowMs) {
          throwWindowInvalid('The shift close time must be after clock-in and not in the future.');
        }

        if (openBreak && clockedOutMs <= Date.parse(openBreak.startedAt)) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_BREAK',
            message: 'The shift close time must be after the active break started.',
          });
        }
        if (
          maxCompletedBreakEndedAt !== null &&
          clockedOutMs < Date.parse(maxCompletedBreakEndedAt)
        ) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_BREAK',
            message: 'The shift close time cannot be earlier than a completed break.',
          });
        }
        if (
          latestCashSessionClosedAt !== null &&
          clockedOutMs < Date.parse(latestCashSessionClosedAt)
        ) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_CASH_SESSION',
            message: 'The shift close time cannot be earlier than a closed register session.',
          });
        }

        let exceededMaxDurationException = false;
        if (clockedOutMs - clockedInMs > MAX_SHIFT_DURATION_MS) {
          if (
            earliestLegalCloseMs > clockedInMs + MAX_SHIFT_DURATION_MS &&
            clockedOutMs === earliestLegalCloseMs
          ) {
            exceededMaxDurationException = true;
          } else {
            throwWindowInvalid('The shift duration cannot exceed 24 hours.');
          }
        }

        const clockedOutIso = new Date(clockedOutMs).toISOString();
        const nowIso = new Date(nowMs).toISOString();

        // Update any active break BEFORE setting clocked_out_at so SQLite trigger
        // employee_shifts_no_clock_out_on_break stays satisfied within the transaction.
        if (openBreak) {
          const breakResult = tx
            .update(employeeShiftBreaks)
            .set({
              endedAt: clockedOutIso,
              endedByUserId: context.actor.id,
              updatedAt: nowIso,
            })
            .where(
              and(
                eq(employeeShiftBreaks.id, openBreak.id),
                eq(employeeShiftBreaks.tenantId, context.tenantId),
                isNull(employeeShiftBreaks.endedAt)
              )
            )
            .run();
          if (breakResult.changes !== 1) {
            throwAlreadyClosed();
          }

          writeAuditLog({
            tx,
            tenantId: context.tenantId,
            actorId: context.actor.id,
            action: 'employee_shift_break.end',
            resourceType: 'employee_shift_break',
            resourceId: openBreak.id,
            before: {
              employeeShiftId: shift.id,
              userId: shift.userId,
              startedAt: openBreak.startedAt,
              endedAt: null,
            },
            after: {
              employeeShiftId: shift.id,
              userId: shift.userId,
              startedAt: openBreak.startedAt,
              endedAt: clockedOutIso,
              endedByUserId: context.actor.id,
            },
            metadata: {
              siteId: shift.siteId,
              siteName: shift.siteName,
              employeeId: shift.userId,
              employeeName: shift.userName,
              administrativeClose: true,
              reason,
            },
            operationId: context.operationId,
          });
        }

        const shiftResult = tx
          .update(employeeShifts)
          .set({ clockedOutAt: clockedOutIso, updatedAt: nowIso })
          .where(
            and(
              eq(employeeShifts.id, shift.id),
              eq(employeeShifts.tenantId, context.tenantId),
              isNull(employeeShifts.clockedOutAt)
            )
          )
          .run();
        if (shiftResult.changes !== 1) {
          throwAlreadyClosed();
        }

        writeAuditLog({
          tx,
          tenantId: context.tenantId,
          actorId: context.actor.id,
          action: 'employee_shift.admin_close',
          resourceType: 'employee_shift',
          resourceId: shift.id,
          before: {
            userId: shift.userId,
            siteId: shift.siteId,
            clockedInAt: shift.clockedInAt,
            clockedOutAt: null,
            openBreakId: openBreak?.id ?? null,
          },
          after: {
            userId: shift.userId,
            siteId: shift.siteId,
            clockedInAt: shift.clockedInAt,
            clockedOutAt: clockedOutIso,
            closedBreakId: openBreak?.id ?? null,
            reason,
            exceededMaxDurationException,
          },
          metadata: {
            employeeId: shift.userId,
            employeeName: shift.userName,
            siteId: shift.siteId,
            siteName: shift.siteName,
            closedBreakId: openBreak?.id ?? null,
            reason,
            exceededMaxDurationException,
          },
          operationId: context.operationId,
        });

        const closed = tx
          .select(employeeShiftSelection)
          .from(employeeShifts)
          .innerJoin(
            sites,
            and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, context.tenantId))
          )
          .where(
            and(eq(employeeShifts.id, shift.id), eq(employeeShifts.tenantId, context.tenantId))
          )
          .get();
        if (!closed?.clockedOutAt) {
          throwServerError({
            trpcCode: 'INTERNAL_SERVER_ERROR',
            errorCode: 'EMPLOYEE_SHIFT_PERSIST_FAILED',
            message: 'The closed shift record could not be reloaded.',
            details: { shiftId: shift.id, operation: 'admin_close' },
          });
        }

        const response = {
          ...closed,
          closedBreakId: openBreak?.id ?? null,
          requiresCorrection: exceededMaxDurationException,
        };
        context.completeInTransaction(tx as unknown as DatabaseInstance, response);
        return response;
      },
      { behavior: 'immediate' }
    );
  } catch (error) {
    if (error instanceof Error && /EMPLOYEE_SHIFT_CASH_SESSION_OPEN/i.test(error.message)) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'EMPLOYEE_SHIFT_CASH_SESSION_OPEN',
        message: 'Close the open register before closing the shift.',
      });
    }
    if (
      error instanceof Error &&
      /EMPLOYEE_SHIFT_BREAK_OUTSIDE_SHIFT|EMPLOYEE_SHIFT_BREAK_ACTIVE/i.test(error.message)
    ) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_BREAK',
        message: 'The shift close time conflicts with an employee break.',
      });
    }
    throw error;
  }
}
