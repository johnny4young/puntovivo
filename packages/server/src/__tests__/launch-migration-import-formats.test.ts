import { detectProductImportProfileDetailed } from '@puntovivo/shared/product-import';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { getDatabase, type DatabaseInstance } from '../db/index.js';
import { productImportFormats, sites, tenants, users } from '../db/schema.js';
import { createServer, type PuntovivoServer } from '../index.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';

let server: PuntovivoServer;
let db: DatabaseInstance;
let tenantAId: string;
let userAId: string;
let siteAId: string;
let tenantBId: string;
let userBId: string;

function createCaller(
  opts: {
    tenantId?: string;
    userId?: string;
    siteId?: string | null;
    role?: NonNullable<Context['user']>['role'];
  } = {}
) {
  const activeTenantId = opts.tenantId ?? tenantAId;
  const activeUserId = opts.userId ?? userAId;
  const activeSiteId = opts.siteId === undefined ? siteAId : opts.siteId;
  const role = opts.role ?? 'admin';
  const ctx: Context = {
    req: {
      server: server.app,
      headers: {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: {
      id: activeUserId,
      email: `${role}@localhost`,
      role,
      tenantId: activeTenantId,
    },
    tenantId: activeTenantId,
    siteId: activeSiteId,
  };
  return appRouter.createCaller(ctx);
}

async function expectErrorCode(promise: Promise<unknown>, trpcCode: string, errorCode?: string) {
  try {
    await promise;
    expect.unreachable(`Se esperaba error ${trpcCode}${errorCode ? ` (${errorCode})` : ''}`);
  } catch (error) {
    const err = error as { code?: string; cause?: { errorCode?: string } };
    expect(err.code).toBe(trpcCode);
    if (errorCode) {
      expect(err.cause?.errorCode).toBe(errorCode);
    }
  }
}

describe('formatos guardados de importación de productos', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    db = getDatabase();

    const admin = await db
      .select({ id: users.id, tenantId: users.tenantId })
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!admin) throw new Error('Expected seeded admin');
    tenantAId = admin.tenantId;
    userAId = admin.id;
    const siteA = await db
      .select({ id: sites.id })
      .from(sites)
      .where(eq(sites.tenantId, tenantAId))
      .get();
    if (!siteA) throw new Error('Expected seeded site');
    siteAId = siteA.id;

    tenantBId = nanoid();
    userBId = nanoid();
    await db.insert(tenants).values({
      id: tenantBId,
      name: 'Tienda B',
      slug: `tienda-b-${nanoid(6)}`,
    });
    await db.insert(users).values({
      id: userBId,
      tenantId: tenantBId,
      email: `admin-b-${nanoid(6)}@localhost`,
      passwordHash: 'hash',
      name: 'Admin B',
      role: 'admin',
      isActive: true,
    });
  });

  afterAll(async () => {
    await server.close();
  });

  beforeEach(async () => {
    await db.delete(productImportFormats);
  });

  it('crea, lista ordenado, actualiza con versión y elimina un formato incluyendo columna simbólica #', async () => {
    const caller = createCaller();

    const createdZ = await caller.launchMigration.createProductImportFormat({
      name: '  Zeta Proveedor  ',
      headers: ['#', 'Artículo', 'Ref interna', 'Precio público', 'Precio mayorista'],
      mapping: {
        name: 'Artículo',
        sku: 'Ref interna',
        price: 'Precio público',
        price2: 'Precio mayorista',
      },
      decimalFormat: 'comma',
    });
    expect(createdZ.format.name).toBe('Zeta Proveedor');
    expect(createdZ.format.version).toBe(0);
    expect(createdZ.format.decimalFormat).toBe('comma');
    expect(createdZ.format.signature).toEqual([
      '#',
      'Artículo',
      'Ref interna',
      'Precio público',
      'Precio mayorista',
    ]);
    expect(createdZ.signatureConflicts).toEqual([]);

    const createdA = await caller.launchMigration.createProductImportFormat({
      name: 'Alfa Mayorista',
      headers: ['Producto', 'Código interno', 'Costo'],
      mapping: { name: 'Producto', sku: 'Código interno', cost: 'Costo' },
      decimalFormat: 'dot',
    });

    const listed = await caller.launchMigration.listProductImportFormats();
    expect(listed.items.map(item => item.name)).toEqual(['Alfa Mayorista', 'Zeta Proveedor']);

    const renamed = await caller.launchMigration.updateProductImportFormat({
      id: createdZ.format.id,
      version: createdZ.format.version,
      name: 'Beta Centro',
    });
    expect(renamed.format.name).toBe('Beta Centro');
    expect(renamed.format.version).toBe(1);
    expect(renamed.format.decimalFormat).toBe('comma');

    const updatedMapping = await caller.launchMigration.updateProductImportFormat({
      id: createdZ.format.id,
      version: renamed.format.version,
      headers: ['Artículo', 'Ref interna', 'Precio público', 'Costo'],
      mapping: {
        name: 'Artículo',
        sku: 'Ref interna',
        price: 'Precio público',
        cost: 'Costo',
      },
      decimalFormat: 'auto',
    });
    expect(updatedMapping.format.version).toBe(2);
    expect(updatedMapping.format.signature).toEqual([
      'Artículo',
      'Ref interna',
      'Precio público',
      'Costo',
    ]);
    expect(updatedMapping.format.decimalFormat).toBe('auto');

    const deleted = await caller.launchMigration.deleteProductImportFormat({
      id: createdA.format.id,
    });
    expect(deleted).toEqual({ deleted: true, id: createdA.format.id });

    await expectErrorCode(
      caller.launchMigration.deleteProductImportFormat({ id: createdA.format.id }),
      'NOT_FOUND',
      'PRODUCT_IMPORT_FORMAT_NOT_FOUND'
    );
  });

  it('rechaza actualizaciones con versión obsoleta mediante STALE_VERSION', async () => {
    const caller = createCaller();
    const { format } = await caller.launchMigration.createProductImportFormat({
      name: 'Sucursal 1',
      headers: ['Artículo', 'Ref'],
      mapping: { name: 'Artículo', sku: 'Ref' },
    });

    await caller.launchMigration.updateProductImportFormat({
      id: format.id,
      version: 0,
      name: 'Sucursal 1 editada',
    });

    await expectErrorCode(
      caller.launchMigration.updateProductImportFormat({
        id: format.id,
        version: 0,
        name: 'Sobrescritura obsoleta',
      }),
      'CONFLICT',
      'STALE_VERSION'
    );
  });

  it('bloquea a cajeros y gerentes en los cuatro procedimientos', async () => {
    const admin = createCaller({ role: 'admin' });
    const { format } = await admin.launchMigration.createProductImportFormat({
      name: 'Solo admin',
      headers: ['Artículo', 'Ref'],
      mapping: { name: 'Artículo', sku: 'Ref' },
    });

    for (const role of ['cashier', 'manager'] as const) {
      const caller = createCaller({ role });
      await expectErrorCode(caller.launchMigration.listProductImportFormats(), 'FORBIDDEN');
      await expectErrorCode(
        caller.launchMigration.createProductImportFormat({
          name: 'Intento',
          headers: ['Artículo', 'Ref'],
          mapping: { name: 'Artículo', sku: 'Ref' },
        }),
        'FORBIDDEN'
      );
      await expectErrorCode(
        caller.launchMigration.updateProductImportFormat({
          id: format.id,
          version: 0,
          name: 'Cambio',
        }),
        'FORBIDDEN'
      );
      await expectErrorCode(
        caller.launchMigration.deleteProductImportFormat({ id: format.id }),
        'FORBIDDEN'
      );
    }
  });

  it('aísla los formatos por negocio y permite nombres iguales en negocios distintos', async () => {
    const callerA = createCaller({ tenantId: tenantAId, userId: userAId, siteId: siteAId });
    const callerB = createCaller({ tenantId: tenantBId, userId: userBId, siteId: null });

    const createdA = await callerA.launchMigration.createProductImportFormat({
      name: 'Mónica centro',
      headers: ['Artículo', 'Ref'],
      mapping: { name: 'Artículo', sku: 'Ref' },
    });

    expect((await callerB.launchMigration.listProductImportFormats()).items).toEqual([]);

    await expectErrorCode(
      callerB.launchMigration.updateProductImportFormat({
        id: createdA.format.id,
        version: 0,
        name: 'Secuestro',
      }),
      'NOT_FOUND',
      'PRODUCT_IMPORT_FORMAT_NOT_FOUND'
    );
    await expectErrorCode(
      callerB.launchMigration.deleteProductImportFormat({ id: createdA.format.id }),
      'NOT_FOUND',
      'PRODUCT_IMPORT_FORMAT_NOT_FOUND'
    );

    const createdB = await callerB.launchMigration.createProductImportFormat({
      name: 'Mónica centro',
      headers: ['Artículo', 'Ref'],
      mapping: { name: 'Artículo', sku: 'Ref' },
    });
    expect(createdB.format.id).not.toBe(createdA.format.id);
  });

  it('rechaza nombres duplicados normalizados (NFC/espacios/mayúsculas) y aplica el tope de 100 formatos', async () => {
    const caller = createCaller();

    await caller.launchMigration.createProductImportFormat({
      name: 'Mónica centro',
      headers: ['Artículo', 'Ref'],
      mapping: { name: 'Artículo', sku: 'Ref' },
    });

    await expectErrorCode(
      caller.launchMigration.createProductImportFormat({
        name: '  Mo\u0301nica   CENTRO ',
        headers: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Ref' },
      }),
      'CONFLICT',
      'PRODUCT_IMPORT_FORMAT_NAME_DUPLICATE'
    );

    // Seed remaining 99 rows to hit 100 cap
    const bulkRows = Array.from({ length: 99 }, (_, index) => ({
      id: nanoid(),
      tenantId: tenantAId,
      name: `Formato ${index + 2}`,
      normalizedName: `formato ${index + 2}`,
      mapping: { name: 'Artículo', sku: 'Ref' },
      signature: ['Artículo', 'Ref'],
      decimalFormat: 'auto' as const,
      version: 0,
      createdBy: userAId,
    }));
    await db.insert(productImportFormats).values(bulkRows);

    await expectErrorCode(
      caller.launchMigration.createProductImportFormat({
        name: 'Formato 101',
        headers: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Ref' },
      }),
      'BAD_REQUEST',
      'PRODUCT_IMPORT_FORMAT_LIMIT_REACHED'
    );
  });

  it('rechaza entradas inválidas de Zod en creación y actualización', async () => {
    const caller = createCaller();

    // Missing sku
    await expectErrorCode(
      caller.launchMigration.createProductImportFormat({
        name: 'Sin SKU',
        headers: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo' } as unknown as { name: string; sku: string },
      }),
      'BAD_REQUEST'
    );

    // Mapped header absent from headers
    await expectErrorCode(
      caller.launchMigration.createProductImportFormat({
        name: 'Columna inexistente',
        headers: ['Artículo', 'Ref'],
        mapping: { name: 'Artículo', sku: 'Otra columna' },
      }),
      'BAD_REQUEST'
    );

    // Duplicate folded headers
    await expectErrorCode(
      caller.launchMigration.createProductImportFormat({
        name: 'Encabezados repetidos',
        headers: ['Código', 'codigo'],
        mapping: { name: 'Código', sku: 'codigo' },
      }),
      'BAD_REQUEST'
    );

    // Punctuation-only mapped header
    await expectErrorCode(
      caller.launchMigration.createProductImportFormat({
        name: 'Mapeado solo símbolos',
        headers: ['Artículo', '###'],
        mapping: { name: 'Artículo', sku: '###' },
      }),
      'BAD_REQUEST'
    );

    const { format } = await caller.launchMigration.createProductImportFormat({
      name: 'Válido',
      headers: ['Artículo', 'Ref'],
      mapping: { name: 'Artículo', sku: 'Ref' },
    });

    // headers without mapping on update
    await expectErrorCode(
      caller.launchMigration.updateProductImportFormat({
        id: format.id,
        version: 0,
        headers: ['Artículo', 'Ref', 'Extra'],
      }),
      'BAD_REQUEST'
    );

    // mapping without headers on update
    await expectErrorCode(
      caller.launchMigration.updateProductImportFormat({
        id: format.id,
        version: 0,
        mapping: { name: 'Artículo', sku: 'Ref' },
      }),
      'BAD_REQUEST'
    );
  });

  it('reporta conflictos de huella al guardar y falla en cerrado al detectar colisiones', async () => {
    const caller = createCaller();
    const monicaHeaders = [
      'Código',
      'Nombre del producto',
      'Costo',
      'Precio 1',
      'Precio 2',
      'Precio 3',
    ];

    const monicaSaved = await caller.launchMigration.createProductImportFormat({
      name: 'Mi Mónica',
      headers: monicaHeaders,
      mapping: { name: 'Nombre del producto', sku: 'Código', price: 'Precio 1' },
    });
    expect(monicaSaved.signatureConflicts).toEqual([
      { kind: 'builtin', id: 'monica-inventory-es-v1' },
    ]);

    const first = await caller.launchMigration.createProductImportFormat({
      name: 'Base tienda',
      headers: ['Artículo', 'Ref interna'],
      mapping: { name: 'Artículo', sku: 'Ref interna' },
    });
    const overlapping = await caller.launchMigration.createProductImportFormat({
      name: 'Extendido tienda',
      headers: ['Artículo', 'Ref interna', 'Precio mayorista'],
      mapping: { name: 'Artículo', sku: 'Ref interna', price2: 'Precio mayorista' },
    });
    expect(overlapping.signatureConflicts).toEqual([
      { kind: 'saved', id: first.format.id, name: 'Base tienda' },
    ]);

    const listed = await caller.launchMigration.listProductImportFormats();
    expect(detectProductImportProfileDetailed(monicaHeaders, listed.items)).toMatchObject({
      selection: 'generic',
      status: 'ambiguous',
    });
    expect(
      detectProductImportProfileDetailed(
        ['Artículo', 'Ref interna', 'Precio mayorista'],
        listed.items
      )
    ).toMatchObject({
      selection: 'generic',
      status: 'ambiguous',
    });
  });

  it('impide superar el tope de 100 formatos en creaciones concurrentes dentro de la transacción', async () => {
    const caller = createCaller();

    const bulkRows = Array.from({ length: 99 }, (_, index) => ({
      id: nanoid(),
      tenantId: tenantAId,
      name: `Formato base ${index + 1}`,
      normalizedName: `formato base ${index + 1}`,
      mapping: { name: 'Artículo', sku: 'Ref' },
      signature: ['Artículo', 'Ref'],
      decimalFormat: 'auto' as const,
      version: 0,
      createdBy: userAId,
    }));
    await db.insert(productImportFormats).values(bulkRows);

    const results = await Promise.allSettled([
      caller.launchMigration.createProductImportFormat({
        name: 'Concurrente A',
        headers: ['Artículo', 'Ref', 'Precio A'],
        mapping: { name: 'Artículo', sku: 'Ref', price: 'Precio A' },
      }),
      caller.launchMigration.createProductImportFormat({
        name: 'Concurrente B',
        headers: ['Artículo', 'Ref', 'Precio B'],
        mapping: { name: 'Artículo', sku: 'Ref', price: 'Precio B' },
      }),
    ]);

    const fulfilled = results.filter(result => result.status === 'fulfilled');
    const rejected = results.filter(
      (result): result is PromiseRejectedResult => result.status === 'rejected'
    );

    expect(fulfilled).toHaveLength(1);
    expect(rejected).toHaveLength(1);
    const err = rejected[0]!.reason as { code?: string; cause?: { errorCode?: string } };
    expect(err.code).toBe('BAD_REQUEST');
    expect(err.cause?.errorCode).toBe('PRODUCT_IMPORT_FORMAT_LIMIT_REACHED');

    const rows = await db
      .select({ id: productImportFormats.id })
      .from(productImportFormats)
      .where(eq(productImportFormats.tenantId, tenantAId))
      .all();
    expect(rows).toHaveLength(100);
  });
});
