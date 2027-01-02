import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { pharmacyInvimaCatalog, tenants } from '../db/schema.js';
import { findInactiveInvimaRegistrationProductIds } from '../application/pharmacy/invima-catalog.js';
import { normalizeSanitaryRegistration } from '../services/pharmacy/product-profile.js';

describe('findInactiveInvimaRegistrationProductIds en catálogos grandes', () => {
  let server: PuntovivoServer;
  const tenantId = nanoid();

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const now = new Date().toISOString();
    db.insert(tenants)
      .values({
        id: tenantId,
        name: 'Farmacia Grande',
        slug: `farmacia-${tenantId.slice(0, 6)}`,
        createdAt: now,
        updatedAt: now,
      })
      .run();

    db.insert(pharmacyInvimaCatalog)
      .values([
        {
          id: nanoid(),
          tenantId,
          cumCode: '100001-1',
          cumNormalized: '100001-1',
          productName: 'Producto Vencido CUM',
          activeIngredient: 'Ibuprofeno',
          sanitaryRegistration: 'INVIMA 2020M-0001',
          sanitaryRegistrationNormalized: normalizeSanitaryRegistration('INVIMA 2020M-0001'),
          registrationStatus: 'vencido',
          classification: 'otc',
          importedAt: now,
          updatedAt: now,
        },
        {
          id: nanoid(),
          tenantId,
          cumCode: '100650-1',
          cumNormalized: '100650-1',
          productName: 'Producto Cancelado Registro',
          activeIngredient: 'Acetaminofen',
          sanitaryRegistration: 'INVIMA 2019M-0650',
          sanitaryRegistrationNormalized: normalizeSanitaryRegistration('INVIMA 2019M-0650'),
          registrationStatus: 'cancelado',
          classification: 'otc',
          importedAt: now,
          updatedAt: now,
        },
      ])
      .run();
  });

  afterAll(async () => {
    await server.close();
  });

  it('divide consultas inArray por bloques cuando supera 500 perfiles', () => {
    const db = getDatabase();
    const profiles = Array.from({ length: 650 }, (_, index) => {
      if (index === 0) {
        return { productId: 'prod-inactive-cum', cumCode: '100001-1', sanitaryRegistration: null };
      }
      if (index === 649) {
        return {
          productId: 'prod-inactive-reg',
          cumCode: null,
          sanitaryRegistration: 'INVIMA 2019M-0650',
        };
      }
      return {
        productId: `prod-${index}`,
        cumCode: index % 2 === 0 ? `900${index}-1` : null,
        sanitaryRegistration: index % 2 === 1 ? `INVIMA 2026M-${index}` : null,
      };
    });

    const inactive = findInactiveInvimaRegistrationProductIds(db, tenantId, profiles);
    expect([...inactive].sort()).toEqual(['prod-inactive-cum', 'prod-inactive-reg']);
  });
});
