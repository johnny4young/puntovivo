import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import Database from 'better-sqlite3';
import { afterEach, describe, expect, it } from 'vitest';

const MIGRATIONS_DIR = resolve(import.meta.dirname, '../db/migrations');
const TARGET_TAG = '0125_unique_product_barcodes';

function loadJournal() {
  return JSON.parse(readFileSync(join(MIGRATIONS_DIR, 'meta/_journal.json'), 'utf8')) as {
    entries: Array<{ tag: string }>;
  };
}

function runMigrationSql(sqlite: Database.Database, tag: string) {
  const raw = readFileSync(join(MIGRATIONS_DIR, `${tag}.sql`), 'utf8');
  for (const statement of raw.split('--> statement-breakpoint')) {
    const trimmed = statement.trim();
    if (trimmed.length > 0) sqlite.exec(trimmed);
  }
}

describe('0125_unique_product_barcodes migration', () => {
  const tempDirs: string[] = [];

  afterEach(() => {
    for (const dir of tempDirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('deduplicates pre-existing barcodes deterministically, preserves cross-tenant codes, and enforces uniqueness', () => {
    const dir = mkdtempSync(join(tmpdir(), 'pv-barcode-mig-'));
    tempDirs.push(dir);
    const dbPath = join(dir, 'n-minus-1.db');
    const sqlite = new Database(dbPath);
    sqlite.pragma('foreign_keys = ON');

    try {
      const { entries } = loadJournal();
      const targetIndex = entries.findIndex(entry => entry.tag === TARGET_TAG);
      expect(targetIndex).toBeGreaterThan(0);

      for (const entry of entries.slice(0, targetIndex)) {
        runMigrationSql(sqlite, entry.tag);
      }

      const now = '2026-12-14T12:00:00.000Z';
      sqlite
        .prepare(
          `INSERT INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
           VALUES ('COP', 'Colombian Peso', 'Peso colombiano', '$', 2, 0)
           ON CONFLICT DO NOTHING`
        )
        .run();
      for (const tenant of [
        { id: 'tenant-1', slug: 'tenant-1' },
        { id: 'tenant-2', slug: 'tenant-2' },
      ]) {
        sqlite
          .prepare(
            `INSERT INTO tenants (id, name, slug, is_active, created_at, updated_at)
             VALUES (?, ?, ?, 1, ?, ?)`
          )
          .run(tenant.id, tenant.id, tenant.slug, now, now);
      }

      sqlite
        .prepare(
          `INSERT INTO units (id, tenant_id, name, abbreviation, dimension, standard_code, reference_factor, is_active, created_at, updated_at)
           VALUES ('unit-a', 'tenant-1', 'Unidad', 'UND', 'count', 'EA', 1, 1, ?, ?),
                  ('unit-b', 'tenant-1', 'Caja', 'CJ', 'count', 'XBX', 1, 1, ?, ?),
                  ('unit-t2', 'tenant-2', 'Caja', 'CJ', 'count', 'XBX', 1, 1, ?, ?)`
        )
        .run(now, now, now, now, now, now);

      const insertProd = sqlite.prepare(
        `INSERT INTO products (id, tenant_id, name, sku, barcode, is_active, currency_code, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, 'COP', ?, ?)`
      );
      // Duplicate barcode inside tenant-1: inactive has lowest id, active prod-b must win over prod-c.
      insertProd.run('prod-a', 'tenant-1', 'Inactive', 'SKU-A', 'DUP-01', 0, now, now);
      insertProd.run('prod-c', 'tenant-1', 'Active High', 'SKU-C', '  DUP-01  ', 1, now, now);
      insertProd.run('prod-b', 'tenant-1', 'Active Low', 'SKU-B', 'DUP-01', 1, now, now);
      // Blank barcode collapses to NULL instead of colliding.
      insertProd.run('prod-blank-1', 'tenant-1', 'Blank 1', 'SKU-BL1', '   ', 1, now, now);
      insertProd.run('prod-blank-2', 'tenant-1', 'Blank 2', 'SKU-BL2', '', 1, now, now);
      // Second tenant shares the exact same barcode without conflict.
      insertProd.run('prod-t2', 'tenant-2', 'Tenant 2', 'SKU-T2', 'DUP-01', 1, now, now);

      const insertUxp = sqlite.prepare(
        `INSERT INTO unit_x_product (id, product_id, unit_id, equivalence, price, price2, price3, is_base, barcode, created_at, updated_at)
         VALUES (?, ?, ?, ?, 100, 0, 0, ?, ?, ?, ?)`
      );
      // Duplicate packaging barcode inside tenant-1: base unit wins over non-base.
      insertUxp.run('uxp-nonbase', 'prod-c', 'unit-b', 12, 0, 'PACK-DUP', now, now);
      insertUxp.run('uxp-base', 'prod-b', 'unit-a', 1, 1, '  PACK-DUP ', now, now);
      // Cross-table collision: non-base packaging or another product's packaging duplicating prod-b's DUP-01 must clear,
      // while prod-b's own base unit sharing its own barcode would be preserved.
      insertUxp.run('uxp-cross-other', 'prod-c', 'unit-a', 1, 1, 'DUP-01', now, now);
      insertUxp.run('uxp-cross-nonbase', 'prod-b', 'unit-b', 12, 0, 'DUP-01', now, now);
      // Second tenant shares the exact same packaging barcode.
      insertUxp.run('uxp-t2', 'prod-t2', 'unit-t2', 12, 0, 'PACK-DUP', now, now);

      // Run target migration.
      runMigrationSql(sqlite, TARGET_TAG);

      expect(sqlite.pragma('foreign_key_check')).toEqual([]);

      const prodRows = sqlite
        .prepare('SELECT id, barcode FROM products ORDER BY id')
        .all() as Array<{ id: string; barcode: string | null }>;
      expect(Object.fromEntries(prodRows.map(r => [r.id, r.barcode]))).toEqual({
        'prod-a': null,
        'prod-b': 'DUP-01',
        'prod-blank-1': null,
        'prod-blank-2': null,
        'prod-c': null,
        'prod-t2': 'DUP-01',
      });

      const uxpRows = sqlite
        .prepare('SELECT id, tenant_id, barcode FROM unit_x_product ORDER BY id')
        .all() as Array<{ id: string; tenant_id: string | null; barcode: string | null }>;
      expect(uxpRows).toEqual([
        { id: 'uxp-base', tenant_id: 'tenant-1', barcode: 'PACK-DUP' },
        { id: 'uxp-cross-nonbase', tenant_id: 'tenant-1', barcode: null },
        { id: 'uxp-cross-other', tenant_id: 'tenant-1', barcode: null },
        { id: 'uxp-nonbase', tenant_id: 'tenant-1', barcode: null },
        { id: 'uxp-t2', tenant_id: 'tenant-2', barcode: 'PACK-DUP' },
      ]);

      // Post-migration writes enforce the partial unique indexes and CHECK constraint.
      expect(() =>
        insertProd.run('prod-dup-after', 'tenant-1', 'Dup', 'SKU-DUP', 'DUP-01', 1, now, now)
      ).toThrow(/UNIQUE constraint failed/i);
      expect(() =>
        sqlite
          .prepare(
            `INSERT INTO unit_x_product (id, tenant_id, product_id, unit_id, equivalence, price, price2, price3, is_base, barcode, created_at, updated_at)
             VALUES ('uxp-dup', 'tenant-1', 'prod-a', 'unit-a', 1, 100, 0, 0, 1, 'PACK-DUP', ?, ?)`
          )
          .run(now, now)
      ).toThrow(/UNIQUE constraint failed/i);
      expect(() =>
        sqlite
          .prepare(
            `INSERT INTO unit_x_product (id, tenant_id, product_id, unit_id, equivalence, price, price2, price3, is_base, barcode, created_at, updated_at)
             VALUES ('uxp-no-tenant', NULL, 'prod-a', 'unit-b', 12, 100, 0, 0, 0, 'ORPHAN-CODE', ?, ?)`
          )
          .run(now, now)
      ).toThrow(/CHECK constraint failed/i);
    } finally {
      sqlite.close();
    }
  });
});
