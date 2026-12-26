import { afterEach, describe, expect, it } from 'vitest';

import { closeDatabase, initDatabase } from '../db/index.js';
import { seedDevData, DEV_TENANT_SLUG } from '../db/seed-dev.js';
import { resetTenantBySlug } from '../db/tenant-reset.js';

describe('resetTenantBySlug', () => {
  afterEach(() => {
    closeDatabase();
  });

  it('removes current and future tenant tables in FK-safe order', async () => {
    const db = await initDatabase({ dbPath: ':memory:' });
    const seeded = await seedDevData(db, { preset: 'default' });
    const sqlite = (db as unknown as { $client: import('better-sqlite3').Database }).$client;
    const user = sqlite
      .prepare('SELECT id FROM users WHERE tenant_id = ? LIMIT 1')
      .get(seeded.tenantId) as { id: string };

    sqlite
      .prepare(
        `INSERT INTO auth_refresh_families
          (id, tenant_id, user_id, current_jti, issued_at, last_rotated_at, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)`
      )
      .run(
        'reset-family',
        seeded.tenantId,
        user.id,
        'reset-jti',
        '2026-07-14T00:00:00.000Z',
        '2026-07-14T00:00:00.000Z',
        '2026-07-21T00:00:00.000Z'
      );
    sqlite.exec(`
      CREATE TABLE future_tenant_rows (
        id TEXT PRIMARY KEY,
        tenant_id TEXT NOT NULL REFERENCES tenants(id),
        user_id TEXT NOT NULL REFERENCES users(id)
      );
    `);
    sqlite
      .prepare('INSERT INTO future_tenant_rows (id, tenant_id, user_id) VALUES (?, ?, ?)')
      .run('future-row', seeded.tenantId, user.id);
    sqlite
      .prepare(
        `INSERT INTO products (id, tenant_id, name, sku, catalog_type, is_active)
         VALUES (?, ?, ?, ?, 'variant_parent', 0)`
      )
      .run('reset-matrix-parent', seeded.tenantId, 'Reset matrix parent', 'RESET-MATRIX-PARENT');
    sqlite
      .prepare(
        `INSERT INTO products
          (id, tenant_id, name, sku, catalog_type, variant_parent_id, variant_signature)
         VALUES (?, ?, ?, ?, 'variant', ?, ?)`
      )
      .run(
        'reset-matrix-child',
        seeded.tenantId,
        'Reset matrix child',
        'RESET-MATRIX-CHILD',
        'reset-matrix-parent',
        '{"Size":"S"}'
      );
    const serializedSaleLine = sqlite
      .prepare(
        `SELECT si.id AS sale_item_id, si.product_id, cs.site_id
         FROM sale_items si
         JOIN sales s ON s.id = si.sale_id
         JOIN cash_sessions cs ON cs.id = s.cash_session_id
         WHERE s.tenant_id = ?
         LIMIT 1`
      )
      .get(seeded.tenantId) as
      { sale_item_id: string; product_id: string; site_id: string } | undefined;
    expect(serializedSaleLine).toBeDefined();
    const seededPurchaseLine = sqlite
      .prepare(
        `SELECT pi.id AS purchase_item_id, pi.product_id, p.site_id
         FROM purchase_items pi
         JOIN purchases p ON p.id = pi.purchase_id
         WHERE p.tenant_id = ?
         LIMIT 1`
      )
      .get(seeded.tenantId) as
      { purchase_item_id: string; product_id: string; site_id: string } | undefined;
    let purchaseLine = seededPurchaseLine;
    if (!purchaseLine) {
      const unitRow = sqlite
        .prepare('SELECT id FROM units WHERE tenant_id = ? LIMIT 1')
        .get(seeded.tenantId) as { id: string };
      sqlite
        .prepare(
          `INSERT INTO providers (id, tenant_id, name, created_at, updated_at)
           VALUES (?, ?, 'Reset Provider', '2026-07-14T00:00:00.000Z', '2026-07-14T00:00:00.000Z')`
        )
        .run('reset-provider', seeded.tenantId);
      sqlite
        .prepare(
          `INSERT INTO purchases
            (id, tenant_id, site_id, purchase_number, provider_id, status, subtotal, total, created_by, created_at, updated_at)
           VALUES (?, ?, ?, 'Reset-Pur-One', 'reset-provider', 'completed', 10, 10, ?, '2026-07-14T00:00:00.000Z', '2026-07-14T00:00:00.000Z')`
        )
        .run('reset-purchase', seeded.tenantId, serializedSaleLine!.site_id, user.id);
      sqlite
        .prepare(
          `INSERT INTO purchase_items
            (id, purchase_id, product_id, unit_id, quantity, cost_per_unit, total)
           VALUES (?, 'reset-purchase', ?, ?, 1, 10, 10)`
        )
        .run('reset-purchase-item', serializedSaleLine!.product_id, unitRow.id);
      purchaseLine = {
        purchase_item_id: 'reset-purchase-item',
        product_id: serializedSaleLine!.product_id,
        site_id: serializedSaleLine!.site_id,
      };
    }

    sqlite
      .prepare(
        `INSERT INTO product_serials
          (id, tenant_id, current_site_id, product_id, source_purchase_item_id, serial_number, status, sale_item_id)
         VALUES (?, ?, ?, ?, ?, ?, 'sold', ?)`
      )
      .run(
        'reset-product-serial',
        seeded.tenantId,
        serializedSaleLine!.site_id,
        serializedSaleLine!.product_id,
        purchaseLine.purchase_item_id,
        'Reset-Serial-One',
        serializedSaleLine!.sale_item_id
      );
    sqlite
      .prepare(
        `INSERT INTO sale_item_serials
          (id, tenant_id, sale_item_id, product_serial_id, serial_number)
         VALUES (?, ?, ?, ?, ?)`
      )
      .run(
        'reset-sale-item-serial',
        seeded.tenantId,
        serializedSaleLine!.sale_item_id,
        'reset-product-serial',
        'Reset-Serial-One'
      );
    sqlite
      .prepare(
        `INSERT INTO product_serial_events
          (id, tenant_id, product_serial_id, product_id, site_id, serial_number, event_type, next_status, unit_cost, purchase_item_id, occurred_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, 'received', 'in_stock', 10, ?, ?, ?)`
      )
      .run(
        'reset-serial-event',
        seeded.tenantId,
        'reset-product-serial',
        purchaseLine.product_id,
        purchaseLine.site_id,
        'Reset-Serial-One',
        purchaseLine.purchase_item_id,
        '2026-07-14T00:00:00.000Z',
        '2026-07-14T00:00:00.000Z'
      );

    await expect(resetTenantBySlug(db, DEV_TENANT_SLUG)).resolves.toBe(seeded.tenantId);

    expect(
      sqlite.prepare('SELECT id FROM tenants WHERE id = ?').get(seeded.tenantId)
    ).toBeUndefined();
    expect(sqlite.prepare('SELECT COUNT(*) AS count FROM future_tenant_rows').get()).toEqual({
      count: 0,
    });
    expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
    expect(sqlite.prepare("SELECT id FROM tenants WHERE slug = 'default'").get()).toBeTruthy();
  });

  it('is a no-op when the tenant does not exist', async () => {
    const db = await initDatabase({ dbPath: ':memory:' });
    await expect(resetTenantBySlug(db, 'missing')).resolves.toBeNull();
  });

  it('orders bridge-to-bridge blocking FKs and cyclic bridge cascades without FK errors', async () => {
    const db = await initDatabase({ dbPath: ':memory:' });
    const sqlite = (db as unknown as { $client: import('better-sqlite3').Database }).$client;

    sqlite.exec(`
      INSERT INTO tenants (id, name, slug) VALUES ('t-bridge', 'Bridge Tenant', 'bridge-tenant');

      CREATE TABLE a_parent_t2 (
        id TEXT PRIMARY KEY,
        tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE
      );
      CREATE TABLE a_bridge_b2 (
        id TEXT PRIMARY KEY,
        parent_id TEXT NOT NULL REFERENCES a_parent_t2(id) ON DELETE CASCADE
      );
      CREATE TABLE z_parent_t1 (
        id TEXT PRIMARY KEY,
        tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE
      );
      CREATE TABLE z_bridge_b1 (
        id TEXT PRIMARY KEY,
        parent_id TEXT NOT NULL REFERENCES z_parent_t1(id) ON DELETE CASCADE,
        other_bridge_id TEXT NOT NULL REFERENCES a_bridge_b2(id) ON DELETE RESTRICT
      );

      INSERT INTO a_parent_t2 (id, tenant_id) VALUES ('p2', 't-bridge');
      INSERT INTO a_bridge_b2 (id, parent_id) VALUES ('b2', 'p2');
      INSERT INTO z_parent_t1 (id, tenant_id) VALUES ('p1', 't-bridge');
      INSERT INTO z_bridge_b1 (id, parent_id, other_bridge_id) VALUES ('b1', 'p1', 'b2');

      CREATE TABLE c_parent_t (
        id TEXT PRIMARY KEY,
        tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE
      );
      CREATE TABLE c_bridge_1 (
        id TEXT PRIMARY KEY,
        parent_id TEXT NOT NULL REFERENCES c_parent_t(id) ON DELETE CASCADE,
        peer_id TEXT REFERENCES c_bridge_2(id) ON DELETE CASCADE
      );
      CREATE TABLE c_bridge_2 (
        id TEXT PRIMARY KEY,
        peer_id TEXT REFERENCES c_bridge_1(id) ON DELETE CASCADE
      );
      CREATE TABLE z_tenant_cycle_child (
        id TEXT PRIMARY KEY,
        tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
        bridge_id TEXT NOT NULL REFERENCES c_bridge_2(id) ON DELETE RESTRICT
      );

      INSERT INTO c_parent_t (id, tenant_id) VALUES ('cp', 't-bridge');
      INSERT INTO c_bridge_1 (id, parent_id, peer_id) VALUES ('cb1', 'cp', NULL);
      INSERT INTO c_bridge_2 (id, peer_id) VALUES ('cb2', 'cb1');
      UPDATE c_bridge_1 SET peer_id = 'cb2' WHERE id = 'cb1';
      INSERT INTO z_tenant_cycle_child (id, tenant_id, bridge_id) VALUES ('zc', 't-bridge', 'cb2');
    `);

    await expect(resetTenantBySlug(db, 'bridge-tenant')).resolves.toBe('t-bridge');
    expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
  });
});
