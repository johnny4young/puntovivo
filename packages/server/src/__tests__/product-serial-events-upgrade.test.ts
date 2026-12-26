/** La migración 0128 pobla product_serial_events de forma idempotente en SQLite plano y SQLCipher. */
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import type Database from 'better-sqlite3';
import { describe, expect, it } from 'vitest';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';
import { getPurchaseRecord } from '../application/purchases/purchase-read.js';
import { receiveProductSerialUnits } from '../services/product-serials.js';

const migrations = resolve(process.cwd(), 'src/db/migrations');
const key = 'de'.repeat(32);

describe('Actualización 0128 de product_serial_events', () => {
  for (const encrypted of [false, true]) {
    it(`pobla el historial causal de series existentes y conserva procedencia tras reactivar (encrypted=${encrypted})`, async () => {
      const directory = mkdtempSync(join(tmpdir(), 'puntovivo-serial-events-upgrade-'));
      const dbPath = join(directory, 'historical.db');
      const prefix = join(directory, 'migrations');
      const encryption = encrypted ? { encryptionKey: key } : {};
      try {
        cpSync(migrations, prefix, { recursive: true });
        const journalPath = join(prefix, 'meta/_journal.json');
        const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
          entries: Array<{ idx: number; tag: string }>;
        };
        journal.entries = journal.entries.filter(entry => entry.tag < '0128');
        writeFileSync(journalPath, JSON.stringify(journal));
        await initDatabase({ dbPath, seedData: false, migrationsFolder: prefix, ...encryption });
        const old = (getDatabase() as unknown as { $client: Database.Database }).$client;
        old.exec(`
          INSERT INTO tenants (id, name, slug) VALUES ('t1', 'Comercial', 'comercial');
          INSERT INTO companies (id, tenant_id, name, tax_id) VALUES ('c1', 't1', 'Comercial SAS', '900123');
          INSERT INTO sites (id, tenant_id, company_id, name, is_active)
          VALUES ('site-a', 't1', 'c1', 'Sede Centro', 1), ('site-b', 't1', 'c1', 'Sede Norte', 1);
          INSERT INTO users (id, tenant_id, email, password_hash, name, role)
          VALUES ('u1', 't1', 'admin@example.test', 'x', 'Admin', 'admin');
          INSERT INTO units (id, tenant_id, name, abbreviation)
          VALUES ('und', 't1', 'Unidad', 'UND');
          INSERT INTO providers (id, tenant_id, name) VALUES ('prov1', 't1', 'Proveedor Uno');
          INSERT INTO products (id, tenant_id, name, sku, tracks_serials, is_active)
          VALUES ('prod1', 't1', 'Taladro', 'TAL-1', 1, 1);
          INSERT INTO purchases (id, tenant_id, site_id, provider_id, purchase_number, status, subtotal, total, created_by)
          VALUES ('pur1', 't1', 'site-a', 'prov1', 'CMP-001', 'returned', 100, 100, 'u1');
          INSERT INTO purchase_items (id, purchase_id, product_id, quantity, unit_id, unit_equivalence, cost_per_unit, base_unit_cost, total)
          VALUES ('pi1', 'pur1', 'prod1', 2, 'und', 1, 50, 50, 100);
          INSERT INTO transfer_orders (id, tenant_id, from_site_id, to_site_id, status, created_by)
          VALUES ('tr1', 't1', 'site-a', 'site-b', 'completed', 'u1');
          INSERT INTO transfer_order_items (id, transfer_order_id, product_id, quantity)
          VALUES ('tri1', 'tr1', 'prod1', 1);

          INSERT INTO product_serials
            (id, tenant_id, current_site_id, product_id, source_purchase_item_id, serial_number, status, unit_cost, received_at, notes, updated_at)
          VALUES
            ('s-direct-xfer', 't1', 'site-b', 'prod1', NULL, 'DIRECTA-XFER-1', 'in_stock', 40, '2026-07-01T10:00:00.000Z', 'Entrada directa inicial', '2026-07-02T10:00:00.000Z'),
            ('s-pur-ret', 't1', 'site-a', 'prod1', 'pi1', 'COMPRA-RET-1', 'returned_to_supplier', 50, '2026-07-01T11:00:00.000Z', 'Compra 1', '2026-07-03T11:00:00.000Z'),
            ('s-defective', 't1', 'site-a', 'prod1', 'pi1', 'DEFECTO-HIST-1', 'defective', 50, '2026-07-05T12:00:00.000Z', 'Golpe en carcasa', '2026-07-01T08:00:00.000Z');

          INSERT INTO product_serial_transfers
            (id, tenant_id, transfer_order_item_id, product_serial_id, serial_number, created_at)
          VALUES ('pst1', 't1', 'tri1', 's-direct-xfer', 'DIRECTA-XFER-1', '2026-07-02T09:00:00.000Z');
        `);
        closeDatabase();

        for (let boot = 0; boot < 2; boot++) {
          await initDatabase({ dbPath, seedData: false, ...encryption });
          const sqlite = (getDatabase() as unknown as { $client: Database.Database }).$client;
          const events = sqlite
            .prepare(
              `SELECT id, product_serial_id AS serialId, site_id AS siteId, event_type AS eventType,
                      previous_status AS previousStatus, next_status AS nextStatus,
                      purchase_item_id AS purchaseItemId, reason, occurred_at AS occurredAt
               FROM product_serial_events
               ORDER BY product_serial_id ASC, occurred_at ASC, rowid ASC`
            )
            .all();

          expect(events).toEqual([
            {
              id: 'backfill-rcpt-s-defective',
              serialId: 's-defective',
              siteId: 'site-a',
              eventType: 'received',
              previousStatus: null,
              nextStatus: 'in_stock',
              purchaseItemId: 'pi1',
              reason: 'Golpe en carcasa',
              occurredAt: '2026-07-05T12:00:00.000Z',
            },
            {
              id: 'backfill-def-s-defective',
              serialId: 's-defective',
              siteId: 'site-a',
              eventType: 'marked_defective',
              previousStatus: 'in_stock',
              nextStatus: 'defective',
              purchaseItemId: 'pi1',
              reason: 'Golpe en carcasa',
              occurredAt: '2026-07-05T12:00:00.000Z',
            },
            {
              id: 'backfill-rcpt-s-direct-xfer',
              serialId: 's-direct-xfer',
              siteId: 'site-a',
              eventType: 'received',
              previousStatus: null,
              nextStatus: 'in_stock',
              purchaseItemId: null,
              reason: 'Entrada directa inicial',
              occurredAt: '2026-07-01T10:00:00.000Z',
            },
            {
              id: 'backfill-rcpt-s-pur-ret',
              serialId: 's-pur-ret',
              siteId: 'site-a',
              eventType: 'received',
              previousStatus: null,
              nextStatus: 'in_stock',
              purchaseItemId: 'pi1',
              reason: 'Compra 1',
              occurredAt: '2026-07-01T11:00:00.000Z',
            },
            {
              id: 'backfill-ret-s-pur-ret',
              serialId: 's-pur-ret',
              siteId: 'site-a',
              eventType: 'returned_to_supplier',
              previousStatus: 'in_stock',
              nextStatus: 'returned_to_supplier',
              purchaseItemId: 'pi1',
              reason: null,
              occurredAt: '2026-07-03T11:00:00.000Z',
            },
          ]);
          expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
          expect(sqlite.prepare('PRAGMA integrity_check').get()).toEqual({
            integrity_check: 'ok',
          });
          if (boot === 0) closeDatabase();
        }

        // Reactivar s-pur-ret tras la migración conserva la procedencia histórica en pur1
        const db = getDatabase();
        receiveProductSerialUnits(db, {
          tenantId: 't1',
          siteId: 'site-b',
          productId: 'prod1',
          serialNumbers: ['COMPRA-RET-1'],
          unitCost: 65,
          warrantyExpiresAt: null,
          notes: 'Reingreso posterior a migración',
          actorId: 'u1',
          now: '2026-07-10T10:00:00.000Z',
        });
        const pur1 = getPurchaseRecord(db, 't1', 'pur1');
        expect(pur1.items[0]!.serials.map(s => s.serialNumber)).toEqual([
          'COMPRA-RET-1',
          'DEFECTO-HIST-1',
        ]);
        const historicalRet = pur1.items[0]!.serials.find(s => s.id === 's-pur-ret')!;
        expect(historicalRet).toMatchObject({
          status: 'returned_to_supplier',
          currentSiteId: 'site-a',
        });
      } finally {
        closeDatabase();
        rmSync(directory, { recursive: true, force: true });
      }
    });
  }
});
