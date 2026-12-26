import { and, desc, eq, inArray, isNotNull, isNull, or } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { cashSessions, employeeShiftBreaks, employeeShifts, sites } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';

export const employeeShiftSelection = {
  id: employeeShifts.id,
  tenantId: employeeShifts.tenantId,
  userId: employeeShifts.userId,
  siteId: employeeShifts.siteId,
  siteName: sites.name,
  clockedInAt: employeeShifts.clockedInAt,
  clockedOutAt: employeeShifts.clockedOutAt,
  createdAt: employeeShifts.createdAt,
  updatedAt: employeeShifts.updatedAt,
} as const;

export const employeeBreakSelection = {
  id: employeeShiftBreaks.id,
  tenantId: employeeShiftBreaks.tenantId,
  employeeShiftId: employeeShiftBreaks.employeeShiftId,
  userId: employeeShiftBreaks.userId,
  startedAt: employeeShiftBreaks.startedAt,
  endedAt: employeeShiftBreaks.endedAt,
  startedByUserId: employeeShiftBreaks.startedByUserId,
  endedByUserId: employeeShiftBreaks.endedByUserId,
  createdAt: employeeShiftBreaks.createdAt,
  updatedAt: employeeShiftBreaks.updatedAt,
} as const;

export const cashSessionForEmployeeSelection = {
  id: cashSessions.id,
  siteId: cashSessions.siteId,
  siteName: sites.name,
  registerName: cashSessions.registerName,
  employeeShiftId: cashSessions.employeeShiftId,
  openedAt: cashSessions.openedAt,
} as const;

export function getOpenEmployeeShift(db: DatabaseInstance, tenantId: string, userId: string) {
  return db
    .select(employeeShiftSelection)
    .from(employeeShifts)
    .innerJoin(sites, and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, tenantId)))
    .where(
      and(
        eq(employeeShifts.tenantId, tenantId),
        eq(employeeShifts.userId, userId),
        isNull(employeeShifts.clockedOutAt)
      )
    )
    .orderBy(desc(employeeShifts.clockedInAt))
    .get();
}

export function getOpenEmployeeBreak(db: DatabaseInstance, tenantId: string, userId: string) {
  return db
    .select(employeeBreakSelection)
    .from(employeeShiftBreaks)
    .where(
      and(
        eq(employeeShiftBreaks.tenantId, tenantId),
        eq(employeeShiftBreaks.userId, userId),
        isNull(employeeShiftBreaks.endedAt)
      )
    )
    .orderBy(desc(employeeShiftBreaks.startedAt))
    .get();
}

/**
 * locate any open drawer owned by the employee, independent of
 * the currently selected UI site. Legacy sessions may have a null labor link,
 * so the cashier identity remains the fail-closed source for clock-out.
 */
export function getOpenCashSessionForEmployee(
  db: DatabaseInstance,
  tenantId: string,
  userId: string
) {
  return db
    .select(cashSessionForEmployeeSelection)
    .from(cashSessions)
    .leftJoin(sites, and(eq(cashSessions.siteId, sites.id), eq(sites.tenantId, tenantId)))
    .where(
      and(
        eq(cashSessions.tenantId, tenantId),
        eq(cashSessions.cashierId, userId),
        eq(cashSessions.status, 'open')
      )
    )
    .orderBy(desc(cashSessions.openedAt))
    .get();
}

export function throwAlreadyClockedIn(
  shift: NonNullable<ReturnType<typeof getOpenEmployeeShift>>
): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_ALREADY_CLOCKED_IN',
    message: 'The employee already has an open shift.',
    details: {
      shiftId: shift.id,
      siteId: shift.siteId,
      clockedInAt: shift.clockedInAt,
    },
  });
}

export function throwNotClockedIn(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_NOT_CLOCKED_IN',
    message: 'The employee does not have an open shift.',
  });
}

export function throwBreakAlreadyActive(
  activeBreak: NonNullable<ReturnType<typeof getOpenEmployeeBreak>>
): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_BREAK_ALREADY_ACTIVE',
    message: 'The employee already has an active break.',
    details: {
      breakId: activeBreak.id,
      shiftId: activeBreak.employeeShiftId,
      startedAt: activeBreak.startedAt,
    },
  });
}

export function throwBreakNotActive(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_BREAK_NOT_ACTIVE',
    message: 'The employee does not have an active break.',
  });
}

export function throwBreakActive(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_BREAK_ACTIVE',
    message: 'End the active break before clocking out.',
  });
}

export function throwCashSessionOpen(
  session: NonNullable<ReturnType<typeof getOpenCashSessionForEmployee>>
): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'EMPLOYEE_SHIFT_CASH_SESSION_OPEN',
    message: 'Close the open register before clocking out.',
    details: {
      cashSessionId: session.id,
      siteId: session.siteId,
      registerName: session.registerName,
      openedAt: session.openedAt,
    },
  });
}

export interface OpenShiftSummary {
  id: string;
  siteId: string;
  siteName: string;
  clockedInAt: string;
  hasOpenBreak: boolean;
  openBreakStartedAt: string | null;
  hasOpenCashSession: boolean;
  earliestLegalCloseAt: string;
}

export interface ShiftCloseBounds {
  hasOpenCashSession: boolean;
  earliestLegalCloseAt: string;
}

/**
 * Single source of truth for the earliest instant a shift may legally close,
 * honoring clock-in, active/completed break triggers, and closed linked drawers.
 */
export function computeEarliestLegalCloseMs(bounds: {
  clockedInAt: string;
  openBreakStartedAt?: string | null;
  maxCompletedBreakEndedAt?: string | null;
  latestCashSessionClosedAt?: string | null;
}): number {
  const clockedInMs = Date.parse(bounds.clockedInAt);
  const openBreakMs = bounds.openBreakStartedAt ? Date.parse(bounds.openBreakStartedAt) + 1 : 0;
  const completedBreakMs = bounds.maxCompletedBreakEndedAt
    ? Date.parse(bounds.maxCompletedBreakEndedAt)
    : 0;
  const cashClosedMs = bounds.latestCashSessionClosedAt
    ? Date.parse(bounds.latestCashSessionClosedAt)
    : 0;
  return Math.max(clockedInMs + 1, openBreakMs, completedBreakMs, cashClosedMs);
}

const BULK_CHUNK_SIZE = 800;

function chunkItems<T>(items: readonly T[], size: number): T[][] {
  const result: T[][] = [];
  for (let index = 0; index < items.length; index += size) {
    result.push(items.slice(index, index + size));
  }
  return result;
}

/** Bulk-load open cash session flags and earliest legal close bounds for active shifts. */
export function getShiftCloseBoundsByShiftIds(
  db: DatabaseInstance,
  tenantId: string,
  shifts: ReadonlyArray<{ id: string; userId: string; clockedInAt: string }>
): Map<string, ShiftCloseBounds> {
  const result = new Map<string, ShiftCloseBounds>();
  if (shifts.length === 0) return result;

  const shiftIds = [...new Set(shifts.map(shift => shift.id))];
  const userIds = [...new Set(shifts.map(shift => shift.userId))];

  const openBreakByShift = new Map<string, string>();
  const maxCompletedBreakByShift = new Map<string, string>();
  const latestCashClosedByShift = new Map<string, string>();
  const openCashUsers = new Set<string>();
  const openCashShifts = new Set<string>();

  for (const idChunk of chunkItems(shiftIds, BULK_CHUNK_SIZE)) {
    const breakRows = db
      .select({
        employeeShiftId: employeeShiftBreaks.employeeShiftId,
        startedAt: employeeShiftBreaks.startedAt,
        endedAt: employeeShiftBreaks.endedAt,
      })
      .from(employeeShiftBreaks)
      .where(
        and(
          eq(employeeShiftBreaks.tenantId, tenantId),
          inArray(employeeShiftBreaks.employeeShiftId, idChunk)
        )
      )
      .all();

    for (const row of breakRows) {
      if (row.endedAt === null) {
        const previous = openBreakByShift.get(row.employeeShiftId);
        if (!previous || Date.parse(row.startedAt) > Date.parse(previous)) {
          openBreakByShift.set(row.employeeShiftId, row.startedAt);
        }
      } else {
        const previous = maxCompletedBreakByShift.get(row.employeeShiftId);
        if (!previous || Date.parse(row.endedAt) > Date.parse(previous)) {
          maxCompletedBreakByShift.set(row.employeeShiftId, row.endedAt);
        }
      }
    }

    const closedCashRows = db
      .select({
        employeeShiftId: cashSessions.employeeShiftId,
        closedAt: cashSessions.closedAt,
      })
      .from(cashSessions)
      .where(
        and(
          eq(cashSessions.tenantId, tenantId),
          inArray(cashSessions.employeeShiftId, idChunk),
          isNotNull(cashSessions.closedAt)
        )
      )
      .all();

    for (const row of closedCashRows) {
      if (!row.employeeShiftId || !row.closedAt) continue;
      const previous = latestCashClosedByShift.get(row.employeeShiftId);
      if (!previous || Date.parse(row.closedAt) > Date.parse(previous)) {
        latestCashClosedByShift.set(row.employeeShiftId, row.closedAt);
      }
    }
  }

  for (const userChunk of chunkItems(userIds, BULK_CHUNK_SIZE)) {
    const openCashRows = db
      .select({
        cashierId: cashSessions.cashierId,
        employeeShiftId: cashSessions.employeeShiftId,
      })
      .from(cashSessions)
      .where(
        and(
          eq(cashSessions.tenantId, tenantId),
          eq(cashSessions.status, 'open'),
          or(
            inArray(cashSessions.cashierId, userChunk),
            inArray(cashSessions.employeeShiftId, shiftIds.slice(0, BULK_CHUNK_SIZE))
          )
        )
      )
      .all();

    for (const row of openCashRows) {
      openCashUsers.add(row.cashierId);
      if (row.employeeShiftId) openCashShifts.add(row.employeeShiftId);
    }
  }

  if (shiftIds.length > BULK_CHUNK_SIZE) {
    for (const idChunk of chunkItems(shiftIds.slice(BULK_CHUNK_SIZE), BULK_CHUNK_SIZE)) {
      const openCashByShift = db
        .select({ employeeShiftId: cashSessions.employeeShiftId })
        .from(cashSessions)
        .where(
          and(
            eq(cashSessions.tenantId, tenantId),
            eq(cashSessions.status, 'open'),
            inArray(cashSessions.employeeShiftId, idChunk)
          )
        )
        .all();
      for (const row of openCashByShift) {
        if (row.employeeShiftId) openCashShifts.add(row.employeeShiftId);
      }
    }
  }

  for (const shift of shifts) {
    const earliestMs = computeEarliestLegalCloseMs({
      clockedInAt: shift.clockedInAt,
      openBreakStartedAt: openBreakByShift.get(shift.id) ?? null,
      maxCompletedBreakEndedAt: maxCompletedBreakByShift.get(shift.id) ?? null,
      latestCashSessionClosedAt: latestCashClosedByShift.get(shift.id) ?? null,
    });
    result.set(shift.id, {
      hasOpenCashSession: openCashShifts.has(shift.id) || openCashUsers.has(shift.userId),
      earliestLegalCloseAt: new Date(earliestMs).toISOString(),
    });
  }

  return result;
}

/** Bulk-load active shift summaries for a set of users (avoids N+1 queries in users.list). */
export function getOpenShiftSummariesForUsers(
  db: DatabaseInstance,
  tenantId: string,
  userIds: readonly string[],
  options?: { pairedSiteId?: string | null | undefined }
): Map<string, OpenShiftSummary> {
  const result = new Map<string, OpenShiftSummary>();
  const uniqueUserIds = [...new Set(userIds)];
  if (uniqueUserIds.length === 0) return result;
  const pairedSiteId = options?.pairedSiteId ?? null;

  const openShifts: Array<ReturnType<typeof getOpenEmployeeShift>> = [];
  for (const userChunk of chunkItems(uniqueUserIds, BULK_CHUNK_SIZE)) {
    const conditions = [
      eq(employeeShifts.tenantId, tenantId),
      inArray(employeeShifts.userId, userChunk),
      isNull(employeeShifts.clockedOutAt),
    ];
    if (pairedSiteId) {
      conditions.push(eq(employeeShifts.siteId, pairedSiteId));
    }
    const rows = db
      .select(employeeShiftSelection)
      .from(employeeShifts)
      .innerJoin(sites, and(eq(employeeShifts.siteId, sites.id), eq(sites.tenantId, tenantId)))
      .where(and(...conditions))
      .orderBy(desc(employeeShifts.clockedInAt))
      .all();
    openShifts.push(...rows);
  }

  const latestByUser = new Map<string, NonNullable<ReturnType<typeof getOpenEmployeeShift>>>();
  for (const row of openShifts) {
    if (row && !latestByUser.has(row.userId)) {
      latestByUser.set(row.userId, row);
    }
  }
  const activeShifts = [...latestByUser.values()];
  if (activeShifts.length === 0) return result;

  const shiftIds = activeShifts.map(shift => shift.id);
  const openBreakByShift = new Map<string, string>();
  for (const idChunk of chunkItems(shiftIds, BULK_CHUNK_SIZE)) {
    const openBreaks = db
      .select({
        employeeShiftId: employeeShiftBreaks.employeeShiftId,
        startedAt: employeeShiftBreaks.startedAt,
      })
      .from(employeeShiftBreaks)
      .where(
        and(
          eq(employeeShiftBreaks.tenantId, tenantId),
          inArray(employeeShiftBreaks.employeeShiftId, idChunk),
          isNull(employeeShiftBreaks.endedAt)
        )
      )
      .orderBy(desc(employeeShiftBreaks.startedAt))
      .all();
    for (const row of openBreaks) {
      if (!openBreakByShift.has(row.employeeShiftId)) {
        openBreakByShift.set(row.employeeShiftId, row.startedAt);
      }
    }
  }

  const boundsByShift = getShiftCloseBoundsByShiftIds(db, tenantId, activeShifts);
  for (const shift of activeShifts) {
    const openBreakStartedAt = openBreakByShift.get(shift.id) ?? null;
    const bounds = boundsByShift.get(shift.id);
    result.set(shift.userId, {
      id: shift.id,
      siteId: shift.siteId,
      siteName: shift.siteName,
      clockedInAt: shift.clockedInAt,
      hasOpenBreak: openBreakStartedAt !== null,
      openBreakStartedAt,
      hasOpenCashSession: bounds?.hasOpenCashSession ?? false,
      earliestLegalCloseAt:
        bounds?.earliestLegalCloseAt ??
        new Date(
          computeEarliestLegalCloseMs({
            clockedInAt: shift.clockedInAt,
            openBreakStartedAt,
          })
        ).toISOString(),
    });
  }

  return result;
}
