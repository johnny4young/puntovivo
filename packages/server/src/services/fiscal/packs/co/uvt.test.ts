import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../../../../index.js';
import { getDatabase } from '../../../../db/index.js';
import { auditLogs, tenantLocaleSettings, tenants, users } from '../../../../db/schema.js';
import { appRouter } from '../../../../trpc/router.js';
import type { Context } from '../../../../trpc/context.js';
import {
  assertColombiaUvtHorizon,
  CO_UVT_SCHEDULE,
  listColombiaUvtSchedule,
  mergeCoUvtAnnualOverrideIntoTenantSettings,
  readCoUvtAnnualOverrides,
  resolveColombiaUvt,
} from './uvt.js';

describe('Colombia annual UVT schedule (pure)', () => {
  it('resolves official 2025, 2026 and provisional 2027 values by year and ISO date', () => {
    expect(resolveColombiaUvt(2025)).toMatchObject({
      year: 2025,
      valueCop: 49_799,
      status: 'official',
      canOverride: false,
    });
    expect(resolveColombiaUvt('2026-12-31')).toMatchObject({
      year: 2026,
      valueCop: 52_374,
      status: 'official',
      canOverride: false,
    });
    expect(resolveColombiaUvt('2027-01-01T08:30:00-05:00')).toMatchObject({
      year: 2027,
      valueCop: 55_673,
      builtInValueCop: 55_673,
      status: 'provisional_pending_resolution',
      canOverride: true,
      variationPercent: 6.3,
    });
  });

  it('fails closed on unsupported years or malformed dates', () => {
    expect(() => resolveColombiaUvt(2024)).toThrow(/CO_UVT_YEAR_UNAVAILABLE/);
    expect(() => resolveColombiaUvt('2035-01-01')).toThrow(/CO_UVT_YEAR_UNAVAILABLE/);
    expect(() => resolveColombiaUvt('not-a-date')).toThrow(/CO_UVT_INVALID_DATE/);
    expect(() => resolveColombiaUvt(2026.5)).toThrow(/CO_UVT_INVALID_YEAR/);
  });

  it('enforces a minimum 30-day forward horizon on the built-in schedule', () => {
    const todayIso = new Date().toISOString().slice(0, 10);
    expect(() => assertColombiaUvtHorizon(todayIso, 30)).not.toThrow();
    expect(() => assertColombiaUvtHorizon('2027-12-15', 30)).toThrow(/CO_UVT_HORIZON_EXPIRED/);
  });

  it('ignores malformed or non-provisional overrides when reading tenant settings', () => {
    const parsed = readCoUvtAnnualOverrides({
      fiscal: {
        co: {
          uvtAnnualOverrides: {
            '2026': {
              year: 2026,
              valueCop: 99_999,
              resolutionNote: 'Should not override official year',
              updatedAt: '2026-12-18T12:00:00Z',
              updatedByUserId: 'u-1',
            },
            '2027': {
              year: 2027,
              valueCop: 55_700,
              resolutionNote: 'Res. DIAN 000250 del 19 dic 2026',
              updatedAt: '2026-12-19T12:00:00Z',
              updatedByUserId: 'u-1',
            },
            bad: { year: 2027, valueCop: 5 },
          },
        },
      },
    });

    expect(Object.keys(parsed)).toEqual(['2027']);
    const resolved2027 = resolveColombiaUvt(2027, parsed);
    expect(resolved2027).toMatchObject({
      year: 2027,
      valueCop: 55_700,
      builtInValueCop: 55_673,
      status: 'tenant_confirmed',
      resolutionRef: 'Res. DIAN 000250 del 19 dic 2026',
    });
  });

  it('preserves unrelated tenant and fiscal.co settings during immutable merge', () => {
    const merged = mergeCoUvtAnnualOverrideIntoTenantSettings(
      {
        fiscal_dian_enabled: true,
        fiscal: { co: { nit: '900373115-3' }, mx: { rfc: 'XAXX010101000' } },
        otherKey: 42,
      },
      {
        year: 2027,
        valueCop: 55_673,
        resolutionNote: 'Res. DIAN 000250 del 19 dic 2026',
        updatedAt: '2026-12-19T12:00:00Z',
        updatedByUserId: 'admin-1',
      }
    );

    expect(merged.fiscal_dian_enabled).toBe(true);
    expect(merged.otherKey).toBe(42);
    expect((merged.fiscal as Record<string, unknown>).mx).toEqual({ rfc: 'XAXX010101000' });
    expect(((merged.fiscal as Record<string, unknown>).co as Record<string, unknown>).nit).toBe(
      '900373115-3'
    );
    expect(listColombiaUvtSchedule(readCoUvtAnnualOverrides(merged)).length).toBe(
      CO_UVT_SCHEDULE.length
    );
  });
});

describe('fiscalSettings UVT procedures (router integration)', () => {
  let server: PuntovivoServer;
  let coTenantId: string;
  let mxTenantId: string;
  let coAdminId: string;
  let coCashierId: string;
  let mxAdminId: string;

  function makeCaller(tenantId: string, userId: string, role: 'admin' | 'cashier') {
    const ctx: Context = {
      req: { headers: {} } as Context['req'],
      res: {} as Context['res'],
      db: getDatabase(),
      tenantId,
      siteId: null,
      user: {
        id: userId,
        email: `${role}@test.local`,
        role,
        tenantId,
      },
    };
    return appRouter.createCaller(ctx);
  }

  beforeEach(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const now = new Date().toISOString();

    coTenantId = 'tenant-co-uvt';
    mxTenantId = 'tenant-mx-uvt';
    coAdminId = 'user-co-admin';
    coCashierId = 'user-co-cashier';
    mxAdminId = 'user-mx-admin';

    db.insert(tenants)
      .values([
        {
          id: coTenantId,
          name: 'Tienda CO',
          slug: 'tienda-co-uvt',
          settings: {
            country: 'CO',
            currency: 'COP',
            timezone: 'America/Bogota',
            fiscal_dian_enabled: true,
          },
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: mxTenantId,
          name: 'Tienda MX',
          slug: 'tienda-mx-uvt',
          settings: {
            country: 'MX',
            currency: 'MXN',
            timezone: 'America/Mexico_City',
          },
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();

    db.insert(tenantLocaleSettings)
      .values([
        {
          tenantId: coTenantId,
          countryCode: 'CO',
          currencyOverride: 'COP',
          version: 1,
          updatedAt: now,
        },
        {
          tenantId: mxTenantId,
          countryCode: 'MX',
          currencyOverride: 'MXN',
          version: 1,
          updatedAt: now,
        },
      ])
      .run();

    db.insert(users)
      .values([
        {
          id: coAdminId,
          tenantId: coTenantId,
          email: 'admin@co.test',
          name: 'Admin CO',
          passwordHash: 'hash',
          role: 'admin',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: coCashierId,
          tenantId: coTenantId,
          email: 'cashier@co.test',
          name: 'Cajero CO',
          passwordHash: 'hash',
          role: 'cashier',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
        {
          id: mxAdminId,
          tenantId: mxTenantId,
          email: 'admin@mx.test',
          name: 'Admin MX',
          passwordHash: 'hash',
          role: 'admin',
          isActive: true,
          createdAt: now,
          updatedAt: now,
        },
      ])
      .run();
  });

  afterEach(async () => {
    await server.close();
  });

  it('returns the schedule for Colombia tenants and empty schedule for non-CO tenants', async () => {
    const coCaller = makeCaller(coTenantId, coAdminId, 'admin');
    const mxCaller = makeCaller(mxTenantId, mxAdminId, 'admin');

    const coRes = await coCaller.fiscalSettings.getCoUvtSchedule();
    expect(coRes.countryCode).toBe('CO');
    expect(coRes.schedule.map(entry => entry.year)).toEqual([2025, 2026, 2027]);
    expect(coRes.schedule[2]).toMatchObject({
      year: 2027,
      valueCop: 55_673,
      status: 'provisional_pending_resolution',
      canOverride: true,
    });

    const mxRes = await mxCaller.fiscalSettings.getCoUvtSchedule();
    expect(mxRes.countryCode).toBe('MX');
    expect(mxRes.schedule).toEqual([]);
  });

  it('persists an audited 2027 override and keeps it intact across updateCo writes', async () => {
    const coCaller = makeCaller(coTenantId, coAdminId, 'admin');

    const updated = await coCaller.fiscalSettings.setCoUvtOverride({
      year: 2027,
      valueCop: 55_673,
      resolutionNote: 'Res. DIAN 000249 del 18 dic 2026',
    });

    expect(updated.ok).toBe(true);
    expect(updated.schedule.find(item => item.year === 2027)).toMatchObject({
      valueCop: 55_673,
      status: 'tenant_confirmed',
      resolutionRef: 'Res. DIAN 000249 del 18 dic 2026',
    });

    // Updating unrelated CO fiscal fields must preserve the annual UVT override.
    await coCaller.fiscalSettings.updateCo({
      nit: '900373115-3',
    });

    const reloaded = await coCaller.fiscalSettings.getCoUvtSchedule();
    expect(reloaded.schedule.find(item => item.year === 2027)?.status).toBe('tenant_confirmed');

    const db = getDatabase();
    const audit = db
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.tenantId, coTenantId))
      .all()
      .find(row => row.action === 'fiscal_co.uvt_override.updated');
    expect(audit).toBeDefined();
    expect(audit?.actorId).toBe(coAdminId);
    expect(audit?.after).toMatchObject({
      year: 2027,
      valueCop: 55_673,
      resolutionNote: 'Res. DIAN 000249 del 18 dic 2026',
    });
  });

  it('enforces admin role, provisional-year restriction, and Colombia-only guard', async () => {
    const cashierCaller = makeCaller(coTenantId, coCashierId, 'cashier');
    await expect(
      cashierCaller.fiscalSettings.setCoUvtOverride({
        year: 2027,
        valueCop: 55_673,
        resolutionNote: 'Res. DIAN 000249 del 18 dic 2026',
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });

    const coCaller = makeCaller(coTenantId, coAdminId, 'admin');
    await expect(
      coCaller.fiscalSettings.setCoUvtOverride({
        year: 2026,
        valueCop: 52_374,
        resolutionNote: 'Intento sobre vigencia oficial',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    const mxCaller = makeCaller(mxTenantId, mxAdminId, 'admin');
    await expect(
      mxCaller.fiscalSettings.setCoUvtOverride({
        year: 2027,
        valueCop: 55_673,
        resolutionNote: 'Res. DIAN 000249 del 18 dic 2026',
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
  });
});
