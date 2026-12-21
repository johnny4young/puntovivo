/**
 * Migration 0127 — `fiscal_documents.hash_kind` table rebuild & backfill.
 *
 * Replays the real `0000..0126` chain against populated plain and SQLCipher
 * databases, applies `0127_fiscal_documents_hash_kind.sql`, and proves:
 * - `FEV` with `provider_response IS NULL` or `{}` backfills to `'CUFE'`;
 * - `FEV` with `contingencyType = '03'` backfills to `'CUDE'`;
 * - `FEV` with `contingencyType = '04'` backfills to `'CUFE'`;
 * - `DEE`, `NC`, `ND` and legacy `provider_id = 'mock'` backfill accurately;
 * - non-Colombia rows (`cfdi-mx`, `sii-cl`) remain `NULL`;
 * - child FK integrity (`fiscal_document_items`) survives the table rebuild
 *   with zero `PRAGMA foreign_key_check` violations;
 * - `fiscal_documents_hash_kind_check` rejects invalid values.
 */
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import Database from 'better-sqlite3';
import { afterEach, describe, expect, it } from 'vitest';

const MIGRATIONS_DIR = resolve(process.cwd(), 'src/db/migrations');
const JOURNAL = JSON.parse(readFileSync(join(MIGRATIONS_DIR, 'meta/_journal.json'), 'utf8')) as {
  entries: Array<{ idx: number; tag: string }>;
};

const TARGET_TAG = '0127_fiscal_documents_hash_kind';

const tempDirs: string[] = [];

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

function runSqlFile(db: Database.Database, tag: string): void {
  const sqlText = readFileSync(join(MIGRATIONS_DIR, `${tag}.sql`), 'utf8');
  for (const statement of sqlText.split('--> statement-breakpoint')) {
    const trimmed = statement.trim();
    if (trimmed) db.exec(trimmed);
  }
}

function seedPreMigrationFiscalRows(db: Database.Database): void {
  const now = '2026-12-20T12:00:00.000Z';
  db.exec(`
    INSERT OR IGNORE INTO currency_catalog (code, name_en, name_es, symbol, decimals, display_decimals)
    VALUES ('COP', 'Colombian Peso', 'Peso colombiano', '$', 2, 0);
    INSERT OR IGNORE INTO country_catalog (
      code, name_en, name_es, default_locale, general_locale, default_currency_code,
      default_timezone, first_day_of_week, date_format_short, date_format_long, ui_locale_ready
    ) VALUES (
      'CO', 'Colombia', 'Colombia', 'es-CO', 'es', 'COP',
      'America/Bogota', 1, 'dd/MM/yyyy', 'd MMMM yyyy', 1
    );
    INSERT OR IGNORE INTO fiscal_identification_types (
      country_code, code, abbr, name_es, name_en, natural_person
    ) VALUES ('CO', '13', 'CC', 'Cédula de ciudadanía', 'National ID', 1);
    INSERT INTO tenants (id, name, slug, settings, is_active, created_at, updated_at)
    VALUES ('t-1', 'Tenant 1', 't-1', '{}', 1, '${now}', '${now}');
    INSERT INTO users (id, tenant_id, email, name, password_hash, session_version, role, is_active, created_at, updated_at)
    VALUES ('u-1', 't-1', 'admin@t1.co', 'Admin', 'x', 1, 'admin', 1, '${now}', '${now}');
    INSERT INTO companies (id, tenant_id, name, created_at, updated_at)
    VALUES ('c-1', 't-1', 'Company 1', '${now}', '${now}');
    INSERT INTO sites (id, tenant_id, company_id, name, is_active, created_at, updated_at)
    VALUES ('s-1', 't-1', 'c-1', 'Site 1', 1, '${now}', '${now}');
    INSERT INTO fiscal_numbering_resolutions (
      id, tenant_id, site_id, kind, resolution_number, prefix, from_number, to_number,
      current_number, valid_from, valid_until, status, is_active, created_at, updated_at
    ) VALUES (
      'r-1', 't-1', 's-1', 'FEV', '18760001', 'FE', 1, 1000, 10,
      '2026-01-01', '2027-12-31', 'active', 1, '${now}', '${now}'
    );
  `);

  const insertDoc = db.prepare(`
    INSERT INTO fiscal_documents (
      id, tenant_id, source, source_id, kind, resolution_id, consecutive, document_number,
      cufe, status, buyer_tax_id, buyer_country_code, buyer_tax_id_type_code, buyer_name,
      subtotal, tax_amount, discount_amount, total_amount, currency_code, locale_code,
      provider_id, provider_response, retries, emitted_by_user_id, emitted_at, updated_at
    ) VALUES (
      ?, 't-1', 'sale', ?, ?, 'r-1', ?, ?,
      ?, 'accepted', '222222222222', 'CO', '13', 'Consumidor final',
      100, 19, 0, 119, 'COP', 'es-CO',
      ?, ?, 0, 'u-1', '${now}', '${now}'
    )
  `);

  const rows: Array<[string, string, number, string, string | null]> = [
    ['doc-fev-null', 'FEV', 1, 'dian-co-direct', null],
    ['doc-fev-empty', 'FEV', 2, 'dian-co-direct', '{}'],
    ['doc-fev-c03', 'FEV', 3, 'dian-co-direct', JSON.stringify({ contingencyType: '03' })],
    ['doc-fev-c04', 'FEV', 4, 'dian-co-direct', JSON.stringify({ contingencyType: '04' })],
    ['doc-dee', 'DEE', 5, 'mock-co', null],
    ['doc-nc', 'NC', 6, 'dian-co-direct', null],
    ['doc-nd', 'ND', 7, 'dian-co-direct', null],
    ['doc-legacy-mock-fev', 'FEV', 8, 'mock', null],
    ['doc-mx', 'FEV', 9, 'cfdi-mx', null],
    ['doc-cl', 'DEE', 10, 'sii-cl', null],
  ];

  for (const [id, kind, consecutive, providerId, providerResponse] of rows) {
    insertDoc.run(
      id,
      `sale-${id}`,
      kind,
      consecutive,
      `DOC${consecutive}`,
      `cufe-${id}`,
      providerId,
      providerResponse
    );
  }

  db.prepare(
    `
    INSERT INTO fiscal_document_items (
      id, fiscal_document_id, line_number, product_name, unit_measure_code,
      quantity, unit_price, discount_amount, tax_rate, tax_amount, tax_category_code, line_total
    ) VALUES ('item-1', 'doc-fev-null', 1, 'Item 1', 'EA', 1, 100, 0, 19, 19, '01', 119)
  `
  ).run();
}

describe('migration 0127 fiscal_documents.hash_kind', () => {
  it.each([
    ['plain SQLite', false],
    ['SQLCipher', true],
  ])(
    'rebuilds, backfills accurately, enforces CHECK, and preserves FKs on %s',
    (_label, encrypted) => {
      const dir = mkdtempSync(join(tmpdir(), 'puntovivo-0127-'));
      tempDirs.push(dir);
      const dbPath = join(dir, encrypted ? 'encrypted.db' : 'plain.db');
      const db = new Database(dbPath);
      try {
        if (encrypted) {
          db.pragma("cipher = 'sqlcipher'");
          db.pragma('legacy = 4');
          db.pragma(`key = "x'${'ab'.repeat(32)}'"`);
        }
        db.pragma('foreign_keys = ON');

        const targetIdx = JOURNAL.entries.findIndex(e => e.tag === TARGET_TAG);
        expect(targetIdx).toBeGreaterThan(0);

        for (const entry of JOURNAL.entries.slice(0, targetIdx)) {
          runSqlFile(db, entry.tag);
        }

        seedPreMigrationFiscalRows(db);
        runSqlFile(db, TARGET_TAG);

        expect(db.pragma('foreign_key_check')).toEqual([]);

        const actual = Object.fromEntries(
          (
            db.prepare('SELECT id, hash_kind FROM fiscal_documents').all() as Array<{
              id: string;
              hash_kind: string | null;
            }>
          ).map(row => [row.id, row.hash_kind])
        );

        expect(actual).toEqual({
          'doc-fev-null': 'CUFE',
          'doc-fev-empty': 'CUFE',
          'doc-fev-c03': 'CUDE',
          'doc-fev-c04': 'CUFE',
          'doc-dee': 'CUDE',
          'doc-nc': 'CUDE',
          'doc-nd': 'CUDE',
          'doc-legacy-mock-fev': 'CUFE',
          'doc-mx': null,
          'doc-cl': null,
        });

        expect(() =>
          db
            .prepare("UPDATE fiscal_documents SET hash_kind = 'INVALID' WHERE id = 'doc-fev-null'")
            .run()
        ).toThrow(/CHECK constraint failed/i);

        const childCount = (
          db
            .prepare(
              "SELECT COUNT(*) AS c FROM fiscal_document_items WHERE fiscal_document_id = 'doc-fev-null'"
            )
            .get() as {
            c: number;
          }
        ).c;
        expect(childCount).toBe(1);
      } finally {
        db.close();
      }
    }
  );
});
