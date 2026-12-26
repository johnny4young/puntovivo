import type { UserRole } from '@puntovivo/shared/roles';
import { and, asc, eq, isNotNull, isNull } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  cashSessions,
  employeeShiftBreaks,
  employeeShifts,
  sites,
  users,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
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
import { zonedWallTimeToIso } from './timezone.js';

interface AdminCloseContext {
  db: DatabaseInstance;
  tenantId: string;
  actor: { id: string; role: UserRole };
  operationId: string;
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

function resolveCloseMinuteStartMs(endDate: string, endTime: string, timeZone: string): number {
  try {
    const iso = zonedWallTimeToIso(endDate, endTime, timeZone);
    const ms = Date.parse(iso);
    if (!Number.isFinite(ms)) throw new Error('Invalid instant');
    return ms;
  } catch {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID',
      message: 'The shift close date and time are not valid in the business time zone.',
    });
  }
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
  const minuteStartMs = resolveCloseMinuteStartMs(input.endDate, input.endTime, locale.timezone);
  const reason = input.reason.trim();

  let outcome: {
    shiftId: string;
    closedBreakId: string | null;
    requiresCorrection: boolean;
  };

  try {
    outcome = context.db.transaction(
      tx => {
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

        // Sub-minute clamp: align to the exact earliest legal instant only when it
        // falls inside the chosen minute and is not in the future, avoiding pushing
        // a valid < 24 h close past MAX_SHIFT_DURATION_MS.
        const clockedOutMs =
          minuteStartMs <= earliestLegalCloseMs &&
          earliestLegalCloseMs <= minuteStartMs + 59_999 &&
          earliestLegalCloseMs <= nowMs
            ? earliestLegalCloseMs
            : minuteStartMs;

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

        return {
          shiftId: shift.id,
          closedBreakId: openBreak?.id ?? null,
          requiresCorrection: exceededMaxDurationException,
        };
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

  const closed = context.db
    .select(employeeShiftSelection)
    .from(employeeShifts)
    .innerJoin(
      sites,
      and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, context.tenantId))
    )
    .where(
      and(eq(employeeShifts.id, outcome.shiftId), eq(employeeShifts.tenantId, context.tenantId))
    )
    .get();
  if (!closed?.clockedOutAt) {
    throwServerError({
      trpcCode: 'INTERNAL_SERVER_ERROR',
      errorCode: 'EMPLOYEE_SHIFT_PERSIST_FAILED',
      message: 'The closed shift record could not be reloaded.',
      details: { shiftId: outcome.shiftId, operation: 'admin_close' },
    });
  }

  return {
    ...closed,
    closedBreakId: outcome.closedBreakId,
    requiresCorrection: outcome.requiresCorrection,
  };
}
