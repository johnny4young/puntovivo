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
  // Same code in tenant-1: the active product with the lowest id keeps it.
  insertProduct.run('prod-a', 'tenant-1', 'Inactive', 'SKU-A', 'DUP-01', 0);
  insertProduct.run('prod-c', 'tenant-1', 'Active High', 'SKU-C', '  DUP-01  ', 1);
  insertProduct.run('prod-b', 'tenant-1', 'Active Low', 'SKU-B', 'DUP-01', 1);
  insertProduct.run('prod-blank-1', 'tenant-1', 'Blank 1', 'SKU-BL1', '   ', 1);
  insertProduct.run('prod-blank-2', 'tenant-1', 'Blank 2', 'SKU-BL2', '', 1);
  insertProduct.run('prod-t2', 'tenant-2', 'Tenant 2', 'SKU-T2', 'DUP-01', 1);

  const insertPackaging = sqlite.prepare(
    'INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, is_base, barcode) VALUES (?, ?, ?, ?, 100, ?, ?)'
  );
  // Same packaging code in tenant-1: the base presentation keeps it.
  insertPackaging.run('uxp-nonbase', 'prod-c', 'unit-b', 12, 0, 'PACK-DUP');
  insertPackaging.run('uxp-base', 'prod-b', 'unit-a', 1, 1, '  PACK-DUP ');
  // A packaging code equal to another product's barcode, or to its own on a non-base unit, is cleared.
  insertPackaging.run('uxp-cross-other', 'prod-c', 'unit-a', 1, 1, 'DUP-01');
  insertPackaging.run('uxp-cross-nonbase', 'prod-b', 'unit-b', 12, 0, 'DUP-01');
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
        expect(sqlite.pragma('foreign_key_check')).toEqual([]);

        const productRows = sqlite
          .prepare('SELECT id, barcode FROM products ORDER BY id')
          .all() as Array<{ id: string; barcode: string | null }>;
        expect(Object.fromEntries(productRows.map(row => [row.id, row.barcode]))).toEqual({
          'prod-a': null,
          'prod-b': 'DUP-01',
          'prod-blank-1': null,
          'prod-blank-2': null,
          'prod-c': null,
          'prod-t2': 'DUP-01',
        });
        expect(
          sqlite.prepare('SELECT id, tenant_id, barcode FROM unit_x_product ORDER BY id').all()
        ).toEqual([
          { id: 'uxp-base', tenant_id: 'tenant-1', barcode: 'PACK-DUP' },
          { id: 'uxp-cross-nonbase', tenant_id: 'tenant-1', barcode: null },
          { id: 'uxp-cross-other', tenant_id: 'tenant-1', barcode: null },
          { id: 'uxp-nonbase', tenant_id: 'tenant-1', barcode: null },
          { id: 'uxp-t2', tenant_id: 'tenant-2', barcode: 'PACK-DUP' },
        ]);

        expect(() =>
          sqlite
            .prepare(
              "INSERT INTO products (id, tenant_id, name, sku, barcode) VALUES ('prod-dup', 'tenant-1', 'Dup', 'SKU-DUP', 'DUP-01')"
            )
            .run()
        ).toThrow(/UNIQUE constraint failed/i);
        expect(() =>
          sqlite
            .prepare(
              "INSERT INTO unit_x_product (id, tenant_id, product_id, unit_id, is_base, barcode) VALUES ('uxp-dup', 'tenant-1', 'prod-a', 'unit-a', 1, 'PACK-DUP')"
            )
            .run()
        ).toThrow(/UNIQUE constraint failed/i);
        expect(() =>
          sqlite
            .prepare(
              "INSERT INTO unit_x_product (id, product_id, unit_id, is_base, barcode) VALUES ('uxp-no-tenant', 'prod-a', 'unit-b', 0, 'ORPHAN-CODE')"
            )
            .run()
        ).toThrow(/CHECK constraint failed/i);
      } finally {
        closeDatabase();
        rmSync(dir, { recursive: true, force: true });
      }
    });
  });
}
