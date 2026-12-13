/** Historical delivery queues survive upgrade and encrypted restart without invented evidence. */
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import type Database from 'better-sqlite3';
import { describe, expect, it } from 'vitest';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';
import {
  restaurantReservations,
  reservationEvents,
  deliveryOrderEvents,
  deliveryOrders,
} from '../db/schema.js';

const migrations = resolve(process.cwd(), 'src/db/migrations');
const key = 'ab'.repeat(32);

describe('Delivery fulfillment upgrade', () => {
  for (const encrypted of [false, true]) {
    it(`retains every legacy field and unknown provenance (encrypted=${encrypted})`, async () => {
      const directory = mkdtempSync(join(tmpdir(), 'puntovivo-delivery-upgrade-'));
      const dbPath = join(directory, 'historical.db');
      const prefix = join(directory, 'migrations');
      const encryption = encrypted ? { encryptionKey: key } : {};
      try {
        cpSync(migrations, prefix, { recursive: true });
        const journalPath = join(prefix, 'meta/_journal.json');
        const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
          entries: Array<{ idx: number }>;
        };
        journal.entries = journal.entries.filter(entry => entry.idx < 67);
        expect(journal.entries).toHaveLength(67);
        writeFileSync(journalPath, JSON.stringify(journal));
        await initDatabase({ dbPath, seedData: false, migrationsFolder: prefix, ...encryption });
        const old = (getDatabase() as unknown as { $client: Database.Database }).$client;
        old.exec(`
          INSERT INTO tenants (id, name, slug) VALUES ('tenant', 'Delivery', 'delivery');
          INSERT INTO companies (id, tenant_id, name) VALUES ('company', 'tenant', 'Delivery');
          INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('site', 'tenant', 'company', 'Central');
          INSERT INTO delivery_orders (id, tenant_id, site_id, customer_name, address, items_snapshot, status, total_amount, accepted_at)
          VALUES ('legacy', 'tenant', 'site', 'Recipient', 'Address', '{historical malformed', 'delivered', 12.34, '2025-01-01 00:00:00');
        `);
        const before = old.prepare('SELECT * FROM delivery_orders').get();
        closeDatabase();
        if (encrypted)
          expect(readFileSync(dbPath).subarray(0, 16).toString()).not.toBe('SQLite format 3\0');
        for (let boot = 0; boot < 2; boot++) {
          await initDatabase({ dbPath, seedData: false, ...encryption });
          const db = getDatabase();
          const sqlite = (db as unknown as { $client: Database.Database }).$client;
          const row = sqlite.prepare('SELECT * FROM delivery_orders').get();
          expect(row).toEqual({
            ...(before as object),
            source: 'legacy',
            currency_code: null,
            version: 1,
            cancellation_reason: null,
          });
          expect(db.select().from(deliveryOrderEvents).all()).toEqual([]);
          expect(db.select().from(restaurantReservations).all()).toEqual([]);
          expect(db.select().from(reservationEvents).all()).toEqual([]);
          expect(db.select().from(deliveryOrders).all()).toHaveLength(1);
          expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
          expect(sqlite.prepare('PRAGMA integrity_check').get()).toEqual({ integrity_check: 'ok' });
          closeDatabase();
        }
      } finally {
        closeDatabase();
        rmSync(directory, { recursive: true, force: true });
      }
    });
  }
});

function deliveryRowsById(sqlite: Database.Database): Record<string, Record<string, unknown>> {
  const rows = sqlite.prepare('SELECT * FROM delivery_orders').all() as Array<{ id: string }>;
  return Object.fromEntries(rows.map(row => [row.id, row]));
}

describe('Anonymized customer deliveries upgrade (0124)', () => {
  it('scrubs recipient copies of customers anonymized before the fix and nothing else', async () => {
    const directory = mkdtempSync(join(tmpdir(), 'puntovivo-delivery-privacy-upgrade-'));
    const dbPath = join(directory, 'historical.db');
    const prefix = join(directory, 'migrations');
    try {
      cpSync(migrations, prefix, { recursive: true });
      const journalPath = join(prefix, 'meta/_journal.json');
      const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
        entries: Array<{ idx: number; tag: string }>;
      };
      journal.entries = journal.entries.filter(entry => entry.idx < 124);
      expect(journal.entries.at(-1)?.tag).toBe('0123_credit_return_collected_allocations');
      writeFileSync(journalPath, JSON.stringify(journal));
      await initDatabase({ dbPath, seedData: false, migrationsFolder: prefix });
      const old = (getDatabase() as unknown as { $client: Database.Database }).$client;
      old.exec(`
        INSERT INTO tenants (id, name, slug) VALUES ('tenant', 'Delivery', 'delivery'), ('other', 'Other', 'other');
        INSERT INTO companies (id, tenant_id, name) VALUES ('company', 'tenant', 'Delivery'), ('other-company', 'other', 'Other');
        INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('site', 'tenant', 'company', 'Central'), ('other-site', 'other', 'other-company', 'Other');
        INSERT INTO customers (id, tenant_id, name, privacy_status) VALUES
          ('anonymized', 'tenant', '—', 'anonymized'),
          ('active', 'tenant', 'Active Recipient', 'active');
        INSERT INTO delivery_orders (id, tenant_id, site_id, customer_id, customer_name, customer_phone, address, address_notes, status, total_amount, items_snapshot)
        VALUES
          ('scrub', 'tenant', 'site', 'anonymized', 'Former Recipient', '3005550246', 'Calle 1 # 2-3', 'Apto 4', 'delivered', 12.5, '[{"name":"Item","quantity":1}]'),
          ('keep', 'tenant', 'site', 'active', 'Active Recipient', '3005550000', 'Calle 9 # 8-7', NULL, 'delivered', 7, NULL),
          ('walk-in', 'tenant', 'site', NULL, 'Walk-in Recipient', NULL, 'Calle 5', NULL, 'cancelled', 3, NULL),
          ('open', 'tenant', 'site', 'anonymized', 'Waiting Recipient', '3005550111', 'Calle 7', NULL, 'dispatched', 4, NULL),
          ('foreign', 'other', 'other-site', 'anonymized', 'Foreign Recipient', NULL, 'Calle 6', NULL, 'delivered', 5, NULL);
      `);
      const before = deliveryRowsById(old);
      closeDatabase();

      for (let boot = 0; boot < 2; boot++) {
        await initDatabase({ dbPath, seedData: false });
        const sqlite = (getDatabase() as unknown as { $client: Database.Database }).$client;
        const rows = deliveryRowsById(sqlite);
        expect(rows.scrub).toEqual({
          ...before.scrub,
          customer_name: '—',
          customer_phone: null,
          address: '—',
          address_notes: null,
          updated_at: expect.any(String),
        });
        expect(rows.keep).toEqual(before.keep);
        expect(rows['walk-in']).toEqual(before['walk-in']);
        expect(rows.open).toEqual(before.open);
        expect(rows.foreign).toEqual(before.foreign);
        expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
        closeDatabase();
      }
    } finally {
      closeDatabase();
      rmSync(directory, { recursive: true, force: true });
    }
  });
});
