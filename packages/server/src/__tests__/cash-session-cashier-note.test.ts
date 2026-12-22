import { randomUUID } from 'node:crypto';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessionHandoffs,
  cashSessions,
  companies,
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
import { registerDevice as registerDeviceService } from '../services/devices/devicesService.js';
import { hashCanonicalInput } from '../services/idempotency/keyHasher.js';
import { appRouter } from '../trpc/router.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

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

  it('keeps unexplained_differences blocking, preserves legacy SHA-256 signoffs, includes notes in the signed evidence', async () => {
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
    const notedDay = '2026-07-02';
    const notedClosedAt = '2026-07-02T20:00:00.000Z';
    const notedNow = new Date('2026-07-02T21:00:00.000Z');
    const notedSessionId = nanoid();
    db.insert(cashSessions)
      .values({
        id: notedSessionId,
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
        closedAt: notedClosedAt,
        createdAt: '2026-07-02T14:00:00.000Z',
        updatedAt: notedClosedAt,
      })
      .run();

    await submitCashierClosingNote(
      {
        db,
        tenantId,
        siteId,
        user: { id: cashierId, role: 'cashier' },
        now: notedNow,
      },
      { sessionId: notedSessionId, note: 'Faltaron monedas de 500 al cambiar billete' }
    );

    const checklist = await adminCaller().reports.dayClose.checklist({ date: notedDay });
    const checklistRow = checklist.sessions.find(s => s.id === notedSessionId);
    expect(checklistRow?.cashierClosingNote).toBe('Faltaron monedas de 500 al cambiar billete');
    expect(checklistRow?.cashierClosingNoteAt).toBe(notedNow.toISOString());
    expect(checklistRow?.differenceReason).toBeNull();

    const previewBlocked = await computeComprehensiveDayCloseReport(db, {
      tenantId,
      date: notedDay,
      now: notedNow,
    });
    expect(previewBlocked.readiness.readyToSign).toBe(false);
    expect(previewBlocked.readiness.blockers).toContain('unexplained_differences');
    expect(previewBlocked.cash.cashierNotes).toEqual([
      {
        sessionId: notedSessionId,
        registerName: 'Caja Cierre',
        cashierName: 'Andrés Cajero',
        overShort: -15,
        note: 'Faltaron monedas de 500 al cambiar billete',
        recordedAt: notedNow.toISOString(),
        differenceReason: null,
        differenceNote: null,
      },
    ]);

    // 3. Once the manager records the reason, the frozen evidence keeps the note.
    await adminCaller().cashSessions.explainDifference({
      sessionId: notedSessionId,
      reason: 'wrong_change',
    });
    const signedWithNotes = await signDayClose(db, {
      tenantId,
      actorId: adminId,
      date: notedDay,
      operationId: `op-notes-${nanoid()}`,
      now: new Date('2026-07-02T21:16:00.000Z'),
    });
    expect(signedWithNotes.pdf?.rendererVersion).toBe(1);
    const verifiedWithNotes = getDayCloseSignoff(db, tenantId, notedDay);
    expect(verifiedWithNotes?.report.cash.cashierNotes).toEqual([
      expect.objectContaining({
        sessionId: notedSessionId,
        note: 'Faltaron monedas de 500 al cambiar billete',
        differenceReason: 'wrong_change',
      }),
    ]);
  });
});
