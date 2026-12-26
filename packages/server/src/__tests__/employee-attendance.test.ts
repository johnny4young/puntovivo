import { and, asc, eq, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import {
  auditLogs,
  companies,
  employeeShiftBreaks,
  employeeShiftCorrections,
  employeeShifts,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import { createServer, type PuntovivoServer } from '../index.js';
import { registerDevice } from '../services/devices/devicesService.js';
import { createEmployeeAttendanceCorrection } from '../services/labor/attendance-corrections.js';
import { zonedWallTimeToIso } from '../services/labor/timezone.js';
import { appRouter } from '../trpc/router.js';
import {
  freshCriticalContext,
  type FreshContextOverrides,
} from './utils/criticalCommandFixture.js';

type EmployeeRole = 'admin' | 'manager' | 'cashier' | 'viewer';

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let siteId: string;

async function createEmployee(role: EmployeeRole = 'cashier') {
  const id = nanoid();
  const email = `attendance-${role}-${id}@example.test`;
  const now = new Date().toISOString();
  await db.insert(users).values({
    id,
    tenantId,
    email,
    name: `Attendance ${role} ${id.slice(0, 4)}`,
    passwordHash: 'not-used-by-router-tests',
    role,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  const registration = await registerDevice(db, {
    tenantId,
    userId: id,
    kind: 'web',
    name: `employee-attendance-${role}`,
  });
  return {
    id,
    email,
    role,
    fresh(overrides?: FreshContextOverrides) {
      return freshCriticalContext({
        db,
        serverApp: server.app,
        tenantId,
        userId: id,
        email,
        role,
        siteId,
        deviceId: registration.deviceId,
        ...overrides,
      });
    },
  };
}

function insertClosedShift(args: {
  userId: string;
  clockedInAt: string;
  clockedOutAt: string;
  breakStart?: string;
  breakEnd?: string;
  siteId?: string;
}) {
  const shiftId = nanoid();
  db.insert(employeeShifts)
    .values({
      id: shiftId,
      tenantId,
      userId: args.userId,
      siteId: args.siteId ?? siteId,
      clockedInAt: args.clockedInAt,
      clockedOutAt: args.clockedOutAt,
      createdAt: args.clockedInAt,
      updatedAt: args.clockedOutAt,
    })
    .run();
  if (args.breakStart && args.breakEnd) {
    db.insert(employeeShiftBreaks)
      .values({
        id: nanoid(),
        tenantId,
        employeeShiftId: shiftId,
        userId: args.userId,
        startedAt: args.breakStart,
        endedAt: args.breakEnd,
        startedByUserId: args.userId,
        endedByUserId: args.userId,
        createdAt: args.breakStart,
        updatedAt: args.breakEnd,
      })
      .run();
  }
  return shiftId;
}

describe('employee attendance and breaks', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    db = getDatabase();
    const seededAdmin = await db
      .select({ tenantId: users.tenantId })
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!seededAdmin) throw new Error('Expected seeded admin user');
    tenantId = seededAdmin.tenantId;
    const seededSite = await db
      .select({ id: sites.id })
      .from(sites)
      .where(eq(sites.tenantId, tenantId))
      .get();
    if (!seededSite) throw new Error('Expected seeded site');
    siteId = seededSite.id;
  });

  afterAll(async () => {
    await server.close();
  });

  it('starts and ends one break, blocks clock-out, and writes atomic audit evidence', async () => {
    const employee = await createEmployee();
    const caller = () => appRouter.createCaller(employee.fresh());
    const shift = await caller().employeeShifts.clockIn({ siteId });

    expect(await caller().employeeShifts.breaks.current()).toBeNull();
    const started = await caller().employeeShifts.breaks.start({});
    expect(started).toMatchObject({
      employeeShiftId: shift.id,
      userId: employee.id,
      endedAt: null,
    });
    expect((await caller().employeeShifts.breaks.current())?.id).toBe(started.id);

    await expect(caller().employeeShifts.breaks.start({})).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_BREAK_ALREADY_ACTIVE' }),
    });
    await expect(caller().employeeShifts.clockOut({})).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_BREAK_ACTIVE' }),
    });

    const ended = await caller().employeeShifts.breaks.end({});
    expect(ended.id).toBe(started.id);
    expect(Date.parse(ended.endedAt!)).toBeGreaterThan(Date.parse(started.startedAt));
    expect(await caller().employeeShifts.breaks.current()).toBeNull();
    await expect(caller().employeeShifts.breaks.end({})).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_BREAK_NOT_ACTIVE' }),
    });
    expect((await caller().employeeShifts.clockOut({})).clockedOutAt).not.toBeNull();

    const evidence = await db
      .select({ action: auditLogs.action, resourceId: auditLogs.resourceId })
      .from(auditLogs)
      .where(
        and(eq(auditLogs.tenantId, tenantId), eq(auditLogs.resourceType, 'employee_shift_break'))
      )
      .orderBy(asc(auditLogs.createdAt), sql`rowid`)
      .all();
    expect(evidence.filter(row => row.resourceId === started.id).map(row => row.action)).toEqual([
      'employee_shift_break.start',
      'employee_shift_break.end',
    ]);
  });

  it('enforces parent identity, interval, one-open-break, and clock-out at the database layer', async () => {
    const employee = await createEmployee();
    const other = await createEmployee();
    const shiftId = nanoid();
    const clockedInAt = '2026-07-14T13:00:00.000Z';
    db.insert(employeeShifts)
      .values({
        id: shiftId,
        tenantId,
        userId: employee.id,
        siteId,
        clockedInAt,
        clockedOutAt: null,
        createdAt: clockedInAt,
        updatedAt: clockedInAt,
      })
      .run();
    const activeBreakId = nanoid();
    db.insert(employeeShiftBreaks)
      .values({
        id: activeBreakId,
        tenantId,
        employeeShiftId: shiftId,
        userId: employee.id,
        startedAt: '2026-07-14T17:00:00.000Z',
        startedByUserId: employee.id,
        createdAt: '2026-07-14T17:00:00.000Z',
        updatedAt: '2026-07-14T17:00:00.000Z',
      })
      .run();

    expect(() =>
      db
        .insert(employeeShiftBreaks)
        .values({
          id: nanoid(),
          tenantId,
          employeeShiftId: shiftId,
          userId: employee.id,
          startedAt: '2026-07-14T18:00:00.000Z',
          startedByUserId: employee.id,
          createdAt: '2026-07-14T18:00:00.000Z',
          updatedAt: '2026-07-14T18:00:00.000Z',
        })
        .run()
    ).toThrow(/UNIQUE constraint failed/);
    expect(() =>
      db
        .insert(employeeShiftBreaks)
        .values({
          id: nanoid(),
          tenantId,
          employeeShiftId: shiftId,
          userId: other.id,
          startedAt: '2026-07-14T18:00:00.000Z',
          endedAt: '2026-07-14T18:30:00.000Z',
          startedByUserId: other.id,
          endedByUserId: other.id,
          createdAt: '2026-07-14T18:00:00.000Z',
          updatedAt: '2026-07-14T18:30:00.000Z',
        })
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_BREAK_(?:TENANT_SCOPE|OUTSIDE_SHIFT)/);
    expect(() =>
      db
        .update(employeeShifts)
        .set({ clockedOutAt: '2026-07-14T22:00:00.000Z' })
        .where(eq(employeeShifts.id, shiftId))
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_BREAK_ACTIVE/);

    db.update(employeeShiftBreaks)
      .set({
        endedAt: '2026-07-14T17:30:00.000Z',
        endedByUserId: employee.id,
        updatedAt: '2026-07-14T17:30:00.000Z',
      })
      .where(eq(employeeShiftBreaks.id, activeBreakId))
      .run();
    expect(() =>
      db
        .update(employeeShifts)
        .set({ clockedOutAt: '2026-07-14T17:15:00.000Z' })
        .where(eq(employeeShifts.id, shiftId))
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_BREAK_OUTSIDE_SHIFT/);
    db.update(employeeShifts)
      .set({ clockedOutAt: '2026-07-14T22:00:00.000Z' })
      .where(eq(employeeShifts.id, shiftId))
      .run();
    expect(() =>
      db
        .insert(employeeShiftBreaks)
        .values({
          id: nanoid(),
          tenantId,
          employeeShiftId: shiftId,
          userId: employee.id,
          startedAt: '2026-07-14T12:00:00.000Z',
          endedAt: '2026-07-14T12:30:00.000Z',
          startedByUserId: employee.id,
          endedByUserId: employee.id,
          createdAt: '2026-07-14T12:00:00.000Z',
          updatedAt: '2026-07-14T12:30:00.000Z',
        })
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_BREAK_OUTSIDE_SHIFT/);
  });

  it('returns paginated weekly attendance with break and worked durations under role gates', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const admin = await createEmployee('admin');
    const viewer = await createEmployee('viewer');
    insertClosedShift({
      userId: cashier.id,
      clockedInAt: '2026-07-14T13:00:00.000Z',
      clockedOutAt: '2026-07-14T22:00:00.000Z',
      breakStart: '2026-07-14T17:00:00.000Z',
      breakEnd: '2026-07-14T17:30:00.000Z',
    });
    insertClosedShift({
      userId: manager.id,
      clockedInAt: '2026-07-14T14:00:00.000Z',
      clockedOutAt: '2026-07-14T15:00:00.000Z',
    });
    insertClosedShift({
      userId: admin.id,
      clockedInAt: '2026-07-14T15:00:00.000Z',
      clockedOutAt: '2026-07-14T16:00:00.000Z',
    });
    insertClosedShift({
      userId: viewer.id,
      clockedInAt: '2026-07-14T16:00:00.000Z',
      clockedOutAt: '2026-07-14T17:00:00.000Z',
    });
    const range = {
      fromDate: '2026-07-14',
      toDate: '2026-07-15',
      page: 1,
      perPage: 10,
    };

    const managerResult = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.list(range);
    const managerUserIds = managerResult.rows.map(row => row.userId);
    expect(managerUserIds).toEqual(expect.arrayContaining([cashier.id, manager.id]));
    expect(managerUserIds).not.toContain(admin.id);
    // Worker evidence survives a role change to viewer. This grants no report
    // access to the worker; manager/admin targeting and read projection agree.
    expect(managerUserIds).toContain(viewer.id);
    expect(managerResult.rows.find(row => row.userId === viewer.id)).toMatchObject({
      elapsedSeconds: 3600,
      breakSeconds: 0,
      workedSeconds: 3600,
      status: 'closed',
    });
    const cashierRow = managerResult.rows.find(row => row.userId === cashier.id);
    expect(cashierRow).toMatchObject({
      elapsedSeconds: 9 * 60 * 60,
      breakSeconds: 30 * 60,
      workedSeconds: 8.5 * 60 * 60,
      status: 'closed',
      overtime: null,
    });
    expect(cashierRow?.breaks).toHaveLength(1);

    const adminResult = await appRouter
      .createCaller(admin.fresh())
      .employeeShifts.attendance.list({ ...range, userId: admin.id });
    expect(adminResult).toMatchObject({ total: 1, page: 1, perPage: 10 });
    expect(adminResult.rows[0]?.userId).toBe(admin.id);
    const adminAll = await appRouter
      .createCaller(admin.fresh())
      .employeeShifts.attendance.list(range);
    expect(adminAll.rows.map(row => row.userId)).toContain(viewer.id);
    const viewerInput = { ...range, userId: viewer.id };
    const viewerRows = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.list(viewerInput);
    const viewerExport = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.export({
        fromDate: range.fromDate,
        toDate: range.toDate,
        userId: viewer.id,
      });
    expect(viewerRows.total).toBe(1);
    expect(viewerRows.rows.map(row => row.userId)).toEqual([viewer.id]);
    expect(viewerExport.total).toBe(1);
    expect(viewerExport.rows.map(row => row.userId)).toEqual([viewer.id]);
    await expect(
      appRouter
        .createCaller(manager.fresh())
        .employeeShifts.attendance.list({ ...range, userId: admin.id })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({
        errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_EMPLOYEE_NOT_FOUND',
      }),
    });
    await expect(
      appRouter.createCaller(viewer.fresh()).employeeShifts.attendance.list(range)
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
  });

  it('exports every effective row in a bounded range without the list pagination ceiling', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    for (let index = 0; index < 101; index += 1) {
      const startMinute = index * 2;
      const clockedInAt = new Date(Date.UTC(2027, 0, 5, 0, startMinute)).toISOString();
      const clockedOutAt = new Date(Date.UTC(2027, 0, 5, 0, startMinute + 1)).toISOString();
      insertClosedShift({ userId: cashier.id, clockedInAt, clockedOutAt });
    }
    const attendance = appRouter.createCaller(manager.fresh()).employeeShifts.attendance;
    const input = {
      fromDate: '2027-01-04',
      toDate: '2027-01-06',
      userId: cashier.id,
    };

    const [page, exported] = await Promise.all([
      attendance.list({ ...input, page: 1, perPage: 100 }),
      attendance.export(input),
    ]);

    expect(page).toMatchObject({ total: 101, page: 1, perPage: 100 });
    expect(page.rows).toHaveLength(100);
    expect(exported.total).toBe(101);
    expect(exported.rows).toHaveLength(101);
    expect(exported).not.toHaveProperty('page');
    expect(exported.rows.every(row => row.userId === cashier.id)).toBe(true);
    await expect(
      attendance.export({
        fromDate: '2027-01-01',
        toDate: '2027-02-02',
        userId: cashier.id,
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_RANGE_INVALID' }),
    });
  });

  it('classifies overtime across every tenant site while displaying the requested site', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const previousLocale = await db
      .select({ countryCode: tenantLocaleSettings.countryCode })
      .from(tenantLocaleSettings)
      .where(eq(tenantLocaleSettings.tenantId, tenantId))
      .get();
    const existingSite = await db
      .select({ companyId: sites.companyId })
      .from(sites)
      .where(eq(sites.id, siteId))
      .get();
    if (!existingSite) throw new Error('Expected seeded company site');
    const secondSiteId = nanoid();
    const now = new Date().toISOString();
    db.insert(sites)
      .values({
        id: secondSiteId,
        tenantId,
        companyId: existingSite.companyId,
        name: 'Attendance Overtime Site',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    if (previousLocale) {
      db.update(tenantLocaleSettings)
        .set({ countryCode: 'CO' })
        .where(eq(tenantLocaleSettings.tenantId, tenantId))
        .run();
    } else {
      db.insert(tenantLocaleSettings).values({ tenantId, countryCode: 'CO' }).run();
    }

    try {
      for (let day = 20; day <= 23; day += 1) {
        insertClosedShift({
          userId: cashier.id,
          clockedInAt: `2026-07-${day}T13:00:00.000Z`,
          clockedOutAt: `2026-07-${day}T21:30:00.000Z`,
        });
      }
      const visibleShiftId = insertClosedShift({
        userId: cashier.id,
        siteId: secondSiteId,
        clockedInAt: '2026-07-24T13:00:00.000Z',
        clockedOutAt: '2026-07-24T22:00:00.000Z',
      });

      const result = await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-20',
        toDate: '2026-07-25',
        siteId: secondSiteId,
      });

      expect(result).toMatchObject({
        total: 1,
        overtimePolicy: {
          supported: true,
          countryCode: 'CO',
          profiles: [
            {
              id: 'CO-2026-42H',
              weeklyRegularSeconds: 42 * 60 * 60,
            },
          ],
        },
      });
      expect(result.rows[0]).toMatchObject({
        id: visibleShiftId,
        overtime: {
          regularSeconds: 8 * 60 * 60,
          overtimeSeconds: 60 * 60,
          premiums: [{ code: 'co_day_overtime', multiplier: 1.25, seconds: 60 * 60 }],
        },
      });
    } finally {
      if (previousLocale) {
        db.update(tenantLocaleSettings)
          .set({ countryCode: previousLocale.countryCode })
          .where(eq(tenantLocaleSettings.tenantId, tenantId))
          .run();
      } else {
        db.delete(tenantLocaleSettings).where(eq(tenantLocaleSettings.tenantId, tenantId)).run();
      }
    }
  });

  it('appends a complete correction snapshot and reports effective evidence without rewriting raw clocks', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const shiftId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: '2026-07-14T13:00:00.000Z',
      clockedOutAt: '2026-07-14T22:00:00.000Z',
      breakStart: '2026-07-14T17:00:00.000Z',
      breakEnd: '2026-07-14T17:30:00.000Z',
    });
    const originalBreak = await db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, shiftId))
      .get();
    if (!originalBreak) throw new Error('Expected correction break fixture');
    const timeZone = (
      await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-14',
        toDate: '2026-07-15',
        userId: cashier.id,
      })
    ).timeZone;
    const correctedClockedInAt = zonedWallTimeToIso('2026-07-14', '08:15', timeZone);
    const correctedClockedOutAt = zonedWallTimeToIso('2026-07-14', '17:30', timeZone);
    const correctedBreakStartedAt = zonedWallTimeToIso('2026-07-14', '12:00', timeZone);
    const correctedBreakEndedAt = zonedWallTimeToIso('2026-07-14', '12:45', timeZone);

    const correction = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftId,
        expectedVersion: 0,
        startDate: '2026-07-14',
        startTime: '08:15',
        endDate: '2026-07-14',
        endTime: '17:30',
        breaks: [
          {
            id: originalBreak.id,
            startDate: '2026-07-14',
            startTime: '12:00',
            endDate: '2026-07-14',
            endTime: '12:45',
          },
        ],
        reason: 'Verified against the signed opening and closing register log.',
      });
    expect(correction).toMatchObject({
      employeeShiftId: shiftId,
      version: 1,
      clockedInAt: correctedClockedInAt,
      clockedOutAt: correctedClockedOutAt,
      breaks: [
        {
          id: originalBreak.id,
          startedAt: correctedBreakStartedAt,
          endedAt: correctedBreakEndedAt,
        },
      ],
    });

    const raw = await db
      .select({
        clockedInAt: employeeShifts.clockedInAt,
        clockedOutAt: employeeShifts.clockedOutAt,
      })
      .from(employeeShifts)
      .where(eq(employeeShifts.id, shiftId))
      .get();
    expect(raw).toEqual({
      clockedInAt: '2026-07-14T13:00:00.000Z',
      clockedOutAt: '2026-07-14T22:00:00.000Z',
    });

    const report = await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
      fromDate: '2026-07-14',
      toDate: '2026-07-15',
      userId: cashier.id,
    });
    expect(report.rows).toHaveLength(1);
    expect(report.rows[0]).toMatchObject({
      id: shiftId,
      clockedInAt: correctedClockedInAt,
      clockedOutAt: correctedClockedOutAt,
      elapsedSeconds: 9.25 * 60 * 60,
      breakSeconds: 45 * 60,
      workedSeconds: 8.5 * 60 * 60,
      original: {
        clockedInAt: '2026-07-14T13:00:00.000Z',
        clockedOutAt: '2026-07-14T22:00:00.000Z',
      },
      correction: {
        version: 1,
        reason: 'Verified against the signed opening and closing register log.',
        createdByUserId: manager.id,
      },
    });
    const exported = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.export({
        fromDate: '2026-07-14',
        toDate: '2026-07-15',
        userId: cashier.id,
      });
    expect(exported.rows).toEqual(
      report.rows.map(({ canCorrect: _c, soleAdminSelfCorrection: _s, ...row }) => row)
    );
    const history = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.corrections.list({ employeeShiftId: shiftId });
    expect(history).toMatchObject([
      { version: 1, createdByUserId: manager.id, createdByName: expect.any(String) },
    ]);
    const audit = await db
      .select({ action: auditLogs.action, after: auditLogs.after })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, shiftId),
          eq(auditLogs.action, 'employee_shift.correct')
        )
      )
      .get();
    expect(audit?.after).toMatchObject({ version: 1, reason: expect.any(String) });
  });

  it('discovers shifts moved into a range and filters superseded correction windows', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const shiftId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: '2026-07-10T13:00:00.000Z',
      clockedOutAt: '2026-07-10T21:00:00.000Z',
    });
    const attendance = appRouter.createCaller(manager.fresh()).employeeShifts.attendance;

    await attendance.corrections.create({
      employeeShiftId: shiftId,
      expectedVersion: 0,
      startDate: '2026-07-14',
      startTime: '08:00',
      endDate: '2026-07-14',
      endTime: '16:00',
      breaks: [],
      reason: 'First review moved the shift into the requested payroll date.',
    });
    await expect(
      attendance.list({
        fromDate: '2026-07-14',
        toDate: '2026-07-15',
        userId: cashier.id,
      })
    ).resolves.toMatchObject({
      total: 1,
      rows: [{ id: shiftId, correction: { version: 1 } }],
    });

    await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
      employeeShiftId: shiftId,
      expectedVersion: 1,
      startDate: '2026-07-16',
      startTime: '08:00',
      endDate: '2026-07-16',
      endTime: '16:00',
      breaks: [],
      reason: 'Second review superseded the prior effective payroll date.',
    });
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-14',
        toDate: '2026-07-15',
        userId: cashier.id,
      })
    ).resolves.toMatchObject({ total: 0, rows: [] });
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-16',
        toDate: '2026-07-17',
        userId: cashier.id,
      })
    ).resolves.toMatchObject({
      total: 1,
      rows: [{ id: shiftId, correction: { version: 2 } }],
    });
  });

  it('rejects stale, active, hidden, and malformed correction writes while keeping snapshots immutable', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const admin = await createEmployee('admin');
    const shiftId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: '2026-07-16T13:00:00.000Z',
      clockedOutAt: '2026-07-16T21:00:00.000Z',
    });
    const input = {
      employeeShiftId: shiftId,
      expectedVersion: 0,
      startDate: '2026-07-16',
      startTime: '08:00',
      endDate: '2026-07-16',
      endTime: '16:00',
      breaks: [],
      reason: 'Approved after reviewing the supervisor attendance note.',
    };
    const created = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.corrections.create(input);
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create(input)
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'STALE_VERSION' }),
    });

    const activeShiftId = nanoid();
    const now = new Date().toISOString();
    db.insert(employeeShifts)
      .values({
        id: activeShiftId,
        tenantId,
        userId: cashier.id,
        siteId,
        clockedInAt: now,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        ...input,
        employeeShiftId: activeShiftId,
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_ACTIVE' }),
    });

    const adminShiftId = insertClosedShift({
      userId: admin.id,
      clockedInAt: '2026-07-17T13:00:00.000Z',
      clockedOutAt: '2026-07-17T21:00:00.000Z',
    });
    await expect(
      appRouter
        .createCaller(manager.fresh())
        .employeeShifts.attendance.corrections.list({ employeeShiftId: adminShiftId })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_NOT_FOUND' }),
    });

    expect(() =>
      db
        .update(employeeShiftCorrections)
        .set({ reason: 'Attempt to rewrite immutable correction evidence.' })
        .where(eq(employeeShiftCorrections.id, created.id))
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_CORRECTION_IMMUTABLE/);
    expect(() =>
      db
        .insert(employeeShiftCorrections)
        .values({
          id: nanoid(),
          tenantId,
          employeeShiftId: shiftId,
          version: 2,
          clockedInAt: '2026-07-16T13:00:00.000Z',
          clockedOutAt: '2026-07-16T21:00:00.000Z',
          breaks: [
            {
              id: nanoid(),
              startedAt: '2026-07-16T20:30:00.000Z',
              endedAt: '2026-07-16T21:30:00.000Z',
            },
          ],
          reason: 'Malformed direct database correction for trigger coverage.',
          createdByUserId: manager.id,
          createdAt: now,
        })
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID/);
    expect(() =>
      db
        .insert(employeeShiftCorrections)
        .values({
          id: nanoid(),
          tenantId,
          employeeShiftId: shiftId,
          version: 2,
          clockedInAt: '2026-07-16T13:00:00.000Z',
          clockedOutAt: '2026-07-16T21:00:00.000Z',
          breaks: [
            {
              // Deliberately omit the required break id at the SQL boundary.
              startedAt: '2026-07-16T16:00:00.000Z',
              endedAt: '2026-07-16T16:30:00.000Z',
            } as never,
          ],
          reason: 'Malformed direct database correction missing a break identity.',
          createdByUserId: manager.id,
          createdAt: now,
        })
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID/);
  });

  it('isolates rows and optional filters from other tenants', async () => {
    const manager = await createEmployee('manager');
    const otherTenantId = nanoid();
    const otherCompanyId = nanoid();
    const otherSiteId = nanoid();
    const otherEmployeeId = nanoid();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Attendance Other Tenant',
        slug: `attendance-other-${nanoid(6).toLowerCase()}`,
        defaultCurrencyCode: 'COP',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(companies)
      .values({
        id: otherCompanyId,
        tenantId: otherTenantId,
        name: 'Attendance Other Company',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(users)
      .values({
        id: otherEmployeeId,
        tenantId: otherTenantId,
        email: `attendance-other-${nanoid()}@example.test`,
        name: 'Other Tenant Employee',
        passwordHash: 'not-used-by-router-tests',
        role: 'cashier',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(sites)
      .values({
        id: otherSiteId,
        tenantId: otherTenantId,
        companyId: otherCompanyId,
        name: 'Other Tenant Site',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(employeeShifts)
      .values({
        id: nanoid(),
        tenantId: otherTenantId,
        userId: otherEmployeeId,
        siteId: otherSiteId,
        clockedInAt: '2026-07-14T13:00:00.000Z',
        clockedOutAt: '2026-07-14T22:00:00.000Z',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const mismatchedSiteShiftId = nanoid();
    db.insert(employeeShifts)
      .values({
        id: mismatchedSiteShiftId,
        tenantId,
        userId: manager.id,
        siteId: otherSiteId,
        clockedInAt: '2026-07-14T13:00:00.000Z',
        clockedOutAt: '2026-07-14T22:00:00.000Z',
        createdAt: now,
        updatedAt: now,
      })
      .run();

    const caller = appRouter.createCaller(manager.fresh()).employeeShifts.attendance;
    const range = { fromDate: '2026-07-14', toDate: '2026-07-15' };
    expect((await caller.list(range)).rows.map(row => row.userId)).not.toContain(otherEmployeeId);
    await expect(caller.list({ ...range, userId: manager.id })).resolves.toMatchObject({
      total: 0,
      rows: [],
    });
    await expect(caller.list({ ...range, userId: otherEmployeeId })).rejects.toMatchObject({
      cause: expect.objectContaining({
        errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_EMPLOYEE_NOT_FOUND',
      }),
    });
    await expect(caller.list({ ...range, siteId: otherSiteId })).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_ATTENDANCE_SITE_NOT_FOUND' }),
    });
  });

  it('impide autocorrección de gerente o admin con otro admin activo y valida autorización primero', async () => {
    const managerA = await createEmployee('manager');
    const managerB = await createEmployee('manager');
    const adminA = await createEmployee('admin');
    const adminB = await createEmployee('admin');

    const managerShiftId = insertClosedShift({
      userId: managerA.id,
      clockedInAt: '2026-07-18T13:00:00.000Z',
      clockedOutAt: '2026-07-18T21:00:00.000Z',
    });
    const adminShiftId = insertClosedShift({
      userId: adminA.id,
      clockedInAt: '2026-07-18T13:00:00.000Z',
      clockedOutAt: '2026-07-18T21:00:00.000Z',
    });
    const managerActiveShiftId = nanoid();
    const activeStart = '2026-07-19T13:00:00.000Z';
    db.insert(employeeShifts)
      .values({
        id: managerActiveShiftId,
        tenantId,
        userId: managerA.id,
        siteId,
        clockedInAt: activeStart,
        createdAt: activeStart,
        updatedAt: activeStart,
      })
      .run();

    // Even with an invalid window (end before start), self-forbidden must trigger first.
    await expect(
      appRouter.createCaller(managerA.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: managerShiftId,
        expectedVersion: 0,
        startDate: '2026-07-18',
        startTime: '16:00',
        endDate: '2026-07-18',
        endTime: '08:00',
        breaks: [],
        reason: 'Intento de autocorrección con ventana inválida.',
      })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_SELF_FORBIDDEN' }),
    });

    // Admin with another active admin in the same tenant cannot self-correct.
    await expect(
      appRouter.createCaller(adminA.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: adminShiftId,
        expectedVersion: 0,
        startDate: '2026-07-18',
        startTime: '08:00',
        endDate: '2026-07-18',
        endTime: '16:30',
        breaks: [],
        reason: 'Intento de autocorrección existiendo otro administrador activo.',
      })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_SELF_FORBIDDEN' }),
    });

    // Another manager can correct managerA's shift, and another admin can correct adminA's shift.
    await expect(
      appRouter.createCaller(managerB.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: managerShiftId,
        expectedVersion: 0,
        startDate: '2026-07-18',
        startTime: '08:00',
        endDate: '2026-07-18',
        endTime: '16:30',
        breaks: [],
        reason: 'Corrección revisada por otro gerente autorizado.',
      })
    ).resolves.toMatchObject({ version: 1 });

    await expect(
      appRouter.createCaller(adminB.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: adminShiftId,
        expectedVersion: 0,
        startDate: '2026-07-18',
        startTime: '08:00',
        endDate: '2026-07-18',
        endTime: '16:30',
        breaks: [],
        reason: 'Corrección revisada por otro administrador activo.',
      })
    ).resolves.toMatchObject({ version: 1 });

    // attendance.list emits canCorrect=false and soleAdminSelfCorrection=false on own closed and active shifts.
    const managerList = await appRouter
      .createCaller(managerA.fresh())
      .employeeShifts.attendance.list({
        fromDate: '2026-07-18',
        toDate: '2026-07-20',
        userId: managerA.id,
      });
    const closedRow = managerList.rows.find(row => row.id === managerShiftId);
    const activeRow = managerList.rows.find(row => row.id === managerActiveShiftId);
    expect(closedRow).toMatchObject({ canCorrect: false, soleAdminSelfCorrection: false });
    expect(activeRow).toMatchObject({ canCorrect: false, soleAdminSelfCorrection: false });
  });

  it('permite autocorrección auditada al único administrador activo en un negocio aislado', async () => {
    const isoTenantId = nanoid();
    const isoCompanyId = nanoid();
    const isoSiteId = nanoid();
    const soleAdminId = nanoid();
    const inactiveAdminId = nanoid();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: isoTenantId,
        name: 'Sole Admin Tenant',
        slug: `sole-admin-${nanoid(6).toLowerCase()}`,
        defaultCurrencyCode: 'COP',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(companies)
      .values({
        id: isoCompanyId,
        tenantId: isoTenantId,
        name: 'Sole Admin Co',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(sites)
      .values({
        id: isoSiteId,
        tenantId: isoTenantId,
        companyId: isoCompanyId,
        name: 'Sole Admin Site',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(tenantLocaleSettings)
      .values({
        tenantId: isoTenantId,
        countryCode: 'CO',
        version: 1,
        updatedAt: now,
      })
      .run();
    const soleEmail = `sole-admin-${soleAdminId}@example.test`;
    db.insert(users)
      .values([
        {
          id: soleAdminId,
          tenantId: isoTenantId,
          email: soleEmail,
          name: 'Único Admin',
          passwordHash: 'not-used',
          role: 'admin',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: inactiveAdminId,
          tenantId: isoTenantId,
          email: `inactive-admin-${inactiveAdminId}@example.test`,
          name: 'Admin Inactivo',
          passwordHash: 'not-used',
          role: 'admin',
          isActive: false,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();
    const registration = await registerDevice(db, {
      tenantId: isoTenantId,
      userId: soleAdminId,
      kind: 'web',
      name: 'sole-admin-device',
    });
    const soleAdminCtx = () =>
      freshCriticalContext({
        db,
        serverApp: server.app,
        tenantId: isoTenantId,
        userId: soleAdminId,
        email: soleEmail,
        role: 'admin',
        siteId: isoSiteId,
        deviceId: registration.deviceId,
      });

    const closedShiftId = nanoid();
    const activeShiftId = nanoid();
    db.insert(employeeShifts)
      .values([
        {
          id: closedShiftId,
          tenantId: isoTenantId,
          userId: soleAdminId,
          siteId: isoSiteId,
          clockedInAt: '2026-07-18T13:00:00.000Z',
          clockedOutAt: '2026-07-18T21:00:00.000Z',
          createdAt: '2026-07-18T13:00:00.000Z',
          updatedAt: '2026-07-18T21:00:00.000Z',
        },
        {
          id: activeShiftId,
          tenantId: isoTenantId,
          userId: soleAdminId,
          siteId: isoSiteId,
          clockedInAt: '2026-07-19T13:00:00.000Z',
          clockedOutAt: null,
          createdAt: '2026-07-19T13:00:00.000Z',
          updatedAt: '2026-07-19T13:00:00.000Z',
        },
      ])
      .run();

    // Active admins exist in the default tenant, but tenant scoping must ignore them;
    // inactiveAdminId in the same tenant is inactive and must not block the exception.
    const listed = await appRouter.createCaller(soleAdminCtx()).employeeShifts.attendance.list({
      fromDate: '2026-07-18',
      toDate: '2026-07-20',
    });
    expect(listed.rows.find(row => row.id === closedShiftId)).toMatchObject({
      canCorrect: true,
      soleAdminSelfCorrection: true,
    });
    expect(listed.rows.find(row => row.id === activeShiftId)).toMatchObject({
      canCorrect: false,
      soleAdminSelfCorrection: false,
    });

    const created = await appRouter
      .createCaller(soleAdminCtx())
      .employeeShifts.attendance.corrections.create({
        employeeShiftId: closedShiftId,
        expectedVersion: 0,
        startDate: '2026-07-18',
        startTime: '08:00',
        endDate: '2026-07-18',
        endTime: '16:30',
        breaks: [],
        reason: 'Ajuste de cierre propio como único administrador activo.',
      });
    expect(created.version).toBe(1);

    const audit = db
      .select({ metadata: auditLogs.metadata })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, isoTenantId),
          eq(auditLogs.resourceId, closedShiftId),
          eq(auditLogs.action, 'employee_shift.correct')
        )
      )
      .get();
    expect(audit?.metadata).toMatchObject({
      selfCorrection: true,
      soleAdminException: true,
    });
  });

  it('rechaza correcciones con salida futura y acepta salida exacta igual a la hora actual', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const shiftId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: '2026-07-20T13:00:00.000Z',
      clockedOutAt: '2026-07-20T21:00:00.000Z',
    });

    // Router call rejects far future.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftId,
        expectedVersion: 0,
        startDate: '2030-11-15',
        startTime: '08:00',
        endDate: '2030-11-15',
        endTime: '16:00',
        breaks: [],
        reason: 'Intento de registrar asistencia en fecha futura.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_FUTURE' }),
    });

    // Direct service call with deterministic clock: +1 min rejected, exact === now accepted.
    const timeZone = (
      await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-20',
        toDate: '2026-07-21',
        userId: cashier.id,
      })
    ).timeZone;
    const fixedNow = new Date(zonedWallTimeToIso('2026-07-20', '16:00', timeZone));
    await expect(
      createEmployeeAttendanceCorrection(
        {
          db,
          tenantId,
          actor: { id: manager.id, role: 'manager' },
          operationId: nanoid(),
          now: () => fixedNow,
        },
        {
          employeeShiftId: shiftId,
          expectedVersion: 0,
          startDate: '2026-07-20',
          startTime: '08:00',
          endDate: '2026-07-20',
          endTime: '16:01',
          breaks: [],
          reason: 'Salida un minuto después del reloj del servidor.',
        }
      )
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_FUTURE' }),
    });

    const exactNow = await createEmployeeAttendanceCorrection(
      {
        db,
        tenantId,
        actor: { id: manager.id, role: 'manager' },
        operationId: nanoid(),
        now: () => fixedNow,
      },
      {
        employeeShiftId: shiftId,
        expectedVersion: 0,
        startDate: '2026-07-20',
        startTime: '08:00',
        endDate: '2026-07-20',
        endTime: '16:00',
        breaks: [],
        reason: 'Salida exacta al momento actual del servidor.',
      }
    );
    expect(exactNow.version).toBe(1);
    expect(exactNow.createdAt).toBe(fixedNow.toISOString());
  });

  it('bloquea traslapes con turnos efectivos, activos o de otra sede y permite contiguos, nocturnos y sub-minuto', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const otherCashier = await createEmployee('cashier');
    const timeZone = (
      await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-21',
        toDate: '2026-07-22',
        userId: cashier.id,
      })
    ).timeZone;
    const at = (date: string, time: string, seconds = 0) =>
      new Date(
        Date.parse(zonedWallTimeToIso(date, time, timeZone)) + seconds * 1_000
      ).toISOString();

    // Second site in the same tenant for cross-site overlap coverage.
    const secondSiteId = nanoid();
    const companyRow = db
      .select({ companyId: sites.companyId })
      .from(sites)
      .where(eq(sites.id, siteId))
      .get();
    const nowIso = new Date().toISOString();
    db.insert(sites)
      .values({
        id: secondSiteId,
        tenantId,
        companyId: companyRow!.companyId,
        name: 'Sede Norte Traslape',
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();

    const shiftA = insertClosedShift({
      userId: cashier.id,
      clockedInAt: at('2026-07-21', '08:00'),
      clockedOutAt: at('2026-07-21', '12:00'),
    });
    const shiftBIn = at('2026-07-21', '13:00');
    const shiftBOut = at('2026-07-21', '17:00');
    const shiftB = insertClosedShift({
      userId: cashier.id,
      clockedInAt: shiftBIn,
      clockedOutAt: shiftBOut,
    });
    const shiftOtherSiteIn = at('2026-07-22', '08:00');
    const shiftOtherSiteOut = at('2026-07-22', '12:00');
    const shiftOtherSite = insertClosedShift({
      userId: cashier.id,
      siteId: secondSiteId,
      clockedInAt: shiftOtherSiteIn,
      clockedOutAt: shiftOtherSiteOut,
    });
    // Another employee's shift in the same window must never conflict.
    insertClosedShift({
      userId: otherCashier.id,
      clockedInAt: at('2026-07-21', '08:00'),
      clockedOutAt: at('2026-07-21', '17:00'),
    });

    // (a) Overlap against uncorrected closed shiftB.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftA,
        expectedVersion: 0,
        startDate: '2026-07-21',
        startTime: '08:00',
        endDate: '2026-07-21',
        endTime: '14:00',
        breaks: [],
        reason: 'Intento de extender turno A sobre turno B.',
      })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      cause: expect.objectContaining({
        errorCode: 'EMPLOYEE_SHIFT_CORRECTION_OVERLAP',
        details: {
          conflictingShiftId: shiftB,
          conflictingClockedInAt: shiftBIn,
          conflictingClockedOutAt: shiftBOut,
        },
      }),
    });

    // Contiguous end === next start (13:00 === 13:00) is valid.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftA,
        expectedVersion: 0,
        startDate: '2026-07-21',
        startTime: '08:00',
        endDate: '2026-07-21',
        endTime: '13:00',
        breaks: [],
        reason: 'Turno A contiguo exacto al inicio del turno B.',
      })
    ).resolves.toMatchObject({ version: 1 });

    // (b) Move shiftB to 14:00-18:00 (v1) then to 15:00-19:00 (v2):
    // neither raw (13:00-17:00) nor superseded v1 (14:00-18:00) should cause false positives on 13:00-15:00,
    // while overlapping effective v2 (15:00-19:00) must reject.
    await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
      employeeShiftId: shiftB,
      expectedVersion: 0,
      startDate: '2026-07-21',
      startTime: '14:00',
      endDate: '2026-07-21',
      endTime: '18:00',
      breaks: [],
      reason: 'Primera corrección del turno B para mover su horario.',
    });
    await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
      employeeShiftId: shiftB,
      expectedVersion: 1,
      startDate: '2026-07-21',
      startTime: '15:00',
      endDate: '2026-07-21',
      endTime: '19:00',
      breaks: [],
      reason: 'Segunda corrección del turno B que reemplaza la versión 1.',
    });

    // Extending shiftA into 08:00-15:00 touches v2 boundary (valid; raw and v1 must not false-positive).
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftA,
        expectedVersion: 1,
        startDate: '2026-07-21',
        startTime: '08:00',
        endDate: '2026-07-21',
        endTime: '15:00',
        breaks: [],
        reason: 'Ampliación contigua al nuevo horario efectivo v2 de B.',
      })
    ).resolves.toMatchObject({ version: 2 });

    // Extending shiftA into 15:30 overlaps shiftB's effective v2 window.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftA,
        expectedVersion: 2,
        startDate: '2026-07-21',
        startTime: '08:00',
        endDate: '2026-07-21',
        endTime: '15:30',
        breaks: [],
        reason: 'Intento de traslape contra versión efectiva v2 de B.',
      })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      cause: expect.objectContaining({
        errorCode: 'EMPLOYEE_SHIFT_CORRECTION_OVERLAP',
        details: {
          conflictingShiftId: shiftB,
          conflictingClockedInAt: at('2026-07-21', '15:00'),
          conflictingClockedOutAt: at('2026-07-21', '19:00'),
        },
      }),
    });

    // (d) Cross-site overlap on the next day (shiftOtherSite is 08:00-12:00 on 2026-07-22).
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftB,
        expectedVersion: 2,
        startDate: '2026-07-22',
        startTime: '07:00',
        endDate: '2026-07-22',
        endTime: '09:00',
        breaks: [],
        reason: 'Intento de traslape con turno en otra sede del negocio.',
      })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      cause: expect.objectContaining({
        errorCode: 'EMPLOYEE_SHIFT_CORRECTION_OVERLAP',
        details: {
          conflictingShiftId: shiftOtherSite,
          conflictingClockedInAt: shiftOtherSiteIn,
          conflictingClockedOutAt: shiftOtherSiteOut,
        },
      }),
    });

    // Overnight shift crossing midnight succeeds when non-overlapping (2026-07-22 22:00 -> 2026-07-23 06:00).
    const overnightShift = insertClosedShift({
      userId: cashier.id,
      clockedInAt: at('2026-07-23', '00:00'),
      clockedOutAt: at('2026-07-23', '06:00'),
    });
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: overnightShift,
        expectedVersion: 0,
        startDate: '2026-07-22',
        startTime: '22:00',
        endDate: '2026-07-23',
        endTime: '06:00',
        breaks: [],
        reason: 'Ajuste de turno nocturno que cruza medianoche sin traslape.',
      })
    ).resolves.toMatchObject({ version: 1 });

    // (c) Active/open shift overlap (clockedOutAt === null).
    const openShiftId = nanoid();
    const openStart = at('2026-07-24', '08:00');
    db.insert(employeeShifts)
      .values({
        id: openShiftId,
        tenantId,
        userId: cashier.id,
        siteId,
        clockedInAt: openStart,
        clockedOutAt: null,
        createdAt: openStart,
        updatedAt: openStart,
      })
      .run();
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: overnightShift,
        expectedVersion: 1,
        startDate: '2026-07-24',
        startTime: '07:00',
        endDate: '2026-07-24',
        endTime: '09:00',
        breaks: [],
        reason: 'Intento de traslape contra un turno actualmente abierto.',
      })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      cause: expect.objectContaining({
        errorCode: 'EMPLOYEE_SHIFT_CORRECTION_OVERLAP',
        details: {
          conflictingShiftId: openShiftId,
          conflictingClockedInAt: openStart,
          conflictingClockedOutAt: null,
        },
      }),
    });

    // Sub-minute back-to-back punches + untouched sub-minute break must preserve instants.
    const subMinCashier = await createEmployee('cashier');
    insertClosedShift({
      userId: subMinCashier.id,
      clockedInAt: at('2026-07-25', '08:00'),
      clockedOutAt: at('2026-07-25', '12:00', 32),
    });
    const subMinIn = at('2026-07-25', '12:00', 50);
    const subMinOut = at('2026-07-25', '16:00', 10);
    const subMinBreakStart = at('2026-07-25', '13:00', 5);
    const subMinBreakEnd = at('2026-07-25', '13:00', 40);
    const subMinShiftB = insertClosedShift({
      userId: subMinCashier.id,
      clockedInAt: subMinIn,
      clockedOutAt: subMinOut,
      breakStart: subMinBreakStart,
      breakEnd: subMinBreakEnd,
    });
    const existingBreak = db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, subMinShiftB))
      .get();

    const subMinCorrection = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.corrections.create({
        employeeShiftId: subMinShiftB,
        expectedVersion: 0,
        startDate: '2026-07-25',
        startTime: '12:00',
        endDate: '2026-07-25',
        endTime: '16:00',
        breaks: [
          {
            id: existingBreak!.id,
            startDate: '2026-07-25',
            startTime: '13:00',
            endDate: '2026-07-25',
            endTime: '13:00',
          },
          {
            startDate: '2026-07-25',
            startTime: '14:00',
            endDate: '2026-07-25',
            endTime: '14:15',
          },
        ],
        reason: 'Se agrega segunda pausa sin alterar los límites sub-minuto.',
      });
    expect(subMinCorrection.clockedInAt).toBe(subMinIn);
    expect(subMinCorrection.clockedOutAt).toBe(subMinOut);
    expect(subMinCorrection.breaks[0]).toEqual({
      id: existingBreak!.id,
      startedAt: subMinBreakStart,
      endedAt: subMinBreakEnd,
    });

    // Legacy overlapping shifts can be repaired by moving one shift out of the other's window.
    const legacyCashier = await createEmployee('cashier');
    const legacyShift1 = insertClosedShift({
      userId: legacyCashier.id,
      clockedInAt: at('2026-07-26', '08:00'),
      clockedOutAt: at('2026-07-26', '14:00'),
    });
    insertClosedShift({
      userId: legacyCashier.id,
      clockedInAt: at('2026-07-26', '12:00'),
      clockedOutAt: at('2026-07-26', '17:00'),
    });
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: legacyShift1,
        expectedVersion: 0,
        startDate: '2026-07-26',
        startTime: '08:00',
        endDate: '2026-07-26',
        endTime: '12:00',
        breaks: [],
        reason: 'Reparación de traslape histórico dejando ambos turnos contiguos.',
      })
    ).resolves.toMatchObject({ version: 1 });
  });

  it('preserva instantes sin modificar durante el cambio de horario DST fall-back en America/Santiago', async () => {
    const dstTenantId = nanoid();
    const dstCompanyId = nanoid();
    const dstSiteId = nanoid();
    const dstManagerId = nanoid();
    const dstCashierId = nanoid();
    const nowIso = new Date().toISOString();

    db.insert(tenants)
      .values({
        id: dstTenantId,
        name: 'DST Tenant Santiago',
        slug: `dst-santiago-${nanoid(6).toLowerCase()}`,
        defaultCurrencyCode: 'COP',
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(companies)
      .values({
        id: dstCompanyId,
        tenantId: dstTenantId,
        name: 'DST Co',
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(sites)
      .values({
        id: dstSiteId,
        tenantId: dstTenantId,
        companyId: dstCompanyId,
        name: 'Sede Santiago',
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(tenantLocaleSettings)
      .values({
        tenantId: dstTenantId,
        countryCode: 'CO',
        timezoneOverride: 'America/Santiago',
        version: 1,
        updatedAt: nowIso,
      })
      .run();
    db.insert(users)
      .values([
        {
          id: dstManagerId,
          tenantId: dstTenantId,
          email: `dst-manager-${dstManagerId}@example.test`,
          name: 'Gerente Santiago',
          passwordHash: 'not-used',
          role: 'manager',
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: dstCashierId,
          tenantId: dstTenantId,
          email: `dst-cashier-${dstCashierId}@example.test`,
          name: 'Cajero Santiago',
          passwordHash: 'not-used',
          role: 'cashier',
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
      ])
      .run();

    const insertDstShift = (args: {
      clockedInAt: string;
      clockedOutAt: string;
      breakStart?: string;
      breakEnd?: string;
    }) => {
      const id = nanoid();
      db.insert(employeeShifts)
        .values({
          id,
          tenantId: dstTenantId,
          userId: dstCashierId,
          siteId: dstSiteId,
          clockedInAt: args.clockedInAt,
          clockedOutAt: args.clockedOutAt,
          createdAt: args.clockedInAt,
          updatedAt: args.clockedOutAt,
        })
        .run();
      let breakId: string | undefined;
      if (args.breakStart && args.breakEnd) {
        breakId = nanoid();
        db.insert(employeeShiftBreaks)
          .values({
            id: breakId,
            tenantId: dstTenantId,
            employeeShiftId: id,
            userId: dstCashierId,
            startedAt: args.breakStart,
            endedAt: args.breakEnd,
            startedByUserId: dstCashierId,
            endedByUserId: dstCashierId,
            createdAt: args.breakStart,
            updatedAt: args.breakEnd,
          })
          .run();
      }
      return { id, breakId };
    };

    const fixedNow = new Date('2026-04-06T00:00:00.000Z');
    const dstCtx = () => ({
      db,
      tenantId: dstTenantId,
      actor: { id: dstManagerId, role: 'manager' as const },
      operationId: nanoid(),
      now: () => fixedNow,
    });

    // (a) Shift 20:00 -03 to 23:30:15 -04 with untouched break in second repeated hour:
    // adding a break must preserve 03:30:15Z instead of dropping 1h to 02:30:00Z.
    const shiftA = insertDstShift({
      clockedInAt: '2026-04-04T23:00:00.000Z',
      clockedOutAt: '2026-04-05T03:30:15.000Z',
      breakStart: '2026-04-05T03:10:05.000Z',
      breakEnd: '2026-04-05T03:20:45.000Z',
    });
    const corrA = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: shiftA.id,
      expectedVersion: 0,
      startDate: '2026-04-04',
      startTime: '20:00',
      endDate: '2026-04-04',
      endTime: '23:30',
      breaks: [
        {
          startDate: '2026-04-04',
          startTime: '21:00',
          endDate: '2026-04-04',
          endTime: '21:30',
        },
        {
          id: shiftA.breakId!,
          startDate: '2026-04-04',
          startTime: '23:10',
          endDate: '2026-04-04',
          endTime: '23:20',
        },
      ],
      reason: 'Se agrega pausa nocturna sin perder la hora repetida de DST.',
    });
    expect(corrA.clockedInAt).toBe('2026-04-04T23:00:00.000Z');
    expect(corrA.clockedOutAt).toBe('2026-04-05T03:30:15.000Z');
    expect(corrA.breaks).toContainEqual({
      id: shiftA.breakId!,
      startedAt: '2026-04-05T03:10:05.000Z',
      endedAt: '2026-04-05T03:20:45.000Z',
    });

    // (b) Shift 1 ends 23:15 -03 (02:15Z), Shift 2 starts 23:10 -04 (03:10Z):
    // editing Shift 2 end must keep start at 03:10Z without false overlap against Shift 1.
    const dstCashier2Id = nanoid();
    db.insert(users)
      .values({
        id: dstCashier2Id,
        tenantId: dstTenantId,
        email: `dst-cashier2-${dstCashier2Id}@example.test`,
        name: 'Cajero Santiago 2',
        passwordHash: 'not-used',
        role: 'cashier',
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    const shiftB1Id = nanoid();
    const shiftB2Id = nanoid();
    db.insert(employeeShifts)
      .values([
        {
          id: shiftB1Id,
          tenantId: dstTenantId,
          userId: dstCashier2Id,
          siteId: dstSiteId,
          clockedInAt: '2026-04-04T22:00:00.000Z',
          clockedOutAt: '2026-04-05T02:15:00.000Z',
          createdAt: '2026-04-04T22:00:00.000Z',
          updatedAt: '2026-04-05T02:15:00.000Z',
        },
        {
          id: shiftB2Id,
          tenantId: dstTenantId,
          userId: dstCashier2Id,
          siteId: dstSiteId,
          clockedInAt: '2026-04-05T03:10:00.000Z',
          clockedOutAt: '2026-04-05T05:00:00.000Z',
          createdAt: '2026-04-05T03:10:00.000Z',
          updatedAt: '2026-04-05T05:00:00.000Z',
        },
      ])
      .run();

    const corrB2 = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: shiftB2Id,
      expectedVersion: 0,
      startDate: '2026-04-04',
      startTime: '23:10',
      endDate: '2026-04-05',
      endTime: '00:30',
      breaks: [],
      reason: 'Ajuste de salida del segundo turno en cambio de horario.',
    });
    expect(corrB2.clockedInAt).toBe('2026-04-05T03:10:00.000Z');
    expect(corrB2.clockedOutAt).toBe('2026-04-05T04:30:00.000Z');

    // (c) Shift spanning 23:45 -03 (02:45Z) to 23:15 -04 (03:15Z):
    // saving with unchanged endpoints must not invert the window into invalid duration.
    const dstCashier3Id = nanoid();
    db.insert(users)
      .values({
        id: dstCashier3Id,
        tenantId: dstTenantId,
        email: `dst-cashier3-${dstCashier3Id}@example.test`,
        name: 'Cajero Santiago 3',
        passwordHash: 'not-used',
        role: 'cashier',
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    const shiftCId = nanoid();
    db.insert(employeeShifts)
      .values({
        id: shiftCId,
        tenantId: dstTenantId,
        userId: dstCashier3Id,
        siteId: dstSiteId,
        clockedInAt: '2026-04-05T02:45:00.000Z',
        clockedOutAt: '2026-04-05T03:15:00.000Z',
        createdAt: '2026-04-05T02:45:00.000Z',
        updatedAt: '2026-04-05T03:15:00.000Z',
      })
      .run();

    const corrC = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: shiftCId,
      expectedVersion: 0,
      startDate: '2026-04-04',
      startTime: '23:45',
      endDate: '2026-04-04',
      endTime: '23:15',
      breaks: [],
      reason: 'Confirmación de turno corto que cruza el retroceso DST.',
    });
    expect(corrC.clockedInAt).toBe('2026-04-05T02:45:00.000Z');
    expect(corrC.clockedOutAt).toBe('2026-04-05T03:15:00.000Z');
  });

  it('alinea límites de pausas en el mismo minuto sin romper turnos contiguos, cierre futuro ni orden', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const timeZone = (
      await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-27',
        toDate: '2026-07-29',
        userId: cashier.id,
      })
    ).timeZone;
    const at = (date: string, time: string, seconds = 0) =>
      new Date(
        Date.parse(zonedWallTimeToIso(date, time, timeZone)) + seconds * 1_000
      ).toISOString();

    // (a) Trimming shift endTime to 12:30 when untouched break B1 ended at 12:30:45:
    // clamps B1.endedAt down to 12:30:00 without pushing shift end past now (12:30:20).
    const shiftAIn = at('2026-07-27', '08:00', 10);
    const shiftAOut = at('2026-07-27', '16:00', 50);
    const breakAStart = at('2026-07-27', '12:00', 10);
    const breakAEnd = at('2026-07-27', '12:30', 45);
    const shiftAId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: shiftAIn,
      clockedOutAt: shiftAOut,
      breakStart: breakAStart,
      breakEnd: breakAEnd,
    });
    const breakA = db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, shiftAId))
      .get();

    const fixedNowA = new Date(at('2026-07-27', '12:30', 20));
    const trimmed = await createEmployeeAttendanceCorrection(
      {
        db,
        tenantId,
        actor: { id: manager.id, role: 'manager' },
        operationId: nanoid(),
        now: () => fixedNowA,
      },
      {
        employeeShiftId: shiftAId,
        expectedVersion: 0,
        startDate: '2026-07-27',
        startTime: '08:00',
        endDate: '2026-07-27',
        endTime: '12:30',
        breaks: [
          {
            id: breakA!.id,
            startDate: '2026-07-27',
            startTime: '12:00',
            endDate: '2026-07-27',
            endTime: '12:30',
          },
        ],
        reason: 'Recorte de salida al minuto exacto del cierre de pausa.',
      }
    );
    expect(trimmed.clockedInAt).toBe(shiftAIn);
    expect(trimmed.clockedOutAt).toBe(at('2026-07-27', '12:30', 0));
    expect(trimmed.breaks).toEqual([
      {
        id: breakA!.id,
        startedAt: breakAStart,
        endedAt: at('2026-07-27', '12:30', 0),
      },
    ]);

    // (b) Adding a break at 08:00-08:30 on a shift starting 08:00:45 (with back-to-back prior shift
    // ending 08:00:30) and adding B2 at 12:30-13:00 after preserved B1 ending 12:30:45.
    const cashierB = await createEmployee('cashier');
    insertClosedShift({
      userId: cashierB.id,
      clockedInAt: at('2026-07-28', '04:00', 0),
      clockedOutAt: at('2026-07-28', '08:00', 30),
    });
    const shiftBIn = at('2026-07-28', '08:00', 45);
    const shiftBOut = at('2026-07-28', '16:00', 10);
    const b1Start = at('2026-07-28', '12:00', 10);
    const b1End = at('2026-07-28', '12:30', 45);
    const shiftBId = insertClosedShift({
      userId: cashierB.id,
      clockedInAt: shiftBIn,
      clockedOutAt: shiftBOut,
      breakStart: b1Start,
      breakEnd: b1End,
    });
    const b1 = db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, shiftBId))
      .get();

    const aligned = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftBId,
        expectedVersion: 0,
        startDate: '2026-07-28',
        startTime: '08:00',
        endDate: '2026-07-28',
        endTime: '16:00',
        breaks: [
          {
            startDate: '2026-07-28',
            startTime: '08:00',
            endDate: '2026-07-28',
            endTime: '08:30',
          },
          {
            id: b1!.id,
            startDate: '2026-07-28',
            startTime: '12:00',
            endDate: '2026-07-28',
            endTime: '12:30',
          },
          {
            startDate: '2026-07-28',
            startTime: '12:30',
            endDate: '2026-07-28',
            endTime: '13:00',
          },
        ],
        reason: 'Pausas alineadas al inicio preservado y al fin de pausa previa.',
      });
    expect(aligned.clockedInAt).toBe(shiftBIn);
    expect(aligned.clockedOutAt).toBe(shiftBOut);
    expect(aligned.breaks).toHaveLength(3);
    expect(aligned.breaks[0]).toMatchObject({
      startedAt: shiftBIn,
      endedAt: at('2026-07-28', '08:30', 0),
    });
    expect(aligned.breaks[1]).toEqual({
      id: b1!.id,
      startedAt: b1Start,
      endedAt: b1End,
    });
    expect(aligned.breaks[2]).toMatchObject({
      startedAt: b1End,
      endedAt: at('2026-07-28', '13:00', 0),
    });

    // (c) Real violations remain rejected: earlier-minute break, zero-duration aligned break,
    // and trimming shift end over a sub-minute break that starts after :00.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftBId,
        expectedVersion: 1,
        startDate: '2026-07-28',
        startTime: '08:00',
        endDate: '2026-07-28',
        endTime: '16:00',
        breaks: [
          {
            id: b1!.id,
            startDate: '2026-07-28',
            startTime: '12:00',
            endDate: '2026-07-28',
            endTime: '12:30',
          },
          {
            startDate: '2026-07-28',
            startTime: '12:29',
            endDate: '2026-07-28',
            endTime: '13:00',
          },
        ],
        reason: 'Intento de pausa solapada un minuto antes.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID' }),
    });

    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftBId,
        expectedVersion: 1,
        startDate: '2026-07-28',
        startTime: '08:00',
        endDate: '2026-07-28',
        endTime: '16:00',
        breaks: [
          {
            startDate: '2026-07-28',
            startTime: '08:00',
            endDate: '2026-07-28',
            endTime: '08:00',
          },
        ],
        reason: 'Intento de pausa de duración cero en el minuto de entrada.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID' }),
    });

    const shiftCId = insertClosedShift({
      userId: cashierB.id,
      clockedInAt: at('2026-07-29', '08:00', 10),
      clockedOutAt: at('2026-07-29', '16:00', 50),
      breakStart: at('2026-07-29', '12:30', 10),
      breakEnd: at('2026-07-29', '12:30', 45),
    });
    const breakC = db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, shiftCId))
      .get();
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftCId,
        expectedVersion: 0,
        startDate: '2026-07-29',
        startTime: '08:00',
        endDate: '2026-07-29',
        endTime: '12:30',
        breaks: [
          {
            id: breakC!.id,
            startDate: '2026-07-29',
            startTime: '12:30',
            endDate: '2026-07-29',
            endTime: '12:30',
          },
        ],
        reason: 'Recorte que deja una pausa sub-minuto fuera del turno.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID' }),
    });
  });

  it('rechaza turnos y pausas editados al mismo minuto aunque el cierre preserve segundos', async () => {
    const manager = await createEmployee('manager');
    const cashier = await createEmployee('cashier');
    const timeZone = (
      await appRouter.createCaller(manager.fresh()).employeeShifts.attendance.list({
        fromDate: '2026-07-30',
        toDate: '2026-07-31',
        userId: cashier.id,
      })
    ).timeZone;
    const at = (date: string, time: string, seconds = 0) =>
      new Date(
        Date.parse(zonedWallTimeToIso(date, time, timeZone)) + seconds * 1_000
      ).toISOString();

    const shiftId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: at('2026-07-30', '08:00', 10),
      clockedOutAt: at('2026-07-30', '16:00', 45),
      breakStart: at('2026-07-30', '12:00', 10),
      breakEnd: at('2026-07-30', '12:30', 45),
    });
    const breakRow = db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, shiftId))
      .get();

    // Moving shift start to the same HH:mm as preserved end (:45s) must fail.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftId,
        expectedVersion: 0,
        startDate: '2026-07-30',
        startTime: '16:00',
        endDate: '2026-07-30',
        endTime: '16:00',
        breaks: [],
        reason: 'Intento de turno de cero minutos aprovechando segundos preservados.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_WINDOW_INVALID' }),
    });

    // Moving break start to the same HH:mm as preserved break end (:45s) must fail.
    await expect(
      appRouter.createCaller(manager.fresh()).employeeShifts.attendance.corrections.create({
        employeeShiftId: shiftId,
        expectedVersion: 0,
        startDate: '2026-07-30',
        startTime: '08:00',
        endDate: '2026-07-30',
        endTime: '16:00',
        breaks: [
          {
            id: breakRow!.id,
            startDate: '2026-07-30',
            startTime: '12:30',
            endDate: '2026-07-30',
            endTime: '12:30',
          },
        ],
        reason: 'Intento de pausa de cero minutos aprovechando segundos preservados.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_BREAKS_INVALID' }),
    });

    // Untouched sub-minute shift and untouched sub-minute break remain valid when both ends are preserved.
    const subMinuteShiftId = insertClosedShift({
      userId: cashier.id,
      clockedInAt: at('2026-07-31', '08:00', 10),
      clockedOutAt: at('2026-07-31', '08:00', 45),
      breakStart: at('2026-07-31', '08:00', 15),
      breakEnd: at('2026-07-31', '08:00', 35),
    });
    const subMinuteBreak = db
      .select({ id: employeeShiftBreaks.id })
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.employeeShiftId, subMinuteShiftId))
      .get();
    const preserved = await appRouter
      .createCaller(manager.fresh())
      .employeeShifts.attendance.corrections.create({
        employeeShiftId: subMinuteShiftId,
        expectedVersion: 0,
        startDate: '2026-07-31',
        startTime: '08:00',
        endDate: '2026-07-31',
        endTime: '08:00',
        breaks: [
          {
            id: subMinuteBreak!.id,
            startDate: '2026-07-31',
            startTime: '08:00',
            endDate: '2026-07-31',
            endTime: '08:00',
          },
        ],
        reason: 'Confirmación de turno y pausa sub-minuto sin modificar extremos.',
      });
    expect(preserved.clockedInAt).toBe(at('2026-07-31', '08:00', 10));
    expect(preserved.clockedOutAt).toBe(at('2026-07-31', '08:00', 45));
    expect(preserved.breaks).toEqual([
      {
        id: subMinuteBreak!.id,
        startedAt: at('2026-07-31', '08:00', 15),
        endedAt: at('2026-07-31', '08:00', 35),
      },
    ]);
  });

  it('resuelve extremos editados y pausas nuevas en la segunda hora repetida del retroceso DST', async () => {
    const dstTenantId = nanoid();
    const dstCompanyId = nanoid();
    const dstSiteId = nanoid();
    const dstManagerId = nanoid();
    const dstCashier1Id = nanoid();
    const dstCashier2Id = nanoid();
    const dstCashier3Id = nanoid();
    const nowIso = new Date().toISOString();

    db.insert(tenants)
      .values({
        id: dstTenantId,
        name: 'DST Fold-1 Edits Santiago',
        slug: `dst-fold1-${nanoid(6).toLowerCase()}`,
        defaultCurrencyCode: 'COP',
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(companies)
      .values({
        id: dstCompanyId,
        tenantId: dstTenantId,
        name: 'DST Fold-1 Co',
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(sites)
      .values({
        id: dstSiteId,
        tenantId: dstTenantId,
        companyId: dstCompanyId,
        name: 'Sede Santiago Fold-1',
        isActive: true,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    db.insert(tenantLocaleSettings)
      .values({
        tenantId: dstTenantId,
        countryCode: 'CO',
        timezoneOverride: 'America/Santiago',
        version: 1,
        updatedAt: nowIso,
      })
      .run();
    db.insert(users)
      .values([
        {
          id: dstManagerId,
          tenantId: dstTenantId,
          email: `dst2-manager-${dstManagerId}@example.test`,
          name: 'Gerente DST 2',
          passwordHash: 'not-used',
          role: 'manager',
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: dstCashier1Id,
          tenantId: dstTenantId,
          email: `dst2-c1-${dstCashier1Id}@example.test`,
          name: 'Cajero DST 1',
          passwordHash: 'not-used',
          role: 'cashier',
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: dstCashier2Id,
          tenantId: dstTenantId,
          email: `dst2-c2-${dstCashier2Id}@example.test`,
          name: 'Cajero DST 2',
          passwordHash: 'not-used',
          role: 'cashier',
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
        {
          id: dstCashier3Id,
          tenantId: dstTenantId,
          email: `dst2-c3-${dstCashier3Id}@example.test`,
          name: 'Cajero DST 3',
          passwordHash: 'not-used',
          role: 'cashier',
          isActive: true,
          createdAt: nowIso,
          updatedAt: nowIso,
        },
      ])
      .run();

    const fixedNow = new Date('2026-04-06T00:00:00.000Z');
    const dstCtx = () => ({
      db,
      tenantId: dstTenantId,
      actor: { id: dstManagerId, role: 'manager' as const },
      operationId: nanoid(),
      now: () => fixedNow,
    });

    // (a) Fold-1 shift 03:10Z..03:30:45Z (23:10..23:30 -04): extend end to 23:45,
    // move start to 23:05, reject end before start, and reject zero-minute start=end edit.
    const fold1ShiftId = nanoid();
    db.insert(employeeShifts)
      .values({
        id: fold1ShiftId,
        tenantId: dstTenantId,
        userId: dstCashier1Id,
        siteId: dstSiteId,
        clockedInAt: '2026-04-05T03:10:00.000Z',
        clockedOutAt: '2026-04-05T03:30:45.000Z',
        createdAt: '2026-04-05T03:10:00.000Z',
        updatedAt: '2026-04-05T03:30:45.000Z',
      })
      .run();

    await expect(
      createEmployeeAttendanceCorrection(dstCtx(), {
        employeeShiftId: fold1ShiftId,
        expectedVersion: 0,
        startDate: '2026-04-04',
        startTime: '23:30',
        endDate: '2026-04-04',
        endTime: '23:30',
        breaks: [],
        reason: 'Intento de turno cero minutos sobre segundos preservados en fold 1.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_WINDOW_INVALID' }),
    });

    await expect(
      createEmployeeAttendanceCorrection(dstCtx(), {
        employeeShiftId: fold1ShiftId,
        expectedVersion: 0,
        startDate: '2026-04-04',
        startTime: '23:10',
        endDate: '2026-04-04',
        endTime: '23:00',
        breaks: [],
        reason: 'Intento de cierre anterior a la entrada dentro de fold 1.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CORRECTION_WINDOW_INVALID' }),
    });

    const extended = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: fold1ShiftId,
      expectedVersion: 0,
      startDate: '2026-04-04',
      startTime: '23:10',
      endDate: '2026-04-04',
      endTime: '23:45',
      breaks: [],
      reason: 'Extensión de salida dentro de la segunda hora repetida.',
    });
    expect(extended.clockedInAt).toBe('2026-04-05T03:10:00.000Z');
    expect(extended.clockedOutAt).toBe('2026-04-05T03:45:00.000Z');

    const adjustedStart = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: fold1ShiftId,
      expectedVersion: 1,
      startDate: '2026-04-04',
      startTime: '23:05',
      endDate: '2026-04-04',
      endTime: '23:45',
      breaks: [],
      reason: 'Ajuste de entrada manteniendo el turno en la segunda hora repetida.',
    });
    expect(adjustedStart.clockedInAt).toBe('2026-04-05T03:05:00.000Z');
    expect(adjustedStart.clockedOutAt).toBe('2026-04-05T03:45:00.000Z');

    // (b) Fold-1 shift 03:10:45Z..05:00Z with earlier fold-0 shift ending 02:15Z:
    // add new breaks at 23:10..23:15 (same-minute start alignment) and 23:20..23:40.
    const earlierShiftId = nanoid();
    const fold1ShiftBId = nanoid();
    db.insert(employeeShifts)
      .values([
        {
          id: earlierShiftId,
          tenantId: dstTenantId,
          userId: dstCashier2Id,
          siteId: dstSiteId,
          clockedInAt: '2026-04-04T22:00:00.000Z',
          clockedOutAt: '2026-04-05T02:15:00.000Z',
          createdAt: '2026-04-04T22:00:00.000Z',
          updatedAt: '2026-04-05T02:15:00.000Z',
        },
        {
          id: fold1ShiftBId,
          tenantId: dstTenantId,
          userId: dstCashier2Id,
          siteId: dstSiteId,
          clockedInAt: '2026-04-05T03:10:45.000Z',
          clockedOutAt: '2026-04-05T05:00:00.000Z',
          createdAt: '2026-04-05T03:10:45.000Z',
          updatedAt: '2026-04-05T05:00:00.000Z',
        },
      ])
      .run();

    const withFold1Breaks = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: fold1ShiftBId,
      expectedVersion: 0,
      startDate: '2026-04-04',
      startTime: '23:10',
      endDate: '2026-04-05',
      endTime: '01:00',
      breaks: [
        {
          startDate: '2026-04-04',
          startTime: '23:10',
          endDate: '2026-04-04',
          endTime: '23:15',
        },
        {
          startDate: '2026-04-04',
          startTime: '23:20',
          endDate: '2026-04-04',
          endTime: '23:40',
        },
      ],
      reason: 'Pausas nuevas dentro de un turno que inicia en la segunda hora repetida.',
    });
    expect(withFold1Breaks.clockedInAt).toBe('2026-04-05T03:10:45.000Z');
    expect(withFold1Breaks.breaks).toHaveLength(2);
    expect(withFold1Breaks.breaks[0]).toMatchObject({
      startedAt: '2026-04-05T03:10:45.000Z',
      endedAt: '2026-04-05T03:15:00.000Z',
    });
    expect(withFold1Breaks.breaks[1]).toMatchObject({
      startedAt: '2026-04-05T03:20:00.000Z',
      endedAt: '2026-04-05T03:40:00.000Z',
    });

    // (c) DST-spanning shift 20:00 -03 (23:00Z) to 23:30:15 -04 (03:30:15Z) with fold-1 break
    // 03:10:05Z..03:20:45Z: extending both shift end (23:45) and break end (23:25) stays in fold 1.
    const spanShiftId = nanoid();
    const spanBreakId = nanoid();
    db.insert(employeeShifts)
      .values({
        id: spanShiftId,
        tenantId: dstTenantId,
        userId: dstCashier3Id,
        siteId: dstSiteId,
        clockedInAt: '2026-04-04T23:00:00.000Z',
        clockedOutAt: '2026-04-05T03:30:15.000Z',
        createdAt: '2026-04-04T23:00:00.000Z',
        updatedAt: '2026-04-05T03:30:15.000Z',
      })
      .run();
    db.insert(employeeShiftBreaks)
      .values({
        id: spanBreakId,
        tenantId: dstTenantId,
        employeeShiftId: spanShiftId,
        userId: dstCashier3Id,
        startedAt: '2026-04-05T03:10:05.000Z',
        endedAt: '2026-04-05T03:20:45.000Z',
        startedByUserId: dstCashier3Id,
        endedByUserId: dstCashier3Id,
        createdAt: '2026-04-05T03:10:05.000Z',
        updatedAt: '2026-04-05T03:20:45.000Z',
      })
      .run();

    const editedSpan = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: spanShiftId,
      expectedVersion: 0,
      startDate: '2026-04-04',
      startTime: '20:00',
      endDate: '2026-04-04',
      endTime: '23:45',
      breaks: [
        {
          id: spanBreakId,
          startDate: '2026-04-04',
          startTime: '23:10',
          endDate: '2026-04-04',
          endTime: '23:25',
        },
      ],
      reason: 'Extensión de salida y pausa de la segunda hora repetida.',
    });
    expect(editedSpan.clockedOutAt).toBe('2026-04-05T03:45:00.000Z');
    expect(editedSpan.breaks).toEqual([
      {
        id: spanBreakId,
        startedAt: '2026-04-05T03:10:05.000Z',
        endedAt: '2026-04-05T03:25:00.000Z',
      },
    ]);

    const editedSpanBreakStart = await createEmployeeAttendanceCorrection(dstCtx(), {
      employeeShiftId: spanShiftId,
      expectedVersion: 1,
      startDate: '2026-04-04',
      startTime: '20:00',
      endDate: '2026-04-04',
      endTime: '23:45',
      breaks: [
        {
          id: spanBreakId,
          startDate: '2026-04-04',
          startTime: '23:15',
          endDate: '2026-04-04',
          endTime: '23:25',
        },
      ],
      reason: 'Ajuste del inicio de pausa manteniéndola en la segunda hora repetida.',
    });
    expect(editedSpanBreakStart.breaks).toEqual([
      {
        id: spanBreakId,
        startedAt: '2026-04-05T03:15:00.000Z',
        endedAt: '2026-04-05T03:25:00.000Z',
      },
    ]);
  });
});
