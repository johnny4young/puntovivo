import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import type Database from 'better-sqlite3';
import { describe, expect, it } from 'vitest';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';

const TARGET_TAG = '0125_unique_product_barcodes';

function client(): Database.Database {
  return (getDatabase() as unknown as { $client: Database.Database }).$client;
}

function seedDuplicateBarcodes(sqlite: Database.Database) {
  sqlite.exec(`
    INSERT INTO tenants (id, name, slug) VALUES ('tenant-1', 'tenant-1', 'tenant-1'), ('tenant-2', 'tenant-2', 'tenant-2');
    INSERT INTO units (id, tenant_id, name, abbreviation, dimension, standard_code, reference_factor) VALUES
      ('unit-a', 'tenant-1', 'Unidad', 'UND', 'count', 'EA', 1),
      ('unit-b', 'tenant-1', 'Caja', 'CJ', 'count', 'XBX', 1),
      ('unit-t2', 'tenant-2', 'Caja', 'CJ', 'count', 'XBX', 1);
  `);
  const insertProduct = sqlite.prepare(
    'INSERT INTO products (id, tenant_id, name, sku, barcode, is_active) VALUES (?, ?, ?, ?, ?, ?)'
  );
  // Insertion order is rowid order, which is the order today's scan returns.
  insertProduct.run('prod-z-scans', 'tenant-1', 'Scans today', 'SKU-Z', 'DUP-01', 1);
  insertProduct.run('prod-a-later', 'tenant-1', 'Later duplicate', 'SKU-A', 'DUP-01', 1);
  insertProduct.run('prod-padded', 'tenant-1', 'Padded duplicate', 'SKU-P', '  DUP-01  ', 1);
  insertProduct.run('prod-nbsp', 'tenant-1', 'Unicode padded', 'SKU-N', 'DUP-01\u00a0\t', 1);
  insertProduct.run('prod-deleted', 'tenant-1', 'Deleted', 'SKU-D', 'DUP-01', 0);
  insertProduct.run('prod-retired', 'tenant-1', 'Retired', 'SKU-R', 'LIVE-PACK', 0);
  insertProduct.run('prod-blank', 'tenant-1', 'Blank', 'SKU-BL', '   ', 1);
  insertProduct.run('prod-t2', 'tenant-2', 'Tenant 2', 'SKU-T2', 'DUP-01', 1);

  const insertPackaging = sqlite.prepare(
    'INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base, barcode) VALUES (?, ?, ?, ?, 100, ?, ?)'
  );
  // Packaging codes: the active base presentation wins, as the lookup tie-break does today.
  insertPackaging.run('uxp-case', 'prod-a-later', 'unit-b', 12, 0, 'PACK-DUP');
  insertPackaging.run('uxp-base', 'prod-padded', 'unit-a', 1, 1, 'PACK-DUP');
  // An inactive product's code never blocks an active packaging code that scans today.
  insertPackaging.run('uxp-deleted', 'prod-deleted', 'unit-b', 12, 0, 'LIVE-PACK');
  insertPackaging.run('uxp-live', 'prod-z-scans', 'unit-b', 12, 0, 'LIVE-PACK');
  // A packaging code shadowed by an active product barcode never scanned, so it is cleared.
  insertPackaging.run('uxp-shadowed', 'prod-a-later', 'unit-a', 1, 1, 'DUP-01');
  insertPackaging.run('uxp-t2', 'prod-t2', 'unit-t2', 12, 0, 'PACK-DUP');
}

for (const encrypted of [false, true]) {
  describe(`${TARGET_TAG} upgrade (encrypted=${encrypted})`, () => {
    it('boots a populated N-1 database, keeps one owner per barcode and enforces uniqueness', async () => {
      const dir = mkdtempSync(join(tmpdir(), 'pv-barcode-upgrade-'));
      const prefix = join(dir, 'migrations');
      const dbPath = join(dir, 'history.db');
      const encryption = encrypted ? { encryptionKey: 'ab'.repeat(32) } : {};
      try {
        cpSync(resolve('src/db/migrations'), prefix, { recursive: true });
        const journalPath = join(prefix, 'meta/_journal.json');
        const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
          entries: Array<{ tag: string }>;
        };
        const targetIndex = journal.entries.findIndex(entry => entry.tag === TARGET_TAG);
        expect(targetIndex).toBeGreaterThan(0);
        journal.entries = journal.entries.slice(0, targetIndex);
        writeFileSync(journalPath, JSON.stringify(journal));

        await initDatabase({ dbPath, seedData: false, migrationsFolder: prefix, ...encryption });
        seedDuplicateBarcodes(client());
        closeDatabase();

        await initDatabase({ dbPath, seedData: false, ...encryption });
        const sqlite = client();

        expect(
          Object.fromEntries(
            (
              sqlite.prepare('SELECT id, barcode FROM products').all() as Array<{
                id: string;
                barcode: string | null;
              }>
            ).map(row => [row.id, row.barcode])
          )
        ).toEqual({
          'prod-z-scans': 'DUP-01',
          'prod-a-later': null,
          'prod-padded': null,
          'prod-nbsp': null,
          'prod-deleted': 'DUP-01',
          'prod-retired': 'LIVE-PACK',
          'prod-blank': null,
          'prod-t2': 'DUP-01',
        });
        expect(
          Object.fromEntries(
            (
              sqlite.prepare('SELECT id, barcode FROM unit_x_product').all() as Array<{
                id: string;
                barcode: string | null;
              }>
            ).map(row => [row.id, row.barcode])
          )
        ).toEqual({
          'uxp-case': null,
          'uxp-base': 'PACK-DUP',
          'uxp-deleted': 'LIVE-PACK',
          'uxp-live': 'LIVE-PACK',
          'uxp-shadowed': null,
          'uxp-t2': 'PACK-DUP',
        });

        const insert = sqlite.prepare(
          "INSERT INTO products (id, tenant_id, name, sku, barcode, is_active) VALUES (?, 'tenant-1', ?, ?, 'DUP-01', ?)"
        );
        expect(() => insert.run('prod-new', 'New', 'SKU-NEW', 1)).toThrow(
          /UNIQUE constraint failed/i
        );
        expect(() => insert.run('prod-new-off', 'New off', 'SKU-NEW-OFF', 0)).not.toThrow();
      } finally {
        closeDatabase();
        rmSync(dir, { recursive: true, force: true });
      }
    });
  });
}
