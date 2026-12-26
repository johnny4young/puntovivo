import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { and, eq } from 'drizzle-orm';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { tenantLocaleSettings, units, users } from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { previewLaunchProductImport } from '../application/launch-migration/products.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;

function createTestContext(): Context {
  const db = getDatabase();
  const mockReq = {
    server: server.app,
    headers: {},
    user: {
      userId,
      email: 'admin@localhost',
      role: 'admin',
      tenantId,
    },
    jwtVerify: async () => {},
  } as unknown as Context['req'];

  const mockRes = {} as unknown as Context['res'];

  return {
    req: mockReq,
    res: mockRes,
    db,
    user: {
      id: userId,
      email: 'admin@localhost',
      role: 'admin',
      tenantId,
    },
    tenantId,
    siteId: null,
  };
}

describe('Units tRPC Router', () => {
  beforeAll(async () => {
    server = await createServer({
      dbPath: ':memory:',
      verbose: false,
    });

    const db = getDatabase();
    const seededUser = await db
      .select()
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!seededUser) {
      throw new Error('Expected seeded admin user');
    }

    tenantId = seededUser.tenantId;
    userId = seededUser.id;
  });

  afterAll(async () => {
    await server.close();
  });

  it('creates, lists, updates, searches, and deletes units', async () => {
    const caller = appRouter.createCaller(createTestContext());

    const created = await caller.units.create({
      name: 'Pack',
      abbreviation: 'PK',
      isActive: true,
    });

    expect(created.name).toBe('Pack');
    expect(created.abbreviation).toBe('PK');

    const listed = await caller.units.list({ page: 1, perPage: 50 });
    expect(listed.items.some(unit => unit.id === created.id)).toBe(true);

    const updated = await caller.units.update({
      id: created.id,
      name: 'Package',
      abbreviation: 'PKG',
    });
    expect(updated.name).toBe('Package');
    expect(updated.abbreviation).toBe('PKG');

    const searched = await caller.units.search({ q: 'Package', limit: 10 });
    expect(searched.items.map(unit => unit.id)).toContain(created.id);

    const removed = await caller.units.delete({ id: created.id });
    expect(removed.success).toBe(true);

    const afterDelete = await caller.units.list({ page: 1, perPage: 50 });
    expect(afterDelete.items.some(unit => unit.id === created.id)).toBe(false);
  });

  it('backfills dimension + standard code + reference factor from the catalog on create', async () => {
    const caller = appRouter.createCaller(createTestContext());

    // Plain create, no dimension fields supplied → catalog fills them in.
    // ('ML' is not in the dev seed, so it does not collide with the unique
    // (tenant, abbreviation) index.)
    const ml = await caller.units.create({ name: 'Mililitro', abbreviation: 'ML', isActive: true });
    expect(ml.dimension).toBe('volume');
    expect(ml.standardCode).toBe('MLT');
    expect(ml.referenceFactor).toBe(1);

    // An unknown abbreviation stays null on every enrichment field.
    const custom = await caller.units.create({
      name: 'Widget',
      abbreviation: 'WDG',
      isActive: true,
    });
    expect(custom.dimension).toBeNull();
    expect(custom.standardCode).toBeNull();
    expect(custom.referenceFactor).toBeNull();
  });

  it('honours explicit dimension fields over the catalog and updates them', async () => {
    const caller = appRouter.createCaller(createTestContext());

    const created = await caller.units.create({
      name: 'Media libra',
      abbreviation: 'MLB',
      dimension: 'mass',
      standardCode: 'GRM',
      referenceFactor: 226.796,
      isActive: true,
    });
    expect(created.dimension).toBe('mass');
    expect(created.standardCode).toBe('GRM');
    expect(created.referenceFactor).toBeCloseTo(226.796, 3);

    const updated = await caller.units.update({
      id: created.id,
      standardCode: 'KGM',
      referenceFactor: 500,
    });
    expect(updated.standardCode).toBe('KGM');
    expect(updated.referenceFactor).toBe(500);

    // Nulling a field is allowed (operator clears a wrong mapping).
    const cleared = await caller.units.update({ id: created.id, dimension: null });
    expect(cleared.dimension).toBeNull();
  });

  it('maps duplicate abbreviations to a safe conflict on create and update', async () => {
    const caller = appRouter.createCaller(createTestContext());

    await expect(
      caller.units.create({ name: 'Duplicate gram', abbreviation: 'GR', isActive: true })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      message: 'A unit with this abbreviation already exists',
      cause: {
        errorCode: 'UNIT_ABBREVIATION_CONFLICT',
        details: { abbreviation: 'GR' },
      },
    });

    const first = await caller.units.create({
      name: 'First custom unit',
      abbreviation: 'UCF',
      isActive: true,
    });
    const second = await caller.units.create({
      name: 'Second custom unit',
      abbreviation: 'UCS',
      isActive: true,
    });

    await expect(
      caller.units.update({ id: second.id, abbreviation: first.abbreviation })
    ).rejects.toMatchObject({
      code: 'CONFLICT',
      cause: {
        errorCode: 'UNIT_ABBREVIATION_CONFLICT',
        details: { abbreviation: 'UCF' },
      },
    });
  });

  it('asigna 500 g sin código LBR al crear LIBRA en Colombia y en respaldo COP, y 453.59237 g en MX/CL/US explícito', async () => {
    const db = getDatabase();
    const caller = appRouter.createCaller(createTestContext());
    const now = new Date().toISOString();

    // Respaldo COP sin fila en tenant_locale_settings
    await db.delete(tenantLocaleSettings).where(eq(tenantLocaleSettings.tenantId, tenantId));
    const fallbackLibra = await caller.units.create({
      name: 'Libra respaldo',
      abbreviation: 'LIBRA',
      isActive: true,
    });
    expect(fallbackLibra.dimension).toBe('mass');
    expect(fallbackLibra.standardCode).toBeNull();
    expect(fallbackLibra.referenceFactor).toBe(500);
    await caller.units.delete({ id: fallbackLibra.id });

    // Colombia explícito
    db.insert(tenantLocaleSettings)
      .values({
        tenantId,
        countryCode: 'CO',
        currencyOverride: 'COP',
        updatedAt: now,
      })
      .run();
    const coLibra = await caller.units.create({
      name: 'Libra CO',
      abbreviation: 'LIBRA',
      isActive: true,
    });
    expect(coLibra.standardCode).toBeNull();
    expect(coLibra.referenceFactor).toBe(500);
    await caller.units.delete({ id: coLibra.id });

    const coEnglish = await caller.units.create({
      name: 'Libra inglesa',
      abbreviation: 'LBI',
      isActive: true,
    });
    expect(coEnglish.standardCode).toBe('LBR');
    expect(coEnglish.referenceFactor).toBe(453.59237);
    await caller.units.delete({ id: coEnglish.id });

    // México, Chile y US+COP explícitos conservan 453.59237 g + LBR
    for (const [countryCode, currencyOverride] of [
      ['MX', 'MXN'],
      ['CL', 'CLP'],
      ['US', 'COP'],
    ] as const) {
      db.update(tenantLocaleSettings)
        .set({ countryCode, currencyOverride, updatedAt: now })
        .where(eq(tenantLocaleSettings.tenantId, tenantId))
        .run();
      const intlLibra = await caller.units.create({
        name: `Libra ${countryCode}`,
        abbreviation: 'LIBRA',
        isActive: true,
      });
      expect(intlLibra.standardCode).toBe('LBR');
      expect(intlLibra.referenceFactor).toBe(453.59237);
      await caller.units.delete({ id: intlLibra.id });
    }

    // Factor explícito de 500 g en MX no estampa código LBR
    db.update(tenantLocaleSettings)
      .set({ countryCode: 'MX', currencyOverride: 'MXN', updatedAt: now })
      .where(eq(tenantLocaleSettings.tenantId, tenantId))
      .run();
    const mxMetricLibra = await caller.units.create({
      name: 'Libra métrica MX',
      abbreviation: 'LIBRA',
      referenceFactor: 500,
      isActive: true,
    });
    expect(mxMetricLibra.standardCode).toBeNull();
    expect(mxMetricLibra.referenceFactor).toBe(500);
    await caller.units.delete({ id: mxMetricLibra.id });
    await db.delete(tenantLocaleSettings).where(eq(tenantLocaleSettings.tenantId, tenantId));
  });

  it('limpia el código LBR obsoleto al actualizar referenceFactor a 500 g desde un formulario', async () => {
    const caller = appRouter.createCaller(createTestContext());
    const legacy = await caller.units.create({
      name: 'Libra previa',
      abbreviation: 'LBP',
      dimension: 'mass',
      standardCode: 'LBR',
      referenceFactor: 453.59237,
      isActive: true,
    });

    // El formulario envía el standardCode previo junto al nuevo factor 500
    const updated = await caller.units.update({
      id: legacy.id,
      referenceFactor: 500,
      standardCode: 'LBR',
    });
    expect(updated.referenceFactor).toBe(500);
    expect(updated.standardCode).toBeNull();
    await caller.units.delete({ id: legacy.id });
  });

  it('limpia cualquier código estándar del catálogo (como KGM) cuando referenceFactor diverge y rechaza factores fuera de rango', async () => {
    const caller = appRouter.createCaller(createTestContext());

    // Crear con abreviatura de catálogo KILO pero factor 500 g no estampa KGM
    const halfKilo = await caller.units.create({
      name: 'Medio kilo',
      abbreviation: 'KILO',
      referenceFactor: 500,
      isActive: true,
    });
    expect(halfKilo.standardCode).toBeNull();
    expect(halfKilo.referenceFactor).toBe(500);
    await caller.units.delete({ id: halfKilo.id });

    // Actualizar una unidad KGM existente a 500 g limpia el standardCode KGM
    const customKg = await caller.units.create({
      name: 'Kilo prueba',
      abbreviation: 'KGP',
      dimension: 'mass',
      standardCode: 'KGM',
      referenceFactor: 1000,
      isActive: true,
    });
    const divergedKg = await caller.units.update({
      id: customKg.id,
      referenceFactor: 500,
      standardCode: 'KGM',
    });
    expect(divergedKg.standardCode).toBeNull();
    expect(divergedKg.referenceFactor).toBe(500);

    // Rechaza factores fuera del rango seguro [1e-6, 1e9]
    await expect(
      caller.units.create({
        name: 'Micro inválida',
        abbreviation: 'MICX',
        referenceFactor: 1e-9,
        isActive: true,
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    await expect(
      caller.units.update({
        id: customKg.id,
        referenceFactor: 1e12,
      })
    ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

    await caller.units.delete({ id: customKg.id });
  });

  it('requiere una unidad LB tras renombrar la libra heredada a LBI al importar productos con libra', async () => {
    const db = getDatabase();
    const caller = appRouter.createCaller(createTestContext());
    const seededLb = db
      .select()
      .from(units)
      .where(and(eq(units.tenantId, tenantId), eq(units.abbreviation, 'LB')))
      .get();
    expect(seededLb).toBeDefined();

    await caller.units.update({
      id: seededLb!.id,
      name: 'Libra inglesa',
      abbreviation: 'LBI',
      dimension: 'mass',
      referenceFactor: 453.59237,
      standardCode: 'LBR',
    });

    try {
      const missingPreview = await previewLaunchProductImport(
        { db, tenantId, siteId: null, user: { id: userId, role: 'admin' } },
        {
          dataMode: 'real',
          sourceName: 'test.csv',
          decimalFormat: 'auto',
          rows: [
            {
              rowNumber: 2,
              values: {
                sku: 'CARNE-LB-IMP-1',
                name: 'Carne molida',
                unit: 'libra',
                price: '15000',
                cost: '10000',
              },
            },
          ],
        }
      );
      expect(missingPreview.rows[0]?.issues.some(issue => issue.code === 'unit_not_found')).toBe(
        true
      );

      const newLb = await caller.units.create({
        name: 'Libra',
        abbreviation: 'LB',
        isActive: true,
      });
      const resolvedPreview = await previewLaunchProductImport(
        { db, tenantId, siteId: null, user: { id: userId, role: 'admin' } },
        {
          dataMode: 'real',
          sourceName: 'test.csv',
          decimalFormat: 'auto',
          rows: [
            {
              rowNumber: 2,
              values: {
                sku: 'CARNE-LB-IMP-1',
                name: 'Carne molida',
                unit: 'libra',
                price: '15000',
                cost: '10000',
              },
            },
          ],
        }
      );
      expect(resolvedPreview.rows[0]?.issues).toEqual([]);
      expect(resolvedPreview.rows[0]?.normalized?.unitId).toBe(newLb.id);
      await caller.units.delete({ id: newLb.id });
    } finally {
      await caller.units.update({
        id: seededLb!.id,
        name: seededLb!.name,
        abbreviation: seededLb!.abbreviation,
        dimension: seededLb!.dimension,
        referenceFactor: seededLb!.referenceFactor,
        standardCode: seededLb!.standardCode,
      });
    }
  });
});
