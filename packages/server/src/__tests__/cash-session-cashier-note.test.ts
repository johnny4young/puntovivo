import { randomUUID } from 'node:crypto';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type DatabaseType from 'better-sqlite3';

import { createServer, type PuntovivoServer } from '../index.js';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessionHandoffs,
  cashSessions,
  companies,
  dayCloseArtifacts,
  dayCloseSignoffs,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import {
  CASHIER_CLOSING_NOTE_WINDOW_MS,
  submitCashierClosingNote,
} from '../application/cash-sessions/index.js';
import { computeDayCloseSummary } from '../services/reports/day-close.js';
import { computeComprehensiveDayCloseReport } from '../services/reports/comprehensive-day-close.js';
import {
  getDayClosePdfArtifact,
  getDayCloseSignoff,
  signDayClose,
} from '../services/reports/day-close-signoff.js';
import * as dayClosePdfModule from '../services/reports/day-close-pdf.js';
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { hashCanonicalInput } from '../services/idempotency/keyHasher.js';
import { appRouter } from '../trpc/router.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { assertTenantDbConsistency } from './utils/tenantDbConsistency.js';

const MIGRATIONS = resolve(process.cwd(), 'src/db/migrations');
const EXPECTED_ATTENDANCE_TRIGGERS = [
  'cash_sessions_employee_shift_active_insert',
  'cash_sessions_employee_shift_active_update',
  'cash_sessions_employee_shift_scope_insert',
  'cash_sessions_employee_shift_scope_update',
  'employee_shifts_no_clock_out_on_cash_session',
];

function rawClient(): DatabaseType.Database {
  return (getDatabase() as unknown as { $client: DatabaseType.Database }).$client;
}

function createMigrationsPrefix(workdir: string, afterIdx: number): string {
  const dir = join(workdir, `migrations-up-to-${afterIdx}`);
  const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8')) as {
    version: string;
    dialect: string;
    entries: Array<{
      idx: number;
      tag: string;
      when: number;
      version: string;
      breakpoints: boolean;
    }>;
  };
  const kept = journal.entries.filter(entry => entry.idx <= afterIdx);
  for (const entry of kept) {
    cpSync(join(MIGRATIONS, `${entry.tag}.sql`), join(dir, `${entry.tag}.sql`));
  }
  cpSync(join(MIGRATIONS, 'meta'), join(dir, 'meta'), { recursive: true });
  writeFileSync(join(dir, 'meta/_journal.json'), JSON.stringify({ ...journal, entries: kept }));
  return dir;
}

describe('cashier closing note (post-seal discrepancy context)', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let companyId: string;
  let siteId: string;
  let secondSiteId: string;
  let adminId: string;
  let cashierId: string;
  let otherCashierId: string;
  let viewerId: string;
  let deviceId: string;
  let pairedSecondSiteDeviceId: string;
  let foreignTenantId: string;
  let foreignUserId: string;
  let foreignSiteId: string;
  let foreignDeviceId: string;

  function callerAs(options: {
    userId: string;
    email: string;
    role: 'admin' | 'manager' | 'cashier' | 'viewer';
    tenant?: string;
    site?: string;
    device?: string;
    pairedSiteId?: string | null;
    envelope?: { operationId: string; idempotencyKey: string; clientCreatedAt: string };
  }) {
    const db = getDatabase();
    const fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId: options.tenant ?? tenantId,
      userId: options.userId,
      email: options.email,
      siteId: options.site ?? siteId,
      deviceId: options.device ?? deviceId,
      defaultRole: options.role,
    });
    const ctx = fresh({
      role: options.role,
      ...(options.envelope ? { envelope: options.envelope } : {}),
    });
    if (options.pairedSiteId !== undefined) {
      ctx.pairedSiteId = options.pairedSiteId;
    }
    return appRouter.createCaller(ctx);
  }

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const now = new Date().toISOString();

    const admin = db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!admin) throw new Error('Expected seeded admin');
    tenantId = admin.tenantId;
    adminId = admin.id;

    // Ensure blindClose is enabled on the tenant.
    db.update(tenants)
      .set({
        settings: { cashClose: { blindClose: true } },
        updatedAt: now,
      })
      .where(eq(tenants.id, tenantId))
      .run();

    // Configure America/Bogota timezone for tenant-local business-day verification.
    db.insert(tenantLocaleSettings)
      .values({
        tenantId,
        countryCode: 'CO',
        currencyOverride: 'COP',
        timezoneOverride: 'America/Bogota',
        localeOverride: 'es-CO',
        updatedAt: now,
      })
      .onConflictDoUpdate({
        target: tenantLocaleSettings.tenantId,
        set: { timezoneOverride: 'America/Bogota', updatedAt: now },
      })
      .run();

    const mainSite = db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!mainSite) throw new Error('Expected seeded site');
    siteId = mainSite.id;
    companyId = mainSite.companyId;

    secondSiteId = nanoid();
    db.insert(sites)
      .values({
        id: secondSiteId,
        tenantId,
        companyId,
        name: 'Sucursal Norte',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    cashierId = nanoid();
    otherCashierId = nanoid();
    viewerId = nanoid();
    db.insert(users)
      .values([
        {
          id: cashierId,
          tenantId,
          email: 'cashier-note-1@localhost',
          passwordHash: 'x',
          name: 'Andrés Cajero',
          role: 'cashier',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: otherCashierId,
          tenantId,
          email: 'cashier-note-2@localhost',
          passwordHash: 'x',
          name: 'Laura Cajera',
          role: 'cashier',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: viewerId,
          tenantId,
          email: 'viewer-note@localhost',
          passwordHash: 'x',
          name: 'Víctor Visor',
          role: 'viewer',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    deviceId = (
      await registerDeviceService(db, {
        tenantId,
        userId: adminId,
        kind: 'web',
        name: 'cashier-note-main-device',
      })
    ).deviceId;

    pairedSecondSiteDeviceId = (
      await registerDeviceService(db, {
        tenantId,
        userId: cashierId,
        kind: 'desktop',
        name: 'cashier-note-paired-north',
      })
    ).deviceId;

    // Foreign tenant for cross-tenant isolation tests.
    foreignTenantId = nanoid();
    const foreignCompanyId = nanoid();
    foreignSiteId = nanoid();
    foreignUserId = nanoid();
    db.insert(tenants)
      .values({
        id: foreignTenantId,
        name: 'Foreign Tenant',
        slug: `foreign-${nanoid(6)}`.toLowerCase(),
        settings: {},
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(companies)
      .values({
        id: foreignCompanyId,
        tenantId: foreignTenantId,
        name: 'Foreign Co',
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(sites)
      .values({
        id: foreignSiteId,
        tenantId: foreignTenantId,
        companyId: foreignCompanyId,
        name: 'Foreign Site',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    db.insert(users)
      .values({
        id: foreignUserId,
        tenantId: foreignTenantId,
        email: `foreign-${nanoid(6)}@localhost`,
        passwordHash: 'x',
        name: 'Foreign Admin',
        role: 'admin',
        isActive: true,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    foreignDeviceId = (
      await registerDeviceService(db, {
        tenantId: foreignTenantId,
        userId: foreignUserId,
        kind: 'web',
        name: 'foreign-device',
      })
    ).deviceId;
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  afterAll(async () => {
    await server.close();
  });

  it('preserves blind close while open, records one-time note post-seal with idempotency, and never mutates count/overShort', async () => {
    const db = getDatabase();
    const cashierCaller = () =>
      callerAs({ userId: cashierId, email: 'cashier-note-1@localhost', role: 'cashier' });

    const opened = await cashierCaller().cashSessions.open({
      registerName: 'Caja Nota 1',
      openingFloat: 100,
      denominations: [{ value: 100, count: 1 }],
    });
    // Blind close keeps expectedBalance hidden while open.
    expect(opened.expectedBalance).toBeNull();

    // Rejects note submission while session is open.
    await expect(
      cashierCaller().cashSessions.submitCashierClosingNote({
        sessionId: opened.id,
        note: 'Todavía abierta',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' }),
    });

    // Close with shortage (-15).
    const closed = await cashierCaller().cashSessions.close({
      actualCount: 85,
      denominations: [
        { value: 50, count: 1 },
        { value: 20, count: 1 },
        { value: 10, count: 1 },
        { value: 5, count: 1 },
      ],
    });
    expect(closed.overShort).toBe(-15);

    const summaryBefore = await cashierCaller().cashSessions.dayCloseSummary({
      sessionId: closed.id,
    });
    expect(summaryBefore.session.overShort).toBe(-15);
    expect(summaryBefore.session.balanced).toBe(false);
    expect(summaryBefore.session.cashierClosingNote).toBeNull();
    expect(summaryBefore.session.cashierClosingNoteAt).toBeNull();
    expect(summaryBefore.session.canSubmitCashierClosingNote).toBe(true);

    // First submit succeeds with explicit envelope.
    const fixedEnvelope = {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    };
    const firstResult = await callerAs({
      userId: cashierId,
      email: 'cashier-note-1@localhost',
      role: 'cashier',
      envelope: fixedEnvelope,
    }).cashSessions.submitCashierClosingNote({
      sessionId: closed.id,
      note: '  Se entregó cambio de billete grande en turno pico  ',
    });
    expect(firstResult.sessionId).toBe(closed.id);
    expect(firstResult.cashierClosingNote).toBe(
      'Se entregó cambio de billete grande en turno pico'
    );
    expect(firstResult.cashierClosingNoteAt).toBeTruthy();

    // Replay with the SAME envelope returns the cached idempotent result via completeInTransaction.
    const replayResult = await callerAs({
      userId: cashierId,
      email: 'cashier-note-1@localhost',
      role: 'cashier',
      envelope: fixedEnvelope,
    }).cashSessions.submitCashierClosingNote({
      sessionId: closed.id,
      note: '  Se entregó cambio de billete grande en turno pico  ',
    });
    expect(replayResult).toEqual(firstResult);

    // Second submit with a NEW envelope fails with CASHIER_CLOSING_NOTE_ALREADY_RECORDED.
    await expect(
      cashierCaller().cashSessions.submitCashierClosingNote({
        sessionId: closed.id,
        note: 'Intento de sobrescribir la nota',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_ALREADY_RECORDED' }),
    });

    // Verify financial and manager fields were NOT altered.
    const row = db
      .select()
      .from(cashSessions)
      .where(and(eq(cashSessions.id, closed.id), eq(cashSessions.tenantId, tenantId)))
      .get();
    expect(row?.actualCount).toBe(85);
    expect(row?.expectedBalance).toBe(100);
    expect(row?.overShort).toBe(-15);
    expect(row?.differenceReason).toBeNull();
    expect(row?.differenceNote).toBeNull();
    expect(row?.cashierClosingNote).toBe('Se entregó cambio de billete grande en turno pico');

    // Summary now reflects read-only note and disables submission.
    const summaryAfter = await cashierCaller().cashSessions.dayCloseSummary({
      sessionId: closed.id,
    });
    expect(summaryAfter.session.cashierClosingNote).toBe(
      'Se entregó cambio de billete grande en turno pico'
    );
    expect(summaryAfter.session.cashierClosingNoteAt).toBe(firstResult.cashierClosingNoteAt);
    expect(summaryAfter.session.canSubmitCashierClosingNote).toBe(false);

    // Audit log row recorded with cash_session.cashier_closing_note.
    const audit = db
      .select()
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.action, 'cash_session.cashier_closing_note'),
          eq(auditLogs.resourceId, closed.id)
        )
      )
      .get();
    expect(audit).toBeDefined();
    expect(audit?.resourceType).toBe('cash_session');
    expect(audit?.actorId).toBe(cashierId);
  });

  it('enforces ownership, tenant isolation, paired-site guard, balanced rejection, and hides note from cashSessions.report', async () => {
    const db = getDatabase();
    const nowIso = new Date().toISOString();

    // Seed a closed discrepant session owned by cashierId on main site.
    const discrepantId = nanoid();
    db.insert(cashSessions)
      .values({
        id: discrepantId,
        tenantId,
        siteId,
        cashierId,
        registerName: 'Caja Aislamiento',
        openingFloat: 100,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 90,
        overShort: -10,
        status: 'closed',
        openedAt: nowIso,
        closedAt: nowIso,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();

    // Balanced session cannot receive a cashier note.
    const balancedId = nanoid();
    db.insert(cashSessions)
      .values({
        id: balancedId,
        tenantId,
        siteId,
        cashierId,
        registerName: 'Caja Cuadrada',
        openingFloat: 100,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 100,
        overShort: 0,
        status: 'closed',
        openedAt: nowIso,
        closedAt: nowIso,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();

    await expect(
      callerAs({
        userId: cashierId,
        email: 'cashier-note-1@localhost',
        role: 'cashier',
      }).cashSessions.submitCashierClosingNote({
        sessionId: balancedId,
        note: 'No debería guardarse en caja cuadrada',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' }),
    });

    // Another cashier in the same tenant cannot write a note on cashierId's session.
    await expect(
      callerAs({
        userId: otherCashierId,
        email: 'cashier-note-2@localhost',
        role: 'cashier',
      }).cashSessions.submitCashierClosingNote({
        sessionId: discrepantId,
        note: 'Nota de otro cajero',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' }),
    });

    // A foreign tenant gets NOT_FOUND.
    await expect(
      callerAs({
        userId: foreignUserId,
        email: 'foreign@localhost',
        role: 'admin',
        tenant: foreignTenantId,
        site: foreignSiteId,
        device: foreignDeviceId,
      }).cashSessions.submitCashierClosingNote({
        sessionId: discrepantId,
        note: 'Intento cross-tenant',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASH_SESSION_NOT_FOUND' }),
    });

    // Paired terminal on secondSiteId is blocked from writing on a main-site session.
    await expect(
      callerAs({
        userId: cashierId,
        email: 'cashier-note-1@localhost',
        role: 'cashier',
        site: secondSiteId,
        device: pairedSecondSiteDeviceId,
        pairedSiteId: secondSiteId,
      }).cashSessions.submitCashierClosingNote({
        sessionId: discrepantId,
        note: 'Intento desde terminal emparejado de otra sede',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'DEVICE_PAIRED_SITE_MISMATCH' }),
    });

    // Owner records the note, then verify cashSessions.report NEVER leaks it to viewer/other/admin.
    await callerAs({
      userId: cashierId,
      email: 'cashier-note-1@localhost',
      role: 'cashier',
    }).cashSessions.submitCashierClosingNote({
      sessionId: discrepantId,
      note: 'Nota confidencial de cierre',
    });

    for (const actor of [
      { userId: viewerId, email: 'viewer-note@localhost', role: 'viewer' as const },
      { userId: otherCashierId, email: 'cashier-note-2@localhost', role: 'cashier' as const },
      { userId: adminId, email: 'admin@localhost', role: 'admin' as const },
    ]) {
      const rep = await callerAs(actor).cashSessions.report({ limit: 20 });
      for (const closure of rep.recentClosures) {
        expect('cashierClosingNote' in closure).toBe(false);
        expect('cashierClosingNoteAt' in closure).toBe(false);
      }
    }
  });

  it('evaluates America/Bogota business-day boundary, 24h window, manager verdict lock, and handoff exclusion', async () => {
    const db = getDatabase();

    // 2026-08-10 20:00 America/Bogota === 2026-08-11T01:00:00.000Z (next UTC day!).
    const closedAtNight = '2026-08-11T01:00:00.000Z';
    const openedAtNight = '2026-08-10T14:00:00.000Z';
    const withinWindowNow = new Date('2026-08-11T05:00:00.000Z'); // +4h
    const expiredNow = new Date(Date.parse(closedAtNight) + CASHIER_CLOSING_NOTE_WINDOW_MS + 1000);

    const nightSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: nightSessionId,
        tenantId,
        siteId,
        cashierId,
        registerName: 'Caja Nocturna',
        openingFloat: 100,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 92,
        overShort: -8,
        status: 'closed',
        openedAt: openedAtNight,
        closedAt: closedAtNight,
        createdAt: openedAtNight,
        updatedAt: closedAtNight,
      })
      .run();

    // Signing UTC day 2026-08-11 must NOT lock local business day 2026-08-10.
    const utcDaySignoffId = nanoid();
    db.insert(dayCloseSignoffs)
      .values({
        id: utcDaySignoffId,
        tenantId,
        businessDate: '2026-08-11',
        schemaVersion: 1,
        timeZone: 'America/Bogota',
        currencyCode: 'COP',
        reportSnapshot: {},
        reportHash: '0'.repeat(64),
        signedByUserId: adminId,
        signedByName: 'Admin',
        signedAt: '2026-08-12T06:00:00.000Z',
        signatureMethod: 'session',
      })
      .run();

    const summaryBeforeLocalSignoff = computeDayCloseSummary(db, {
      tenantId,
      sessionId: nightSessionId,
      viewerUserId: cashierId,
      includeProfit: false,
      canViewAnyCashierSession: false,
      timeZone: 'America/Bogota',
      now: withinWindowNow,
    });
    expect(summaryBeforeLocalSignoff.session.canSubmitCashierClosingNote).toBe(true);

    // Past 24 hours is expired.
    const summaryExpired = computeDayCloseSummary(db, {
      tenantId,
      sessionId: nightSessionId,
      viewerUserId: cashierId,
      includeProfit: false,
      canViewAnyCashierSession: false,
      timeZone: 'America/Bogota',
      now: expiredNow,
    });
    expect(summaryExpired.session.canSubmitCashierClosingNote).toBe(false);

    await expect(
      submitCashierClosingNote(
        {
          db,
          tenantId,
          siteId,
          user: { id: cashierId, role: 'cashier' },
          now: expiredNow,
        },
        { sessionId: nightSessionId, note: 'Demasiado tarde para agregar nota' }
      )
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' }),
    });

    // Signing local business day 2026-08-10 immediately blocks both read eligibility and write.
    const localDaySignoffId = nanoid();
    db.insert(dayCloseSignoffs)
      .values({
        id: localDaySignoffId,
        tenantId,
        businessDate: '2026-08-10',
        schemaVersion: 1,
        timeZone: 'America/Bogota',
        currencyCode: 'COP',
        reportSnapshot: {},
        reportHash: '1'.repeat(64),
        signedByUserId: adminId,
        signedByName: 'Admin',
        signedAt: '2026-08-11T04:00:00.000Z',
        signatureMethod: 'session',
      })
      .run();

    const summaryAfterLocalSignoff = computeDayCloseSummary(db, {
      tenantId,
      sessionId: nightSessionId,
      viewerUserId: cashierId,
      includeProfit: false,
      canViewAnyCashierSession: false,
      timeZone: 'America/Bogota',
      now: withinWindowNow,
    });
    expect(summaryAfterLocalSignoff.session.canSubmitCashierClosingNote).toBe(false);

    await expect(
      submitCashierClosingNote(
        {
          db,
          tenantId,
          siteId,
          user: { id: cashierId, role: 'cashier' },
          now: withinWindowNow,
        },
        { sessionId: nightSessionId, note: 'Día ya firmado en hora local' }
      )
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' }),
    });

    // Manager explainDifference also locks out cashierClosingNote.
    const explainedSessionId = nanoid();
    const freshNow = new Date().toISOString();
    db.insert(cashSessions)
      .values({
        id: explainedSessionId,
        tenantId,
        siteId,
        cashierId,
        registerName: 'Caja Ya Explicada',
        openingFloat: 100,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 95,
        overShort: -5,
        status: 'closed',
        openedAt: freshNow,
        closedAt: freshNow,
        createdAt: freshNow,
        updatedAt: freshNow,
      })
      .run();

    await callerAs({
      userId: adminId,
      email: 'admin@localhost',
      role: 'admin',
    }).cashSessions.explainDifference({
      sessionId: explainedSessionId,
      reason: 'wrong_change',
    });

    await expect(
      callerAs({
        userId: cashierId,
        email: 'cashier-note-1@localhost',
        role: 'cashier',
      }).cashSessions.submitCashierClosingNote({
        sessionId: explainedSessionId,
        note: 'Intento luego de dictamen del encargado',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' }),
    });

    // Sessions closed via startHandoff are excluded (CASHIER_CLOSING_NOTE_NOT_ALLOWED).
    const handoffSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: handoffSessionId,
        tenantId,
        siteId,
        cashierId,
        registerName: 'Caja Relevo',
        openingFloat: 100,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 90,
        overShort: -10,
        status: 'closed',
        openedAt: freshNow,
        closedAt: freshNow,
        createdAt: freshNow,
        updatedAt: freshNow,
      })
      .run();
    db.insert(cashSessionHandoffs)
      .values({
        id: nanoid(),
        tenantId,
        siteId,
        registerName: 'Caja Relevo',
        fromSessionId: handoffSessionId,
        fromCashierId: cashierId,
        status: 'pending',
        outgoingCount: 90,
        outgoingDenominations: [],
        note: 'Nota de relevo',
        fromSignature: 'session',
        handedOverAt: freshNow,
        createdAt: freshNow,
        updatedAt: freshNow,
      })
      .run();

    await expect(
      callerAs({
        userId: cashierId,
        email: 'cashier-note-1@localhost',
        role: 'cashier',
      }).cashSessions.submitCashierClosingNote({
        sessionId: handoffSessionId,
        note: 'Intento sobre relevo',
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' }),
    });
  });

  it('keeps unexplained_differences blocking, preserves legacy SHA-256 signoffs, includes notes in PDF v1, and aborts signDayClose on interleaving', async () => {
    const db = getDatabase();
    const adminCaller = () =>
      callerAs({ userId: adminId, email: 'admin@localhost', role: 'admin' });

    // 1. Historical sign-off without cashierNotes verifies SHA-256 + PDF v1 cleanly.
    const legacyDay = '2026-07-01';
    const legacyNow = new Date('2026-07-01T23:00:00.000Z');
    const legacyReport = await computeComprehensiveDayCloseReport(db, {
      tenantId,
      date: legacyDay,
      now: legacyNow,
    });
    expect('cashierNotes' in legacyReport.cash).toBe(false);

    const legacySigned = await signDayClose(db, {
      tenantId,
      actorId: adminId,
      date: legacyDay,
      operationId: `op-legacy-${nanoid()}`,
      now: legacyNow,
    });
    expect(legacySigned.pdf?.rendererVersion).toBe(1);
    const verifiedLegacy = getDayCloseSignoff(db, tenantId, legacyDay);
    expect(verifiedLegacy?.reportHash).toBe(hashCanonicalInput(verifiedLegacy?.report));
    expect(verifiedLegacy?.report.cash.cashierNotes).toBeUndefined();
    const verifiedLegacyPdf = getDayClosePdfArtifact(db, tenantId, legacySigned.pdf!.id);
    expect(verifiedLegacyPdf?.metadata.rendererVersion).toBe(1);

    // 2. Day with discrepant session + cashierClosingNote still blocks readyToSign.
    const raceDay = '2026-07-02';
    const raceClosedAt = '2026-07-02T20:00:00.000Z';
    const raceNow = new Date('2026-07-02T21:00:00.000Z');
    const raceSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: raceSessionId,
        tenantId,
        siteId,
        cashierId,
        registerName: 'Caja Cierre',
        openingFloat: 200,
        openingCountDenominations: [],
        expectedBalance: 200,
        actualCount: 185,
        overShort: -15,
        status: 'closed',
        openedAt: '2026-07-02T14:00:00.000Z',
        closedAt: raceClosedAt,
        createdAt: '2026-07-02T14:00:00.000Z',
        updatedAt: raceClosedAt,
      })
      .run();

    await submitCashierClosingNote(
      {
        db,
        tenantId,
        siteId,
        user: { id: cashierId, role: 'cashier' },
        now: raceNow,
      },
      { sessionId: raceSessionId, note: 'Faltaron monedas de 500 al cambiar billete' }
    );

    const checklist = await adminCaller().reports.dayClose.checklist({ date: raceDay });
    const checklistRow = checklist.sessions.find(s => s.id === raceSessionId);
    expect(checklistRow?.cashierClosingNote).toBe('Faltaron monedas de 500 al cambiar billete');
    expect(checklistRow?.cashierClosingNoteAt).toBe(raceNow.toISOString());
    expect(checklistRow?.differenceReason).toBeNull();

    const previewBlocked = await computeComprehensiveDayCloseReport(db, {
      tenantId,
      date: raceDay,
      now: raceNow,
    });
    expect(previewBlocked.readiness.readyToSign).toBe(false);
    expect(previewBlocked.readiness.blockers).toContain('unexplained_differences');
    expect(previewBlocked.cash.cashierNotes).toEqual([
      {
        sessionId: raceSessionId,
        registerName: 'Caja Cierre',
        cashierName: 'Andrés Cajero',
        overShort: -15,
        note: 'Faltaron monedas de 500 al cambiar billete',
        recordedAt: raceNow.toISOString(),
        differenceReason: null,
        differenceNote: null,
      },
    ]);

    // 3. Interleaving race: a second session on the same day gets a cashier note
    //    WHILE renderDayClosePdf is running -> signDayClose aborts with DAY_CLOSE_EVIDENCE_CHANGED.
    await adminCaller().cashSessions.explainDifference({
      sessionId: raceSessionId,
      reason: 'wrong_change',
    });

    const lateSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: lateSessionId,
        tenantId,
        siteId,
        cashierId: otherCashierId,
        registerName: 'Caja Carrera',
        openingFloat: 100,
        openingCountDenominations: [],
        expectedBalance: 100,
        actualCount: 95,
        overShort: -5,
        status: 'closed',
        differenceReason: 'other',
        differenceNote: 'Revisado por encargado',
        differenceExplainedBy: adminId,
        differenceExplainedAt: '2026-07-02T21:10:00.000Z',
        openedAt: '2026-07-02T14:00:00.000Z',
        closedAt: '2026-07-02T20:30:00.000Z',
        createdAt: '2026-07-02T14:00:00.000Z',
        updatedAt: '2026-07-02T21:10:00.000Z',
      })
      .run();

    const realRenderPdf = dayClosePdfModule.renderDayClosePdf;
    const renderSpy = vi
      .spyOn(dayClosePdfModule, 'renderDayClosePdf')
      .mockImplementationOnce(async pdfInput => {
        const buffer = await realRenderPdf(pdfInput);
        // Simulate a cashier note landing during PDF rendering before the IMMEDIATE tx opens.
        db.update(cashSessions)
          .set({
            cashierClosingNote: 'Nota concurrente durante render PDF',
            cashierClosingNoteAt: '2026-07-02T21:15:00.000Z',
            updatedAt: '2026-07-02T21:15:00.000Z',
          })
          .where(and(eq(cashSessions.id, lateSessionId), eq(cashSessions.tenantId, tenantId)))
          .run();
        return buffer;
      });

    await expect(
      signDayClose(db, {
        tenantId,
        actorId: adminId,
        date: raceDay,
        operationId: `op-race-${nanoid()}`,
        now: new Date('2026-07-02T21:14:00.000Z'),
      })
    ).rejects.toMatchObject({
      cause: expect.objectContaining({ errorCode: 'DAY_CLOSE_EVIDENCE_CHANGED' }),
    });
    expect(renderSpy).toHaveBeenCalledTimes(1);
    expect(getDayCloseSignoff(db, tenantId, raceDay)).toBeNull();
    expect(
      db
        .select()
        .from(dayCloseArtifacts)
        .where(eq(dayCloseArtifacts.tenantId, tenantId))
        .all()
        .filter(a => a.filename.includes(raceDay))
    ).toHaveLength(0);

    // Retrying signDayClose now sees both notes and succeeds with rendererVersion = 1.
    const signedWithNotes = await signDayClose(db, {
      tenantId,
      actorId: adminId,
      date: raceDay,
      operationId: `op-retry-${nanoid()}`,
      now: new Date('2026-07-02T21:16:00.000Z'),
    });
    expect(signedWithNotes.pdf?.rendererVersion).toBe(1);
    const verifiedWithNotes = getDayCloseSignoff(db, tenantId, raceDay);
    expect(verifiedWithNotes?.report.cash.cashierNotes).toHaveLength(2);
  });
});

describe('migration 0127_cash_session_cashier_note (N-1 -> N, plain and SQLCipher)', () => {
  let workdir: string | null = null;

  afterEach(() => {
    closeDatabase();
    if (workdir) {
      rmSync(workdir, { recursive: true, force: true });
      workdir = null;
    }
  });

  function seedPopulatedPre0127(sqlite: DatabaseType.Database) {
    sqlite.exec(`
      INSERT INTO tenants (id, name, slug) VALUES ('t-126', 'Mig 126', 'mig-126');
      INSERT INTO companies (id, tenant_id, name) VALUES ('c-126', 't-126', 'Mig 126');
      INSERT INTO sites (id, tenant_id, company_id, name)
        VALUES ('s-126', 't-126', 'c-126', 'Sede Central');
      INSERT INTO users (id, tenant_id, name, email, password_hash, role)
        VALUES ('u-126', 't-126', 'Cajero 126', 'cajero126@example.test', 'unused', 'cashier');
      INSERT INTO employee_shifts (id, tenant_id, site_id, user_id, clocked_in_at)
        VALUES ('shift-126', 't-126', 's-126', 'u-126', '2026-10-01T08:00:00.000Z');
      INSERT INTO cash_sessions
        (id, tenant_id, site_id, cashier_id, employee_shift_id, register_name, opening_float, opening_count_denominations, expected_balance, actual_count, over_short, status, opened_at, closed_at)
      VALUES
        ('cs-126-closed', 't-126', 's-126', 'u-126', 'shift-126', 'Caja 1', 100, '[]', 150, 140, -10, 'closed', '2026-10-01T08:05:00.000Z', '2026-10-01T16:00:00.000Z'),
        ('cs-126-open', 't-126', 's-126', 'u-126', 'shift-126', 'Caja 2', 50, '[]', 50, NULL, NULL, 'open', '2026-10-01T16:05:00.000Z', NULL);
      INSERT INTO products (id, tenant_id, name, sku, price, cost, initial_cost)
        VALUES ('prod-126', 't-126', 'Producto 126', 'SKU-126', 50, 20, 20);
      INSERT INTO sales (id, tenant_id, sale_number, subtotal, total, payment_method, payment_status, status, created_by, cash_session_id)
        VALUES ('sale-126', 't-126', 'VTA-126-1', 50, 50, 'cash', 'paid', 'completed', 'u-126', 'cs-126-closed');
      INSERT INTO sale_items (id, sale_id, product_id, product_name_snapshot, product_sku_snapshot, quantity, unit_price, total)
        VALUES ('si-126', 'sale-126', 'prod-126', 'Producto 126', 'SKU-126', 1, 50, 50);
      INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount)
        VALUES ('sp-126', 't-126', 'sale-126', 'cash', 50);
      INSERT INTO cash_movements (id, tenant_id, session_id, type, amount, created_by)
        VALUES ('cm-126', 't-126', 'cs-126-closed', 'sale', 50, 'u-126');
      INSERT INTO cash_session_handoffs
        (id, tenant_id, site_id, register_name, from_session_id, from_cashier_id, status, outgoing_count, outgoing_denominations, from_signature, handed_over_at)
      VALUES
        ('ho-126', 't-126', 's-126', 'Caja 1', 'cs-126-closed', 'u-126', 'pending', 140, '[]', 'session', '2026-10-01T16:00:00.000Z');
    `);
  }

  async function verifyPost0127(sqlite: DatabaseType.Database) {
    expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);

    // All 5 attendance triggers from 0020 remain present.
    const triggerNames = sqlite
      .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
      .all()
      .map(row => (row as { name: string }).name);
    for (const expectedTrigger of EXPECTED_ATTENDANCE_TRIGGERS) {
      expect(triggerNames).toContain(expectedTrigger);
    }

    // Functional check: employee_shifts_no_clock_out_on_cash_session still aborts while cs-126-open is open.
    expect(() =>
      sqlite
        .prepare(
          "UPDATE employee_shifts SET clocked_out_at = '2026-10-01T17:00:00.000Z' WHERE id = 'shift-126'"
        )
        .run()
    ).toThrow(/EMPLOYEE_SHIFT_CASH_SESSION_OPEN/);

    // Existing rows preserve data and have NULL cashier closing note columns.
    const row = sqlite
      .prepare(
        'SELECT actual_count, over_short, cashier_closing_note, cashier_closing_note_at FROM cash_sessions WHERE id = ?'
      )
      .get('cs-126-closed') as Record<string, unknown>;
    expect(row).toEqual({
      actual_count: 140,
      over_short: -10,
      cashier_closing_note: null,
      cashier_closing_note_at: null,
    });

    await assertTenantDbConsistency(getDatabase(), 't-126');
  }

  it.each([
    { label: 'plain SQLite', encryptionKey: undefined },
    { label: 'SQLCipher encrypted', encryptionKey: '0123456789abcdef'.repeat(4) },
  ])(
    'upgrades populated N-1 DB to N cleanly on $label without rebuilding cash_sessions or dropping 0020 triggers',
    async ({ encryptionKey }) => {
      workdir = mkdtempSync(join(tmpdir(), 'puntovivo-0127-'));
      const dbPath = join(workdir, 'upgrade.db');
      const prefixDir = createMigrationsPrefix(workdir, 126);

      await initDatabase({
        dbPath,
        ...(encryptionKey ? { encryptionKey } : {}),
        seedData: false,
        migrationsFolder: prefixDir,
      });
      seedPopulatedPre0127(rawClient());
      closeDatabase();

      await initDatabase({
        dbPath,
        ...(encryptionKey ? { encryptionKey } : {}),
        seedData: false,
        migrationsFolder: MIGRATIONS,
      });
      await verifyPost0127(rawClient());
    },
    180_000
  );
});
