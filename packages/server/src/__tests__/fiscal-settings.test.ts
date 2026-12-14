/**
 * Tests del router `fiscal.settings.*`.
 *
 * Cobertura:
 *
 * - `getByCountry({MX})` para tenant fresco devuelve settings vacíos
 *   + readiness rojo con MISSING_RFC + MISSING_RESOLUTION +
 *   MISSING_CERTIFICATE.
 * - `getByCountry({CO})` devuelve settings CO vacíos + readiness rojo
 *   de presencia con NIT / resolución / rango faltantes.
 * - `getByCountry({CL})` devuelve readiness rojo con RUT /
 *   resolución / certificado faltantes.
 * - `updateMx` happy path con RFC + régimen + lugar válidos →
 *   persiste y devuelve readiness verde.
 * - `updateMx` con RFC inválido → tira FISCAL_RFC_INVALID.
 * - `updateMx` con régimen no en catálogo → tira FISCAL_REGIMEN_INVALID.
 * - Cashier llamando `getByCountry` → FORBIDDEN.
 * - Aislamiento multi-tenant: el update del tenant A no toca al tenant B.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { TRPCError } from '@trpc/server';
import { eq } from 'drizzle-orm';
import { hash } from 'argon2';
import { nanoid } from 'nanoid';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { tenants, users } from '../db/schema.js';
import { ServerErrorWithCode } from '../lib/errorCodes.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';

let server: PuntovivoServer;
let tenantA: string;
let tenantB: string;
let adminA: string;
let cashierA: string;

function createCtx(opts: {
  tenantId: string;
  userId: string;
  role: 'admin' | 'cashier' | 'manager';
}): Context {
  const db = getDatabase();
  return {
    req: {
      server: server.app,
      headers: {},
      user: {
        userId: opts.userId,
        email: 'ctx@example.com',
        role: opts.role,
        tenantId: opts.tenantId,
      },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: {
      id: opts.userId,
      email: 'ctx@example.com',
      role: opts.role,
      tenantId: opts.tenantId,
    },
    tenantId: opts.tenantId,
    siteId: null,
  };
}

beforeAll(async () => {
  server = await createServer({ dbPath: ':memory:', verbose: false });
  const db = getDatabase();
  const now = new Date().toISOString();

  tenantA = nanoid();
  tenantB = nanoid();
  await db.insert(tenants).values([
    {
      id: tenantA,
      name: 'Fiscal Tenant A',
      slug: `fiscal-a-${nanoid(6)}`,
      settings: {},
      createdAt: now,
      updatedAt: now,
    },
    {
      id: tenantB,
      name: 'Fiscal Tenant B',
      slug: `fiscal-b-${nanoid(6)}`,
      settings: {},
      createdAt: now,
      updatedAt: now,
    },
  ]);

  adminA = nanoid();
  cashierA = nanoid();
  await db.insert(users).values([
    {
      id: adminA,
      tenantId: tenantA,
      email: 'fiscal-admin@example.com',
      name: 'Fiscal Admin',
      passwordHash: await hash('FiscalPass123!'),
      sessionVersion: 1,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    },
    {
      id: cashierA,
      tenantId: tenantA,
      email: 'fiscal-cashier@example.com',
      name: 'Fiscal Cashier',
      passwordHash: await hash('FiscalPass123!'),
      sessionVersion: 1,
      role: 'cashier',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    },
  ]);
});

afterAll(async () => {
  if (server) await server.close();
});

beforeEach(async () => {
  // Limpiar settings entre tests para que cada uno arranque fresco.
  const db = getDatabase();
  await db.update(tenants).set({ settings: {} }).where(eq(tenants.id, tenantA));
  await db.update(tenants).set({ settings: {} }).where(eq(tenants.id, tenantB));
});

describe('fiscalSettings.getByCountry', () => {
  it('MX para tenant fresco → settings vacíos + readiness rojo con 3 issues', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.getByCountry({
      countryCode: 'MX',
    });
    expect(result.countryCode).toBe('MX');
    expect(result.maturity).toBe('draft'); // unsigned CFDI draft
    expect(result.settings).toMatchObject({
      enabled: false,
      rfc: null,
      regimenFiscalCode: null,
      lugarExpedicion: null,
      environment: 'sandbox',
    });
    expect(result.validation.ok).toBe(false);
    const codes = result.validation.issues.map(i => i.code).sort();
    expect(codes).toEqual(['MISSING_CERTIFICATE', 'MISSING_RESOLUTION', 'MISSING_RFC']);
    //  promovió MX de NotImplemented a real adapter — los
    // flags `notImplemented` / `availableInTicket` ya no aplican.
    // El readiness sigue siendo rojo porque los settings están
    // vacíos (3 issues), pero ya no es un stub gated.
  });

  it('CO para tenant fresco → settings CO vacíos + readiness rojo con NIT/software', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.getByCountry({
      countryCode: 'CO',
    });
    expect(result.countryCode).toBe('CO');
    expect(result.maturity).toBe('mock'); // mock, no DIAN transmission
    // CO ya no devuelve settings:null; trae la proyección real
    // del namespace fiscal.co + un readiness de PRESENCIA (no mock ok).
    expect(result.settings).toMatchObject({
      enabled: false,
      nit: null,
      environment: 'habilitacion',
      softwareId: null,
      softwarePinConfigured: false,
    });
    expect(result.settings).not.toHaveProperty('softwarePin');
    expect(result.settings).not.toHaveProperty('rangeFrom');
    expect(result.validation.ok).toBe(false);
    const codes = result.validation.issues.map(i => i.code).sort();
    expect(codes).toEqual([
      'MISSING_ISSUER_ADDRESS',
      'MISSING_NIT',
      'MISSING_ORGANIZATION_TYPE',
      'MISSING_SOFTWARE',
      'MISSING_TAX_LEVEL_CODE',
    ]);
  });

  it('CL devuelve readiness rojo con MISSING_RUT/MISSING_RESOLUTION/MISSING_CERTIFICATE', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.getByCountry({
      countryCode: 'CL',
    });
    expect(result.countryCode).toBe('CL');
    expect(result.maturity).toBe('draft'); // unsigned DTE draft
    expect(result.validation.ok).toBe(false);
    const codes = result.validation.issues.map(i => i.code);
    expect(codes).toContain('MISSING_RUT');
    expect(codes).toContain('MISSING_RESOLUTION');
    expect(codes).toContain('MISSING_CERTIFICATE');
    //  lifted the notImplemented stub: the adapter now
    // serializes valid DTE 1.0 XML drafts.  is what remains
    // (XAdES signature + SII transmission), but the top-level
    // availableInTicket marker is gone now.
  });

  it('rechaza cashier con FORBIDDEN', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: cashierA, role: 'cashier' })
    );
    let caught: unknown;
    try {
      await caller.fiscalSettings.getByCountry({ countryCode: 'MX' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    expect((caught as TRPCError).code).toBe('FORBIDDEN');
  });
});

describe('fiscalSettings.updateMx', () => {
  it('happy path: RFC + régimen + lugar válidos → persiste + readiness verde', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.updateMx({
      enabled: true,
      rfc: 'XEXX010101000',
      regimenFiscalCode: '601',
      lugarExpedicion: '06700',
      environment: 'sandbox',
    });
    expect(result.ok).toBe(true);
    expect(result.settings.rfc).toBe('XEXX010101000');
    expect(result.settings.regimenFiscalCode).toBe('601');
    expect(result.settings.enabled).toBe(true);
    expect(result.validation.ok).toBe(true);

    // El subsequent get refleja lo persistido.
    const fetched = await caller.fiscalSettings.getByCountry({
      countryCode: 'MX',
    });
    expect(fetched.settings).toMatchObject({
      enabled: true,
      rfc: 'XEXX010101000',
      regimenFiscalCode: '601',
      lugarExpedicion: '06700',
      environment: 'sandbox',
    });
  });

  it('RFC inválido → tira FISCAL_RFC_INVALID', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    let caught: unknown;
    try {
      await caller.fiscalSettings.updateMx({ rfc: 'BAD123' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    const cause = (caught as TRPCError).cause;
    expect(cause).toBeInstanceOf(ServerErrorWithCode);
    expect((cause as ServerErrorWithCode).errorCode).toBe('FISCAL_RFC_INVALID');
  });

  it('régimen fuera del catálogo → tira FISCAL_REGIMEN_INVALID', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    let caught: unknown;
    try {
      await caller.fiscalSettings.updateMx({ regimenFiscalCode: '999' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    const cause = (caught as TRPCError).cause;
    expect(cause).toBeInstanceOf(ServerErrorWithCode);
    expect((cause as ServerErrorWithCode).errorCode).toBe('FISCAL_REGIMEN_INVALID');
  });

  it('aislamiento multi-tenant: update del A no toca settings del B', async () => {
    const callerA = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    await callerA.fiscalSettings.updateMx({
      rfc: 'XEXX010101000',
      regimenFiscalCode: '601',
      lugarExpedicion: '06700',
    });

    // Crear admin del tenant B para query aislada.
    const db = getDatabase();
    const adminB = nanoid();
    const now = new Date().toISOString();
    await db.insert(users).values({
      id: adminB,
      tenantId: tenantB,
      email: 'fiscal-admin-b@example.com',
      name: 'Fiscal Admin B',
      passwordHash: await hash('FiscalPassB!'),
      sessionVersion: 1,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const callerB = appRouter.createCaller(
      createCtx({ tenantId: tenantB, userId: adminB, role: 'admin' })
    );
    const fetched = await callerB.fiscalSettings.getByCountry({
      countryCode: 'MX',
    });
    expect(fetched.settings).toMatchObject({
      enabled: false,
      rfc: null,
      regimenFiscalCode: null,
    });
  });
});

describe('fiscalSettings.updateCl', () => {
  it('happy path: RUT + giro + comuna + casa matriz válidos → persiste + readiness verde', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.updateCl({
      enabled: true,
      rut: '55555555-5',
      giroCode: '4711',
      comunaCode: 13101,
      casaMatriz: 'Av Apoquindo 4500',
      environment: 'certificacion',
    });
    expect(result.ok).toBe(true);
    expect(result.settings.rut).toBe('55555555-5');
    expect(result.settings.giroCode).toBe('4711');
    expect(result.settings.enabled).toBe(true);
    expect(result.validation.ok).toBe(true);

    // El subsequent get refleja lo persistido.
    const fetched = await caller.fiscalSettings.getByCountry({
      countryCode: 'CL',
    });
    expect(fetched.settings).toMatchObject({
      enabled: true,
      rut: '55555555-5',
      giroCode: '4711',
      comunaCode: 13101,
      casaMatriz: 'Av Apoquindo 4500',
      environment: 'certificacion',
    });
  });

  it('RUT inválido → tira FISCAL_RUT_INVALID', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    let caught: unknown;
    try {
      await caller.fiscalSettings.updateCl({ rut: 'BAD123' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    const cause = (caught as TRPCError).cause;
    expect(cause).toBeInstanceOf(ServerErrorWithCode);
    expect((cause as ServerErrorWithCode).errorCode).toBe('FISCAL_RUT_INVALID');
  });

  it('giro fuera del catálogo CIIU.cl → tira FISCAL_REGIMEN_INVALID', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    let caught: unknown;
    try {
      await caller.fiscalSettings.updateCl({ giroCode: '9999' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    const cause = (caught as TRPCError).cause;
    expect(cause).toBeInstanceOf(ServerErrorWithCode);
    expect((cause as ServerErrorWithCode).errorCode).toBe('FISCAL_REGIMEN_INVALID');
  });

  it('aislamiento multi-tenant: update CL del A no toca settings del B', async () => {
    const callerA = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    await callerA.fiscalSettings.updateCl({
      rut: '55555555-5',
      giroCode: '4711',
      comunaCode: 13101,
      casaMatriz: 'Av Apoquindo 4500',
    });

    // Tenant B sigue limpio (otro admin con mismo countryCode).
    const db = getDatabase();
    const adminBcl = nanoid();
    const now = new Date().toISOString();
    await db.insert(users).values({
      id: adminBcl,
      tenantId: tenantB,
      email: 'fiscal-admin-bcl@example.com',
      name: 'Fiscal Admin B CL',
      passwordHash: await hash('FiscalPassBcl!'),
      sessionVersion: 1,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    const callerB = appRouter.createCaller(
      createCtx({ tenantId: tenantB, userId: adminBcl, role: 'admin' })
    );
    const fetched = await callerB.fiscalSettings.getByCountry({
      countryCode: 'CL',
    });
    expect(fetched.settings).toMatchObject({
      enabled: false,
      rut: null,
      giroCode: null,
      comunaCode: null,
      casaMatriz: null,
    });
  });
});

describe('fiscalSettings.updateCo', () => {
  it('happy path: NIT + software → persiste flag legacy + fiscal.co + readiness verde', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.updateCo({
      enabled: true,
      nit: '900123456-8',
      environment: 'produccion',
      softwareId: 'sw-1',
      softwarePin: '12301',
      organizationType: '1',
      taxLevelCode: 'O-47',
      taxRegimeCode: '48',
      municipalityCode: '11001',
      municipalityName: 'Bogotá, D.C.',
      departmentCode: '11',
      departmentName: 'Bogotá',
      addressLine: 'Carrera 7 # 71-21',
    });
    expect(result.ok).toBe(true);
    expect(result.settings).toMatchObject({
      enabled: true,
      nit: '900123456-8',
      environment: 'produccion',
      softwareId: 'sw-1',
      softwarePinConfigured: true,
    });
    expect(result.settings).not.toHaveProperty('softwarePin');
    expect(result.validation.ok).toBe(true);

    // El subsequent get refleja lo persistido + el flag legacy.
    const fetched = await caller.fiscalSettings.getByCountry({
      countryCode: 'CO',
    });
    expect(fetched.settings).toMatchObject({
      enabled: true,
      nit: '900123456-8',
      softwarePinConfigured: true,
    });
    expect(JSON.stringify(fetched)).not.toContain('12301');

    // El switch maestro se persistió en el flag legacy fiscal_dian_enabled.
    const db = getDatabase();
    const row = await db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantA))
      .get();
    const settings = (row?.settings ?? {}) as Record<string, unknown>;
    expect(settings.fiscal_dian_enabled).toBe(true);
    expect(settings).toMatchObject({ fiscal: { co: { softwarePin: '12301' } } });
  });

  it('software PIN: omitido lo conserva, null lo borra', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    await caller.fiscalSettings.updateCo({ softwareId: 'sw-1', softwarePin: '12301' });

    const kept = await caller.fiscalSettings.updateCo({ environment: 'habilitacion' });
    expect(kept.settings.softwarePinConfigured).toBe(true);

    const cleared = await caller.fiscalSettings.updateCo({ softwarePin: null });
    expect(cleared.settings.softwarePinConfigured).toBe(false);
    expect(cleared.settings.softwareId).toBe('sw-1');
  });

  it('config incompleta → readiness rojo con los issues faltantes', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const result = await caller.fiscalSettings.updateCo({
      enabled: true,
      nit: '900123456-8',
    });
    expect(result.validation.ok).toBe(false);
    const codes = result.validation.issues.map(i => i.code).sort();
    expect(codes).toEqual([
      'MISSING_ISSUER_ADDRESS',
      'MISSING_ORGANIZATION_TYPE',
      'MISSING_SOFTWARE',
      'MISSING_TAX_LEVEL_CODE',
    ]);
  });

  it('habilitación exige el mismo perfil de emisor que producción', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const readiness = async () =>
      (await caller.fiscalSettings.getByCountry({ countryCode: 'CO' })).validation;
    const saved = await caller.fiscalSettings.updateCo({
      enabled: true,
      environment: 'habilitacion',
      nit: '900123456-8',
      softwareId: 'sw-1',
      softwarePin: '12301',
      organizationType: '1',
      taxLevelCode: 'O-47',
      taxRegimeCode: '48',
    });
    expect(saved.validation.issues.map(i => i.code)).toEqual(['MISSING_ISSUER_ADDRESS']);
    expect(await readiness()).toEqual(saved.validation);

    await caller.fiscalSettings.updateCo({
      municipalityCode: '11001',
      municipalityName: 'Bogotá, D.C.',
      departmentCode: '11',
      departmentName: 'Bogotá',
      addressLine: 'Carrera 7 # 71-21',
    });
    expect(await readiness()).toEqual({ ok: true, issues: [] });
  });

  it('NIT inválido → tira FISCAL_NIT_INVALID', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    let caught: unknown;
    try {
      await caller.fiscalSettings.updateCo({ nit: 'NOPE' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    const cause = (caught as TRPCError).cause;
    expect(cause).toBeInstanceOf(ServerErrorWithCode);
    expect((cause as ServerErrorWithCode).errorCode).toBe('FISCAL_NIT_INVALID');
  });

  // A-33 — a NIT with valid FORMAT but a wrong verification digit used to
  // save and only blow up at emission. Now it is rejected, and the message
  // carries the correct DV so the admin can fix it without a lookup.
  it('DV incorrecto → tira FISCAL_NIT_INVALID con el DV correcto en el mensaje', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    let caught: unknown;
    try {
      // 900123456 has DV 8; -7 is a valid-shaped but wrong NIT.
      await caller.fiscalSettings.updateCo({ nit: '900123456-7' });
    } catch (err) {
      caught = err;
    }
    expect(caught).toBeInstanceOf(TRPCError);
    const cause = (caught as TRPCError).cause as ServerErrorWithCode;
    expect(cause.errorCode).toBe('FISCAL_NIT_INVALID');
    expect(cause.message).toContain('8'); // the correct DV, surfaced to the admin
  });

  it('ignora la numeración que mande un cliente viejo y limpia la guardada', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const db = getDatabase();
    const current = await db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantA))
      .get();
    const base = (current?.settings ?? {}) as Record<string, unknown>;
    await db
      .update(tenants)
      .set({
        settings: {
          ...base,
          fiscal: { co: { nit: '900123456-8', dianResolutionNumber: '1876', rangeFrom: 1 } },
        },
      })
      .where(eq(tenants.id, tenantA));

    const result = await caller.fiscalSettings.updateCo({
      softwareId: 'sw-1',
      rangeFrom: 9000,
      rangeTo: 10,
    } as never);
    expect(result.settings).not.toHaveProperty('rangeFrom');

    const row = await db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, tenantA))
      .get();
    const co = ((row?.settings ?? {}) as { fiscal: { co: Record<string, unknown> } }).fiscal.co;
    expect(co).not.toHaveProperty('dianResolutionNumber');
    expect(co).not.toHaveProperty('rangeFrom');
    expect(co).not.toHaveProperty('rangeTo');
    expect(co).toMatchObject({ nit: '900123456-8', softwareId: 'sw-1' });
  });

  it('guarda responsabilidades normalizadas y rechaza un municipio de otro departamento', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    const saved = await caller.fiscalSettings.updateCo({ taxLevelCode: 'O-13; O-15;O-13' });
    expect(saved.settings.taxLevelCode).toBe('O-13;O-15');
    await expect(
      caller.fiscalSettings.updateCo({ municipalityCode: '05001', departmentCode: '11' })
    ).rejects.toMatchObject({ cause: { errorCode: 'FISCAL_DANE_CODE_MISMATCH' } });
  });

  it('no toca otras ramas fiscales (preserva fiscal.mx)', async () => {
    const caller = appRouter.createCaller(
      createCtx({ tenantId: tenantA, userId: adminA, role: 'admin' })
    );
    await caller.fiscalSettings.updateMx({
      rfc: 'XEXX010101000',
      regimenFiscalCode: '601',
    });
    await caller.fiscalSettings.updateCo({
      enabled: true,
      nit: '900123456-8',
    });
    const mx = await caller.fiscalSettings.getByCountry({ countryCode: 'MX' });
    expect(mx.settings).toMatchObject({
      rfc: 'XEXX010101000',
      regimenFiscalCode: '601',
    });
  });
});
