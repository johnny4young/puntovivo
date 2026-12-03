/** Historical tenders survive the sale_payments rebuild with no invented confirmation. */
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import type Database from 'better-sqlite3';
import { describe, expect, it } from 'vitest';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';

const migrations = resolve(process.cwd(), 'src/db/migrations');
const key = 'cd'.repeat(32);

describe('Transfer confirmation upgrade', () => {
  for (const encrypted of [false, true]) {
    it(`keeps every historical tender unconfirmed (encrypted=${encrypted})`, async () => {
      const directory = mkdtempSync(join(tmpdir(), 'puntovivo-transfer-upgrade-'));
      const dbPath = join(directory, 'historical.db');
      const prefix = join(directory, 'migrations');
      const encryption = encrypted ? { encryptionKey: key } : {};
      try {
        cpSync(migrations, prefix, { recursive: true });
        const journalPath = join(prefix, 'meta/_journal.json');
        const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
          entries: Array<{ idx: number; tag: string }>;
        };
        journal.entries = journal.entries.filter(entry => entry.tag < '0117');
        writeFileSync(journalPath, JSON.stringify(journal));
        await initDatabase({ dbPath, seedData: false, migrationsFolder: prefix, ...encryption });
        const old = (getDatabase() as unknown as { $client: Database.Database }).$client;
        old.exec(`
          INSERT INTO tenants (id, name, slug) VALUES ('tenant', 'Transfers', 'transfers');
          INSERT INTO users (id, tenant_id, email, password_hash, name, role)
          VALUES ('user', 'tenant', 'cashier@example.test', 'x', 'Cashier', 'cashier');
          INSERT INTO sales (id, tenant_id, sale_number, status, payment_status, subtotal, total, created_by)
          VALUES ('sale', 'tenant', 'S-1', 'draft', 'pending', 30, 30, 'user');
          INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, reference, loyalty_points)
          VALUES
            ('p-cash', 'tenant', 'sale', 'cash', 10, NULL, NULL),
            ('p-transfer', 'tenant', 'sale', 'transfer', 15.5, 'REF-1', NULL),
            ('p-loyalty', 'tenant', 'sale', 'loyalty', 4.5, NULL, 45);
        `);
        const before = old.prepare('SELECT * FROM sale_payments ORDER BY id').all();
        closeDatabase();

        for (let boot = 0; boot < 2; boot++) {
          await initDatabase({ dbPath, seedData: false, ...encryption });
          const sqlite = (getDatabase() as unknown as { $client: Database.Database }).$client;
          const after = sqlite.prepare('SELECT * FROM sale_payments ORDER BY id').all();
          expect(after).toEqual(
            (before as object[]).map(row => ({
              ...row,
              confirmation_status: null,
              confirmation_source: null,
              confirmed_by: null,
              confirmed_at: null,
              destination_snapshot: null,
              transfer_destination_id: null,
              transfer_destination_label: null,
              fee_rate_pct: 0,
              fee_amount: 0,
            }))
          );
          expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
          expect(sqlite.prepare('PRAGMA integrity_check').get()).toEqual({
            integrity_check: 'ok',
          });
          closeDatabase();
        }
      } finally {
        closeDatabase();
        rmSync(directory, { recursive: true, force: true });
      }
    });
  }
});
