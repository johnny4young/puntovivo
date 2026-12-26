import { randomUUID } from 'node:crypto';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase, type DatabaseInstance } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  companies,
  devices,
  employeeShiftBreaks,
  employeeShifts,
  employmentContracts,
  payrollEmployeeProfiles,
  payrollRunRevisions,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import { registerDevice } from '../services/devices/devicesService.js';
import * as tenantLocaleService from '../services/tenant-locale.js';
import { TRANSACTIONAL_COMPLETION_REQUIRED_KINDS } from '../trpc/middleware/commandEnvelope.js';
import { appRouter } from '../trpc/router.js';
import {
  freshCriticalContext,
  type FreshContextOverrides,
} from './utils/criticalCommandFixture.js';

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantId: string;
let siteId: string;
let secondSiteId: string;
let tenantTimeZone: string;

type EmployeeRole = 'admin' | 'manager' | 'cashier' | 'viewer';

function wallParts(iso: string, timeZone: string): { date: string; time: string } {
  const parts = new Intl.DateTimeFormat('en-CA-u-ca-iso8601', {
    timeZone,
    calendar: 'iso8601',
    numberingSystem: 'latn',
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  }).formatToParts(new Date(iso));
  const get = (type: Intl.DateTimeFormatPartTypes) =>
    parts.find(part => part.type === type)?.value ?? '';
  return {
    date: `${get('year')}-${get('month')}-${get('day')}`,
    time: `${get('hour')}:${get('minute')}`,
  };
}

async function createActor(
  role: EmployeeRole,
  options: { targetTenantId?: string; targetSiteId?: string; pairedSiteId?: string | null } = {}
) {
  const targetTenantId = options.targetTenantId ?? tenantId;
  const targetSiteId = options.targetSiteId ?? siteId;
  const id = nanoid();
  const email = `${role}-${id}@example.test`;
  const name = `Empleado ${role} ${id.slice(0, 4)}`;
  const now = new Date().toISOString();
  await db.insert(users).values({
    id,
    tenantId: targetTenantId,
    email,
    name,
    passwordHash: 'not-used-by-router-tests',
    role,
    isActive: true,
    createdAt: now,
    updatedAt: now,
  });
  const registration = await registerDevice(db, {
    tenantId: targetTenantId,
    userId: id,
    kind: 'web',
    name: `admin-close-${role}`,
  });
  if (options.pairedSiteId) {
    db.update(devices)
      .set({ pairedSiteId: options.pairedSiteId })
      .where(and(eq(devices.id, registration.deviceId), eq(devices.tenantId, targetTenantId)))
      .run();
  }

  return {
    id,
    email,
    name,
    role,
    deviceId: registration.deviceId,
    fresh(overrides?: FreshContextOverrides) {
      return {
        ...freshCriticalContext({
          db,
          serverApp: server.app,
          tenantId: targetTenantId,
          userId: id,
          email,
          role,
          siteId: targetSiteId,
          deviceId: registration.deviceId,
          ...overrides,
        }),
        ...(options.pairedSiteId ? { pairedSiteId: options.pairedSiteId } : {}),
      };
    },
  };
}

function insertRawShift(params: {
  id?: string;
  userId: string;
  targetSiteId?: string;
  targetTenantId?: string;
  clockedInAt: string;
  clockedOutAt?: string | null;
}) {
  const id = params.id ?? nanoid();
  db.insert(employeeShifts)
    .values({
      id,
      tenantId: params.targetTenantId ?? tenantId,
      userId: params.userId,
      siteId: params.targetSiteId ?? siteId,
      clockedInAt: params.clockedInAt,
      clockedOutAt: params.clockedOutAt ?? null,
      createdAt: params.clockedInAt,
      updatedAt: params.clockedInAt,
    })
    .run();
  return id;
}

function insertRawBreak(params: {
  shiftId: string;
  userId: string;
  targetTenantId?: string;
  startedAt: string;
  endedAt?: string | null;
  endedByUserId?: string | null;
}) {
  const id = nanoid();
  db.insert(employeeShiftBreaks)
    .values({
      id,
      tenantId: params.targetTenantId ?? tenantId,
      employeeShiftId: params.shiftId,
      userId: params.userId,
      startedAt: params.startedAt,
      endedAt: params.endedAt ?? null,
      startedByUserId: params.userId,
      endedByUserId: params.endedAt ? (params.endedByUserId ?? params.userId) : null,
      createdAt: params.startedAt,
      updatedAt: params.startedAt,
    })
    .run();
  return id;
}

function insertCashSession(params: {
  userId: string;
  shiftId: string;
  status: 'open' | 'closed';
  openedAt: string;
  closedAt?: string | null;
}) {
  const id = nanoid();
  db.insert(cashSessions)
    .values({
      id,
      tenantId,
      siteId,
      cashierId: params.userId,
      employeeShiftId: params.shiftId,
      registerName: 'Caja 1',
      status: params.status,
      openingFloat: 100,
      openingCountDenominations: [],
      expectedBalance: 100,
      actualCount: params.status === 'closed' ? 100 : null,
      overShort: params.status === 'closed' ? 0 : null,
      openedAt: params.openedAt,
      closedAt: params.closedAt ?? null,
      createdAt: params.openedAt,
      updatedAt: params.closedAt ?? params.openedAt,
    })
    .run();
  return id;
}

function seedHourlyPayrollWorker(params: {
  userId: string;
  actorId: string;
  effectiveFrom: string;
}) {
  const now = new Date().toISOString();
  db.insert(employmentContracts)
    .values({
      id: `contract-${params.userId}`,
      tenantId,
      userId: params.userId,
      siteId,
      position: 'Cajero',
      effectiveFrom: params.effectiveFrom,
      effectiveUntil: null,
      timeZone: tenantTimeZone,
      currencyCode: 'COP',
      payBasis: 'hourly',
      payAmount: 10_000,
      version: 1,
      createdByUserId: params.actorId,
      updatedByUserId: params.actorId,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  db.insert(payrollEmployeeProfiles)
    .values({
      id: `profile-${params.userId}`,
      tenantId,
      userId: params.userId,
      siteId,
      countryCode: 'CO',
      identificationType: 'CC',
      identificationNumber: `900${params.userId.slice(0, 6)}`,
      contributorType: '01',
      contractKind: 'indefinite',
      integralSalary: false,
      arlRiskClass: 1,
      transportAssistanceEligible: false,
      paymentMethod: 'cash',
      effectiveFrom: params.effectiveFrom,
      effectiveUntil: null,
      createdByUserId: params.actorId,
      updatedByUserId: params.actorId,
      createdAt: now,
      updatedAt: now,
    })
    .run();
}

describe('cierre administrativo de turnos de empleados (employeeShifts.closeForEmployee)', () => {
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

    db.insert(tenantLocaleSettings)
      .values({
        tenantId,
        countryCode: 'CO',
        timezoneOverride: 'America/Bogota',
      })
      .onConflictDoUpdate({
        target: tenantLocaleSettings.tenantId,
        set: { countryCode: 'CO', timezoneOverride: 'America/Bogota' },
      })
      .run();
    const locale = await tenantLocaleService.resolveTenantLocale(db, tenantId);
    tenantTimeZone = locale.timezone;

    const seededSite = await db
      .select({ id: sites.id, companyId: sites.companyId })
      .from(sites)
      .where(eq(sites.tenantId, tenantId))
      .get();
    if (!seededSite) throw new Error('Expected seeded site');
    siteId = seededSite.id;

    secondSiteId = nanoid();
    const now = new Date().toISOString();
    db.insert(sites)
      .values({
        id: secondSiteId,
        tenantId,
        companyId: seededSite.companyId,
        name: 'Sede Norte',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
  });

  afterAll(async () => {
    await server.close();
  });

  it('cierra el turno y la pausa abierta de un empleado inactivo, registra auditoria y desbloquea la nomina', async () => {
    const admin = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-08-10T13:00:00.000Z';
    const breakStartIso = '2026-08-10T16:00:00.000Z';
    const closeTargetIso = '2026-08-10T21:00:00.000Z';
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    const breakId = insertRawBreak({
      shiftId,
      userId: cashier.id,
      startedAt: breakStartIso,
    });

    seedHourlyPayrollWorker({
      userId: cashier.id,
      actorId: admin.id,
      effectiveFrom: '2026-08-01',
    });

    // Desactivar al cajero devuelve su turno abierto sin bloquear la desactivacion
    const updatedUser = await appRouter.createCaller(admin.fresh()).users.update({
      id: cashier.id,
      isActive: false,
    });
    expect(updatedUser.isActive).toBe(false);
    expect(updatedUser.openShift).toMatchObject({
      id: shiftId,
      siteId,
      hasOpenBreak: true,
      openBreakStartedAt: breakStartIso,
      hasOpenCashSession: false,
    });
    expect(updatedUser.openShift?.earliestLegalCloseAt).toBe(
      new Date(Date.parse(breakStartIso) + 1).toISOString()
    );

    const listedUsers = await appRouter.createCaller(admin.fresh()).users.list({
      page: 1,
      perPage: 50,
      search: cashier.email,
    });
    expect(listedUsers.items[0]?.openShift?.id).toBe(shiftId);

    // Crear periodo y corrida de nomina -> bloqueada con openShifts expuesto
    const period = await appRouter.createCaller(admin.fresh()).workforce.payroll.periods.create({
      countryCode: 'CO',
      frequency: 'monthly',
      fromDate: '2026-08-01',
      untilDate: '2026-09-01',
      payDate: '2026-09-05',
      currencyCode: 'COP',
      reason: 'Periodo de prueba para cierre administrativo',
    });
    const run = await appRouter.createCaller(admin.fresh()).workforce.payroll.runs.create({
      periodId: period.id,
      kind: 'regular',
      originalRunId: null,
      reason: 'Corrida de prueba para turno olvidado',
    });

    const blockedPrep = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.preparation({ runId: run.id });
    const blockedEmployee = blockedPrep.employees.find(item => item.userId === cashier.id);
    expect(blockedEmployee?.attendanceBlockers).toContain('attendance_evidence_incomplete');
    expect(blockedEmployee?.openShifts).toHaveLength(1);
    expect(blockedEmployee?.openShifts[0]).toMatchObject({
      id: shiftId,
      siteId,
      hasOpenBreak: true,
      hasOpenCashSession: false,
    });

    // Cerrar el turno administrativamente
    const closeWall = wallParts(closeTargetIso, tenantTimeZone);
    const closed = await appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: shiftId,
      endDate: closeWall.date,
      endTime: closeWall.time,
      reason: 'El cajero salio sin marcar salida antes de desactivar su cuenta.',
    });

    expect(closed.id).toBe(shiftId);
    expect(closed.clockedOutAt).toBe(closeTargetIso);
    expect(closed.closedBreakId).toBe(breakId);
    expect(closed.requiresCorrection).toBe(false);

    // La pausa abierta se cerro con endedByUserId = admin.id
    const savedBreak = db
      .select()
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.id, breakId))
      .get();
    expect(savedBreak?.endedAt).toBe(closeTargetIso);
    expect(savedBreak?.endedByUserId).toBe(admin.id);

    // Auditoria distingue actorId (admin) del empleado afectado
    const shiftAudits = db
      .select()
      .from(auditLogs)
      .where(and(eq(auditLogs.tenantId, tenantId), eq(auditLogs.resourceId, shiftId)))
      .all();
    const adminCloseAudit = shiftAudits.find(row => row.action === 'employee_shift.admin_close');
    expect(adminCloseAudit).toBeDefined();
    expect(adminCloseAudit?.actorId).toBe(admin.id);
    expect(adminCloseAudit?.after).toMatchObject({
      userId: cashier.id,
      clockedOutAt: closeTargetIso,
      closedBreakId: breakId,
      exceededMaxDurationException: false,
    });
    expect(adminCloseAudit?.metadata).toMatchObject({
      employeeId: cashier.id,
      employeeName: cashier.name,
      siteId,
      closedBreakId: breakId,
    });

    const breakAudits = db
      .select()
      .from(auditLogs)
      .where(and(eq(auditLogs.tenantId, tenantId), eq(auditLogs.resourceId, breakId)))
      .all();
    expect(breakAudits.find(row => row.action === 'employee_shift_break.end')).toMatchObject({
      actorId: admin.id,
      metadata: expect.objectContaining({
        employeeId: cashier.id,
        administrativeClose: true,
      }),
    });

    // users.list ahora devuelve openShift: null
    const listedAfter = await appRouter.createCaller(admin.fresh()).users.list({
      page: 1,
      perPage: 50,
      search: cashier.email,
    });
    expect(listedAfter.items[0]?.openShift).toBeNull();

    // La nomina queda desbloqueada y el recalculo funciona (3h trabajadas antes de la pausa)
    const unblockedPrep = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.preparation({ runId: run.id });
    const unblockedEmployee = unblockedPrep.employees.find(item => item.userId === cashier.id);
    expect(unblockedEmployee?.attendanceBlockers).toEqual([]);
    expect(unblockedEmployee?.openShifts).toEqual([]);
    expect(unblockedEmployee?.uncorrectedOverlongShiftIds).toEqual([]);
    expect(unblockedEmployee?.derivedWorkedSeconds).toBe(3 * 3600);

    const recalculated = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.recalculate({
        runId: run.id,
        expectedVersion: run.version,
        authorityToken: unblockedPrep.authorityToken,
        policyAcknowledged: true,
        reason: 'Recalculo tras cerrar turno olvidado del empleado inactivo',
        employees: unblockedPrep.employees.map(emp => ({
          userId: emp.userId,
          payrollDays: null,
          ordinaryWorkedSeconds: emp.derivedWorkedSeconds ?? 0,
          employeeClassification: 'private_cst' as const,
          holidayCalendarReviewed: true,
          employeeRestDayReviewed: true,
          contributionExemption: 'does_not_apply' as const,
          contributionBaseAmount: (emp.derivedWorkedSeconds ?? 0) > 0 ? 80_000 : 0,
          transportAssistance: 'does_not_apply' as const,
          withholding: {
            status: 'complete' as const,
            amount: 0,
            reason: 'Revision completa de retencion para el periodo',
          },
          benefitsReviewed: true,
          reviewReason: 'Evidencia de asistencia revisada tras cierre administrativo',
          manualConcepts: [],
        })),
      });
    expect(recalculated.currentRevision).toBe(1);
  });

  it('rechaza cerrar si hay caja abierta y mantiene intactos el turno y la pausa', async () => {
    const admin = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-08-11T13:00:00.000Z';
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    insertCashSession({
      userId: cashier.id,
      shiftId,
      status: 'open',
      openedAt: '2026-08-11T13:15:00.000Z',
    });

    const closeWall = wallParts('2026-08-11T21:00:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Intento de cierre mientras el cajero aun tiene caja abierta.',
      })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CASH_SESSION_OPEN' }),
    });

    const shiftAfter = db.select().from(employeeShifts).where(eq(employeeShifts.id, shiftId)).get();
    expect(shiftAfter?.clockedOutAt).toBeNull();
  });

  it('rechaza salida anterior a una caja cerrada vinculada y permite en o despues de su cierre', async () => {
    const admin = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-08-12T13:00:00.000Z';
    const cashClosedIso = '2026-08-12T18:30:00.000Z';
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    insertCashSession({
      userId: cashier.id,
      shiftId,
      status: 'closed',
      openedAt: '2026-08-12T13:10:00.000Z',
      closedAt: cashClosedIso,
    });

    // Antes de cerrar la caja -> rechazo
    const beforeCashWall = wallParts('2026-08-12T17:00:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: beforeCashWall.date,
        endTime: beforeCashWall.time,
        reason: 'Hora anterior al cierre real de la caja vinculada.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_CASH_SESSION' }),
    });

    // Exactamente en el cierre de la caja -> permitido
    const atCashWall = wallParts(cashClosedIso, tenantTimeZone);
    const closed = await appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: shiftId,
      endDate: atCashWall.date,
      endTime: atCashWall.time,
      reason: 'Cierre alineado con el cierre de caja registrado.',
    });
    expect(closed.clockedOutAt).toBe(cashClosedIso);

    // Caso de caja cerrada junto con pausa abierta -> earliestLegalCloseAt toma la cota maxima
    const cashier2 = await createActor('cashier');
    const shift2Start = '2026-08-12T13:00:00.000Z';
    const cash2Closed = '2026-08-12T18:30:00.000Z';
    const break2Started = '2026-08-12T18:10:00.000Z';
    const shift2Id = insertRawShift({ userId: cashier2.id, clockedInAt: shift2Start });
    insertCashSession({
      userId: cashier2.id,
      shiftId: shift2Id,
      status: 'closed',
      openedAt: '2026-08-12T13:10:00.000Z',
      closedAt: cash2Closed,
    });
    insertRawBreak({
      shiftId: shift2Id,
      userId: cashier2.id,
      startedAt: break2Started,
    });
    const list2 = await appRouter
      .createCaller(admin.fresh())
      .users.list({ page: 1, perPage: 20, search: cashier2.email });
    expect(list2.items[0]?.openShift?.earliestLegalCloseAt).toBe(cash2Closed);

    const beforeCash2Wall = wallParts('2026-08-12T18:20:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shift2Id,
        endDate: beforeCash2Wall.date,
        endTime: beforeCash2Wall.time,
        reason: 'Intento de cierre entre pausa abierta y cierre de caja posterior.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_CASH_SESSION' }),
    });
  });

  it('valida fechas futuras, salida menor o igual a entrada, pausa y ventana de 24 horas', async () => {
    const admin = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-08-13T14:00:00.000Z';
    const breakEndIso = '2026-08-13T16:30:00.000Z';
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    insertRawBreak({
      shiftId,
      userId: cashier.id,
      startedAt: '2026-08-13T16:00:00.000Z',
      endedAt: breakEndIso,
    });

    // Salida futura
    const futureWall = wallParts(new Date(Date.now() + 2 * 3600_000).toISOString(), tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: futureWall.date,
        endTime: futureWall.time,
        reason: 'Intento de cierre con una hora futura no valida.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID' }),
    });

    // Salida anterior a entrada
    const beforeStartWall = wallParts('2026-08-13T13:00:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: beforeStartWall.date,
        endTime: beforeStartWall.time,
        reason: 'Intento de cierre anterior a la hora de entrada.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID' }),
    });

    // Salida anterior a pausa completada
    const beforeBreakWall = wallParts('2026-08-13T16:15:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: beforeBreakWall.date,
        endTime: beforeBreakWall.time,
        reason: 'Intento de cierre anterior al fin de una pausa completada.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_BEFORE_BREAK' }),
    });

    // Duracion > 24 h sin evidencia que exceda 24 h
    const over24Wall = wallParts('2026-08-14T15:00:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: over24Wall.date,
        endTime: over24Wall.time,
        reason: 'Intento de cierre con duracion superior a 24 horas.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID' }),
    });

    // Cierre valido de turno antiguo (+8h)
    const validWall = wallParts('2026-08-13T22:00:00.000Z', tenantTimeZone);
    const closed = await appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: shiftId,
      endDate: validWall.date,
      endTime: validWall.time,
      reason: 'Cierre de turno olvidado dias atras con salida de 8 horas.',
    });
    expect(closed.clockedOutAt).toBe('2026-08-13T22:00:00.000Z');
  });

  it('ajusta con precision sub-minuto exacta en la frontera de 24 horas sin exceder el limite', async () => {
    const admin = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-08-15T09:05:37.000Z';
    const breakEndIso = '2026-08-16T09:05:27.000Z'; // 23h 59m 50s (< 24h)
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    insertRawBreak({
      shiftId,
      userId: cashier.id,
      startedAt: '2026-08-16T09:00:00.000Z',
      endedAt: breakEndIso,
    });

    const minuteWall = wallParts(breakEndIso, tenantTimeZone);
    const closed = await appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: shiftId,
      endDate: minuteWall.date,
      endTime: minuteWall.time,
      reason: 'Cierre exacto en el minuto de la pausa completada dentro de 24 horas.',
    });

    expect(closed.clockedOutAt).toBe(breakEndIso);
    expect(closed.requiresCorrection).toBe(false);
  });

  it('permite la excepcion auditada > 24 h solo en earliestLegalCloseAt, marca nomina y se libera al corregir', async () => {
    const admin = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-09-10T13:00:00.000Z';
    const lateBreakEndIso = '2026-09-11T19:00:00.000Z'; // +30 h
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    insertRawBreak({
      shiftId,
      userId: cashier.id,
      startedAt: '2026-09-11T18:30:00.000Z',
      endedAt: lateBreakEndIso,
    });
    seedHourlyPayrollWorker({
      userId: cashier.id,
      actorId: admin.id,
      effectiveFrom: '2026-09-01',
    });

    // Un minuto distinto (> 24 h) sigue rechazado
    const wrongMinute = wallParts('2026-09-11T19:05:00.000Z', tenantTimeZone);
    await expect(
      appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: wrongMinute.date,
        endTime: wrongMinute.time,
        reason: 'No debe permitir otro minuto fuera de la cota minima legal.',
      })
    ).rejects.toMatchObject({
      code: 'BAD_REQUEST',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_WINDOW_INVALID' }),
    });

    // El minuto exacto de earliestLegalCloseAt permite el cierre de rescate con requiresCorrection: true
    const rescueWall = wallParts(lateBreakEndIso, tenantTimeZone);
    const rescued = await appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: shiftId,
      endDate: rescueWall.date,
      endTime: rescueWall.time,
      reason: 'Cierre de rescate para poder corregir turno olvidado con pausa a 30 horas.',
    });
    expect(rescued.clockedOutAt).toBe(lateBreakEndIso);
    expect(rescued.requiresCorrection).toBe(true);

    const audit = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, shiftId),
          eq(auditLogs.action, 'employee_shift.admin_close')
        )
      )
      .get();
    expect(audit?.metadata).toMatchObject({ exceededMaxDurationException: true });

    // En nomina aparece en uncorrectedOverlongShiftIds hasta corregirlo
    const period = await appRouter.createCaller(admin.fresh()).workforce.payroll.periods.create({
      countryCode: 'CO',
      frequency: 'monthly',
      fromDate: '2026-09-01',
      untilDate: '2026-10-01',
      payDate: '2026-10-05',
      currencyCode: 'COP',
      reason: 'Periodo para verificar resguardo de turnos mayores a 24h',
    });
    const run = await appRouter.createCaller(admin.fresh()).workforce.payroll.runs.create({
      periodId: period.id,
      kind: 'regular',
      originalRunId: null,
      reason: 'Corrida para verificar resguardo de sobrepago',
    });

    const prepBeforeCorrection = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.preparation({ runId: run.id });
    const empBefore = prepBeforeCorrection.employees.find(e => e.userId === cashier.id);
    expect(empBefore?.uncorrectedOverlongShiftIds).toEqual([shiftId]);
    expect(empBefore?.attendanceBlockers).toContain('attendance_shift_exceeds_max_duration');
    expect(empBefore?.derivedWorkedSeconds).toBe(0);

    // El recalculo directo en servidor produce revision bloqueada antes de corregir
    const recalcBeforeCorrection = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.recalculate({
        runId: run.id,
        expectedVersion: run.version,
        authorityToken: prepBeforeCorrection.authorityToken,
        policyAcknowledged: true,
        reason: 'Recalculo directo con turno mayor a 24 horas sin corregir',
        employees: prepBeforeCorrection.employees.map(emp => ({
          userId: emp.userId,
          payrollDays: null,
          ordinaryWorkedSeconds: emp.derivedWorkedSeconds ?? 0,
          employeeClassification: 'private_cst' as const,
          holidayCalendarReviewed: true,
          employeeRestDayReviewed: true,
          contributionExemption: 'does_not_apply' as const,
          contributionBaseAmount: (emp.derivedWorkedSeconds ?? 0) > 0 ? 80_000 : 0,
          transportAssistance: 'does_not_apply' as const,
          withholding: {
            status: 'complete' as const,
            amount: 0,
            reason: 'Revision completa de retencion para el periodo',
          },
          benefitsReviewed: true,
          reviewReason: 'Evidencia de asistencia con turno mayor a 24 horas pendiente',
          manualConcepts: [],
        })),
      });
    const blockedRevision = db
      .select()
      .from(payrollRunRevisions)
      .where(
        and(
          eq(payrollRunRevisions.tenantId, tenantId),
          eq(payrollRunRevisions.runId, run.id),
          eq(payrollRunRevisions.revision, recalcBeforeCorrection.currentRevision)
        )
      )
      .get();
    expect(blockedRevision).toMatchObject({
      status: 'blocked',
      blockers: expect.arrayContaining(['attendance_shift_exceeds_max_duration']),
    });

    // Corregir el turno a 8 horas reales
    const startWall = wallParts(startIso, tenantTimeZone);
    const correctedEndWall = wallParts('2026-09-10T21:00:00.000Z', tenantTimeZone);
    await appRouter.createCaller(admin.fresh()).employeeShifts.attendance.corrections.create({
      employeeShiftId: shiftId,
      expectedVersion: 0,
      startDate: startWall.date,
      startTime: startWall.time,
      endDate: correctedEndWall.date,
      endTime: correctedEndWall.time,
      breaks: [],
      reason: 'Ajuste de turno olvidado a jornada real de ocho horas.',
    });

    const prepAfterCorrection = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.preparation({ runId: run.id });
    const empAfter = prepAfterCorrection.employees.find(e => e.userId === cashier.id);
    expect(empAfter?.uncorrectedOverlongShiftIds).toEqual([]);
    expect(empAfter?.attendanceBlockers).toEqual([]);
    expect(empAfter?.derivedWorkedSeconds).toBe(8 * 3600);

    // Tras la correccion el recalculo se completa
    const recalcAfterCorrection = await appRouter
      .createCaller(admin.fresh())
      .workforce.payroll.runs.recalculate({
        runId: run.id,
        expectedVersion: recalcBeforeCorrection.version,
        authorityToken: prepAfterCorrection.authorityToken,
        policyAcknowledged: true,
        reason: 'Recalculo tras corregir el turno mayor a 24 horas',
        employees: prepAfterCorrection.employees.map(emp => ({
          userId: emp.userId,
          payrollDays: null,
          ordinaryWorkedSeconds: emp.derivedWorkedSeconds ?? 0,
          employeeClassification: 'private_cst' as const,
          holidayCalendarReviewed: true,
          employeeRestDayReviewed: true,
          contributionExemption: 'does_not_apply' as const,
          contributionBaseAmount: (emp.derivedWorkedSeconds ?? 0) > 0 ? 80_000 : 0,
          transportAssistance: 'does_not_apply' as const,
          withholding: {
            status: 'complete' as const,
            amount: 0,
            reason: 'Revision completa de retencion para el periodo',
          },
          benefitsReviewed: true,
          reviewReason: 'Evidencia de asistencia corregida a ocho horas reales',
          manualConcepts: [],
        })),
      });
    const completedRevision = db
      .select()
      .from(payrollRunRevisions)
      .where(
        and(
          eq(payrollRunRevisions.tenantId, tenantId),
          eq(payrollRunRevisions.runId, run.id),
          eq(payrollRunRevisions.revision, recalcAfterCorrection.currentRevision)
        )
      )
      .get();
    expect(completedRevision).toMatchObject({
      status: 'complete',
      blockers: [],
    });

    // Caso de pausa ABIERTA iniciada a +30 h -> tambien permite rescate en earliestLegalCloseAt
    const cashierOpenBreak = await createActor('cashier');
    const start2Iso = '2026-09-12T13:00:00.000Z';
    const openBreakLateIso = '2026-09-13T19:00:00.000Z';
    const shift2Id = insertRawShift({ userId: cashierOpenBreak.id, clockedInAt: start2Iso });
    const openBreakLateId = insertRawBreak({
      shiftId: shift2Id,
      userId: cashierOpenBreak.id,
      startedAt: openBreakLateIso,
    });
    const earliest2Iso = new Date(Date.parse(openBreakLateIso) + 1).toISOString();
    const rescue2Wall = wallParts(earliest2Iso, tenantTimeZone);
    const rescued2 = await appRouter.createCaller(admin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: shift2Id,
      endDate: rescue2Wall.date,
      endTime: rescue2Wall.time,
      reason: 'Cierre de rescate para turno olvidado con pausa abierta a 30 horas.',
    });
    expect(rescued2.clockedOutAt).toBe(earliest2Iso);
    expect(rescued2.closedBreakId).toBe(openBreakLateId);
    expect(rescued2.requiresCorrection).toBe(true);
  });

  it('aplica jerarquia de roles, prohibe autocierre y aisla entre tenants y sedes emparejadas', async () => {
    const admin1 = await createActor('admin');
    const admin2 = await createActor('admin');
    const manager1 = await createActor('manager');
    const manager2 = await createActor('manager');
    const cashier = await createActor('cashier');
    const viewer = await createActor('viewer');

    const startIso = '2026-08-18T13:00:00.000Z';
    const closeWall = wallParts('2026-08-18T21:00:00.000Z', tenantTimeZone);

    const cashierShiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    const admin1ShiftId = insertRawShift({ userId: admin1.id, clockedInAt: startIso });
    const manager2ShiftId = insertRawShift({ userId: manager2.id, clockedInAt: startIso });

    // Cajero y consulta -> FORBIDDEN
    await expect(
      appRouter.createCaller(cashier.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: manager2ShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cajero no tiene permisos para cerrar turnos de terceros.',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    await expect(
      appRouter.createCaller(viewer.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: cashierShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Consulta no tiene permisos para cerrar turnos.',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    // Autocierre administrativo prohibido
    await expect(
      appRouter.createCaller(admin1.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: admin1ShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Un administrador no debe usar cierre administrativo en su propio turno.',
      })
    ).rejects.toMatchObject({
      code: 'FORBIDDEN',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_CLOSE_SELF_FORBIDDEN' }),
    });

    // Gerente sobre administrador -> NOT_FOUND (fail-closed)
    await expect(
      appRouter.createCaller(manager1.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: admin1ShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Gerente intentando cerrar turno de un administrador.',
      })
    ).rejects.toMatchObject({
      code: 'NOT_FOUND',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_NOT_FOUND' }),
    });

    // Terminal emparejada a sede A intentando cerrar turno de sede B -> FORBIDDEN
    const shiftSiteB = insertRawShift({
      userId: viewer.id,
      targetSiteId: secondSiteId,
      clockedInAt: startIso,
    });
    const pairedAdminA = await createActor('admin', { pairedSiteId: siteId });
    await expect(
      appRouter.createCaller(pairedAdminA.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftSiteB,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Terminal emparejada a otra sede intentando cerrar turno ajeno.',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    // Otro tenant -> NOT_FOUND
    const otherTenantId = nanoid();
    const otherCompanyId = nanoid();
    const otherSiteId = nanoid();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: otherTenantId,
        name: 'Otro Comercio',
        slug: `other-${otherTenantId.slice(0, 6)}`,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(companies)
      .values({
        id: otherCompanyId,
        tenantId: otherTenantId,
        name: 'Otro Comercio S.A.S.',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(sites)
      .values({
        id: otherSiteId,
        tenantId: otherTenantId,
        companyId: otherCompanyId,
        name: 'Sede Externa',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    const otherAdmin = await createActor('admin', {
      targetTenantId: otherTenantId,
      targetSiteId: otherSiteId,
    });
    await expect(
      appRouter.createCaller(otherAdmin.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: cashierShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Intento de cierre entre tenants distintos.',
      })
    ).rejects.toMatchObject({
      code: 'NOT_FOUND',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_NOT_FOUND' }),
    });

    // Gerente sobre cajero y sobre otro gerente -> permitido
    const closedCashier = await appRouter
      .createCaller(manager1.fresh())
      .employeeShifts.closeForEmployee({
        employeeShiftId: cashierShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cierre de turno de cajero realizado por gerente.',
      });
    expect(closedCashier.clockedOutAt).not.toBeNull();

    const closedManager2 = await appRouter
      .createCaller(manager1.fresh())
      .employeeShifts.closeForEmployee({
        employeeShiftId: manager2ShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cierre de turno de otro gerente realizado por gerente.',
      });
    expect(closedManager2.clockedOutAt).not.toBeNull();

    // Administrador sobre otro administrador -> permitido
    const closedAdmin1 = await appRouter
      .createCaller(admin2.fresh())
      .employeeShifts.closeForEmployee({
        employeeShiftId: admin1ShiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cierre de turno de otro administrador por administrador.',
      });
    expect(closedAdmin1.clockedOutAt).not.toBeNull();
  });

  it('garantiza concurrencia segura con exactamente un cierre y una sola auditoria', async () => {
    const admin1 = await createActor('admin');
    const admin2 = await createActor('admin');
    const cashier = await createActor('cashier');

    const startIso = '2026-08-19T13:00:00.000Z';
    const closeWall = wallParts('2026-08-19T21:00:00.000Z', tenantTimeZone);
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });

    const [first, second] = await Promise.allSettled([
      appRouter.createCaller(admin1.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Primer intento concurrente de cierre administrativo.',
      }),
      appRouter.createCaller(admin2.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Segundo intento concurrente de cierre administrativo.',
      }),
    ]);

    const fulfilled = [first, second].filter(result => result.status === 'fulfilled');
    const rejected = [first, second].filter(result => result.status === 'rejected');
    expect(fulfilled).toHaveLength(1);
    expect(rejected).toHaveLength(1);
    expect((rejected[0] as PromiseRejectedResult).reason).toMatchObject({
      code: 'CONFLICT',
      cause: expect.objectContaining({ errorCode: 'EMPLOYEE_SHIFT_ALREADY_CLOSED' }),
    });

    const closeAudits = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, shiftId),
          eq(auditLogs.action, 'employee_shift.admin_close')
        )
      )
      .all();
    expect(closeAudits).toHaveLength(1);

    // Carrera entre clockOut y closeForEmployee
    const cashier2 = await createActor('cashier');
    const shiftId2 = insertRawShift({ userId: cashier2.id, clockedInAt: startIso });
    const race = await Promise.allSettled([
      appRouter.createCaller(cashier2.fresh()).employeeShifts.clockOut({}),
      appRouter.createCaller(admin1.fresh()).employeeShifts.closeForEmployee({
        employeeShiftId: shiftId2,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cierre administrativo concurrente con salida del cajero.',
      }),
    ]);
    expect(race.filter(r => r.status === 'fulfilled')).toHaveLength(1);
    expect(race.filter(r => r.status === 'rejected')).toHaveLength(1);

    // attendance.list enriquece filas activas con hasOpenCashSession y earliestLegalCloseAt
    const cashier3 = await createActor('cashier');
    const activeShiftStart = '2026-08-20T13:00:00.000Z';
    const activeShiftId = insertRawShift({ userId: cashier3.id, clockedInAt: activeShiftStart });
    const report = await appRouter.createCaller(admin1.fresh()).employeeShifts.attendance.list({
      fromDate: '2026-08-20',
      toDate: '2026-08-21',
      userId: cashier3.id,
      page: 1,
      perPage: 10,
    });
    const activeRow = report.rows.find(row => row.id === activeShiftId);
    expect(activeRow).toMatchObject({
      status: 'active',
      hasOpenCashSession: false,
      earliestLegalCloseAt: new Date(Date.parse(activeShiftStart) + 1).toISOString(),
    });
    expect(randomUUID()).toBeTruthy();
  });

  it('resuelve correctamente la hora repetida de cambio de horario DST en rescate >24h y cierres normales', async () => {
    const nyTenantId = nanoid();
    const nyCompanyId = nanoid();
    const nySiteId = nanoid();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: nyTenantId,
        name: 'NY DST Tenant',
        slug: `ny-dst-${nyTenantId.slice(0, 6)}`,
        settings: {},
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(companies)
      .values({
        id: nyCompanyId,
        tenantId: nyTenantId,
        name: 'NY DST Co',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(sites)
      .values({
        id: nySiteId,
        tenantId: nyTenantId,
        companyId: nyCompanyId,
        name: 'Sede NY',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(tenantLocaleSettings)
      .values({
        tenantId: nyTenantId,
        countryCode: 'US',
        localeOverride: 'en-US',
        timezoneOverride: 'America/New_York',
        currencyOverride: 'USD',
        version: 1,
        updatedAt: now,
      })
      .run();

    const nyAdmin = await createActor('admin', {
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
    });
    const nyCashier1 = await createActor('cashier', {
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
    });
    const nyCashier2 = await createActor('cashier', {
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
    });
    const nyCashier3 = await createActor('cashier', {
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
    });

    // 1. Escape hatch >24h con earliestLegalCloseAt en el segundo paso de la hora repetida (01:30:20 EST = 06:30:20Z)
    const overlongShiftId = insertRawShift({
      userId: nyCashier1.id,
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
      clockedInAt: '2026-10-30T14:00:00.000Z',
    });
    const fold1BreakEndIso = '2026-11-01T06:30:20.000Z';
    insertRawBreak({
      shiftId: overlongShiftId,
      userId: nyCashier1.id,
      targetTenantId: nyTenantId,
      startedAt: '2026-11-01T06:00:00.000Z',
      endedAt: fold1BreakEndIso,
    });
    const rescued = await appRouter.createCaller(nyAdmin.fresh()).employeeShifts.closeForEmployee({
      employeeShiftId: overlongShiftId,
      endDate: '2026-11-01',
      endTime: '01:30',
      reason: 'Cierre de rescate en segunda hora repetida de cambio de horario DST.',
    });
    expect(rescued.clockedOutAt).toBe(fold1BreakEndIso);
    expect(rescued.requiresCorrection).toBe(true);

    // 2. Turno normal iniciado en fold 0 (01:45 EDT = 05:45Z) y cerrado en fold 1 (01:15 EST = 06:15Z)
    const normalFoldShiftId = insertRawShift({
      userId: nyCashier2.id,
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
      clockedInAt: '2026-11-01T05:45:00.000Z',
    });
    const closedNormal = await appRouter
      .createCaller(nyAdmin.fresh())
      .employeeShifts.closeForEmployee({
        employeeShiftId: normalFoldShiftId,
        endDate: '2026-11-01',
        endTime: '01:15',
        reason: 'Cierre normal cruzando de 01:45 EDT a 01:15 EST en cambio de horario.',
      });
    expect(closedNormal.clockedOutAt).toBe('2026-11-01T06:15:00.000Z');
    expect(closedNormal.requiresCorrection).toBe(false);

    // 3. Turno normal con pausa en fold 0 (01:50 EDT = 05:50Z) cerrado en fold 1 (01:15 EST = 06:15Z)
    const breakFoldShiftId = insertRawShift({
      userId: nyCashier3.id,
      targetTenantId: nyTenantId,
      targetSiteId: nySiteId,
      clockedInAt: '2026-11-01T04:00:00.000Z',
    });
    insertRawBreak({
      shiftId: breakFoldShiftId,
      userId: nyCashier3.id,
      targetTenantId: nyTenantId,
      startedAt: '2026-11-01T05:30:00.000Z',
      endedAt: '2026-11-01T05:50:00.000Z',
    });
    const closedAfterFold0Break = await appRouter
      .createCaller(nyAdmin.fresh())
      .employeeShifts.closeForEmployee({
        employeeShiftId: breakFoldShiftId,
        endDate: '2026-11-01',
        endTime: '01:15',
        reason: 'Cierre en 01:15 EST tras pausa completada a las 01:50 EDT.',
      });
    expect(closedAfterFold0Break.clockedOutAt).toBe('2026-11-01T06:15:00.000Z');
  });

  it('completa la idempotencia en transaccion y revierte si cambia la identidad del actor o dispositivo', async () => {
    expect(TRANSACTIONAL_COMPLETION_REQUIRED_KINDS.has('employeeShifts.closeForEmployee')).toBe(
      true
    );

    const manager = await createActor('manager');
    const cashier = await createActor('cashier');
    db.update(devices)
      .set({ activeUserId: manager.id, identityVersion: 1 })
      .where(and(eq(devices.id, manager.deviceId), eq(devices.tenantId, tenantId)))
      .run();

    const startIso = '2026-08-21T13:00:00.000Z';
    const closeWall = wallParts('2026-08-21T21:00:00.000Z', tenantTimeZone);
    const shiftId = insertRawShift({ userId: cashier.id, clockedInAt: startIso });
    const breakId = insertRawBreak({
      shiftId,
      userId: cashier.id,
      startedAt: '2026-08-21T16:00:00.000Z',
    });

    // Cambio de identityVersion del dispositivo durante resolveTenantLocale -> revierte todo
    const origResolve = tenantLocaleService.resolveTenantLocale;
    const spy = vi
      .spyOn(tenantLocaleService, 'resolveTenantLocale')
      .mockImplementationOnce(async (...args) => {
        const result = await origResolve(...args);
        db.update(devices)
          .set({ identityVersion: 2 })
          .where(and(eq(devices.id, manager.deviceId), eq(devices.tenantId, tenantId)))
          .run();
        return result;
      });
    try {
      await expect(
        appRouter
          .createCaller(manager.fresh({ sessionVersion: 1 }))
          .employeeShifts.closeForEmployee({
            employeeShiftId: shiftId,
            endDate: closeWall.date,
            endTime: closeWall.time,
            reason: 'Intento que debe revertirse al cambiar identityVersion del dispositivo.',
          })
      ).rejects.toMatchObject({
        cause: expect.objectContaining({ errorCode: 'AUTH_IDENTITY_CHANGED' }),
      });
    } finally {
      spy.mockRestore();
    }

    // Turno y pausa deben seguir abiertos tras el rollback
    const shiftAfterAbort = db
      .select()
      .from(employeeShifts)
      .where(eq(employeeShifts.id, shiftId))
      .get();
    const breakAfterAbort = db
      .select()
      .from(employeeShiftBreaks)
      .where(eq(employeeShiftBreaks.id, breakId))
      .get();
    expect(shiftAfterAbort?.clockedOutAt).toBeNull();
    expect(breakAfterAbort?.endedAt).toBeNull();

    // Replay con el mismo sobre devuelve el resultado cacheado en lugar de ALREADY_CLOSED
    const sharedEnvelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const first = await appRouter
      .createCaller(manager.fresh({ sessionVersion: 1, envelope: sharedEnvelope }))
      .employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cierre administrativo con reintento idempotente del mismo sobre.',
      });
    const replay = await appRouter
      .createCaller(manager.fresh({ sessionVersion: 1, envelope: sharedEnvelope }))
      .employeeShifts.closeForEmployee({
        employeeShiftId: shiftId,
        endDate: closeWall.date,
        endTime: closeWall.time,
        reason: 'Cierre administrativo con reintento idempotente del mismo sobre.',
      });
    expect(replay).toEqual(first);
  });

  it('oculta turnos abiertos de otras sedes en users.list y users.update para terminales emparejadas', async () => {
    const unpairedAdmin = await createActor('admin');
    const pairedAdminA = await createActor('admin', { pairedSiteId: siteId });
    const cashierSiteB = await createActor('cashier', { targetSiteId: secondSiteId });

    insertRawShift({
      userId: cashierSiteB.id,
      targetSiteId: secondSiteId,
      clockedInAt: '2026-08-22T13:00:00.000Z',
    });

    // Admin sin sede emparejada si ve el turno de la sede B
    const listedUnpaired = await appRouter.createCaller(unpairedAdmin.fresh()).users.list({
      page: 1,
      perPage: 50,
      search: cashierSiteB.email,
    });
    expect(listedUnpaired.items[0]?.openShift?.siteId).toBe(secondSiteId);

    // Terminal emparejada a sede A recibe openShift: null tanto en users.list como en users.update
    const listedPaired = await appRouter.createCaller(pairedAdminA.fresh()).users.list({
      page: 1,
      perPage: 50,
      search: cashierSiteB.email,
    });
    expect(listedPaired.items[0]?.openShift).toBeNull();

    const updatedPaired = await appRouter.createCaller(pairedAdminA.fresh()).users.update({
      id: cashierSiteB.id,
      isActive: false,
    });
    expect(updatedPaired.isActive).toBe(false);
    expect(updatedPaired.openShift).toBeNull();
  });
});
