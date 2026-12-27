/** Verifica que la migración 0128 actualiza bases 0127 con datos sin perder filas ni romper FKs. */
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import type Database from 'better-sqlite3';
import { describe, expect, it } from 'vitest';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';

const migrations = resolve(process.cwd(), 'src/db/migrations');
const key = 'cd'.repeat(32);

describe('Migración 0128 Documento Soporte Electrónico en compras', () => {
  for (const encrypted of [false, true]) {
    it(`preserva intentos fiscales, documentos, proveedores y compras al subir desde 0127 (cifrado=${encrypted})`, async () => {
      const directory = mkdtempSync(join(tmpdir(), 'puntovivo-dse-upgrade-'));
      const dbPath = join(directory, 'historical.db');
      const prefix = join(directory, 'migrations');
      const encryption = encrypted ? { encryptionKey: key } : {};
      try {
        cpSync(migrations, prefix, { recursive: true });
        const journalPath = join(prefix, 'meta/_journal.json');
        const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
          entries: Array<{ idx: number; tag: string }>;
        };
        journal.entries = journal.entries.filter(entry => entry.idx < 128);
        expect(journal.entries.at(-1)?.tag).toBe('0127_cash_session_cashier_note');
        writeFileSync(journalPath, JSON.stringify(journal));

        await initDatabase({ dbPath, seedData: false, migrationsFolder: prefix, ...encryption });
        const old = (getDatabase() as unknown as { $client: Database.Database }).$client;
        old.exec(`
          INSERT INTO tenants (id, name, slug) VALUES ('t1', 'Tienda', 'tienda');
          INSERT INTO companies (id, tenant_id, name) VALUES ('c1', 't1', 'Tienda SAS');
          INSERT INTO sites (id, tenant_id, company_id, name) VALUES ('s1', 't1', 'c1', 'Principal');
          INSERT INTO users (id, tenant_id, email, password_hash, name, role)
          VALUES ('u1', 't1', 'admin@tienda.co', 'hash', 'Admin', 'admin');
          INSERT INTO providers (id, tenant_id, name, tax_id)
          VALUES ('p1', 't1', 'Proveedor Uno', '900123456-7');
          INSERT INTO purchases (id, tenant_id, purchase_number, provider_id, site_id, status, subtotal, total, created_by)
          VALUES ('pur1', 't1', 'COM-001', 'p1', 's1', 'completed', 10000, 10000, 'u1');
          INSERT INTO fiscal_numbering_resolutions (id, tenant_id, site_id, kind, resolution_number, prefix, from_number, to_number, current_number, technical_key, valid_from, valid_until, is_active)
          VALUES ('r1', 't1', 's1', 'DEE', '1876', 'POS', 1, 1000, 1, NULL, '2026-01-01', '2026-12-31', 1);
          INSERT INTO fiscal_documents (id, tenant_id, source, source_id, kind, resolution_id, consecutive, document_number, cufe, buyer_tax_id, buyer_country_code, buyer_tax_id_type_code, buyer_name, currency_code, locale_code, provider_id, emitted_by_user_id)
          VALUES ('fd1', 't1', 'sale', 'sale1', 'DEE', 'r1', 1, 'POS1', 'cude-1', '222222222222', 'CO', '13', 'Consumidor final', 'COP', 'es-CO', 'mock-co', 'u1');
          INSERT INTO fiscal_emission_intents (id, tenant_id, source, source_id, sale_id, kind, requested_by_user_id, status, payload, fiscal_document_id)
          VALUES ('int1', 't1', 'sale', 'sale1', 'sale1', 'DEE', 'u1', 'materialized', '{"version":1}', 'fd1');
        `);
        closeDatabase();

        if (encrypted) {
          expect(readFileSync(dbPath).subarray(0, 16).toString()).not.toBe('SQLite format 3\0');
        }

        for (let boot = 0; boot < 2; boot++) {
          await initDatabase({ dbPath, seedData: false, ...encryption });
          const sqlite = (getDatabase() as unknown as { $client: Database.Database }).$client;

          const intent = sqlite
            .prepare(
              'SELECT id, sale_id, purchase_id, status FROM fiscal_emission_intents WHERE id = ?'
            )
            .get('int1') as {
            id: string;
            sale_id: string | null;
            purchase_id: string | null;
            status: string;
          };
          expect(intent).toEqual({
            id: 'int1',
            sale_id: 'sale1',
            purchase_id: null,
            status: 'materialized',
          });

          const doc = sqlite
            .prepare('SELECT id, purchase_id FROM fiscal_documents WHERE id = ?')
            .get('fd1') as { id: string; purchase_id: string | null };
          expect(doc).toEqual({ id: 'fd1', purchase_id: null });

          const provider = sqlite
            .prepare(
              'SELECT id, is_electronic_invoicer, is_non_resident, tax_id_type_code FROM providers WHERE id = ?'
            )
            .get('p1') as {
            id: string;
            is_electronic_invoicer: number | null;
            is_non_resident: number;
            tax_id_type_code: string | null;
          };
          expect(provider).toEqual({
            id: 'p1',
            is_electronic_invoicer: null,
            is_non_resident: 0,
            tax_id_type_code: null,
          });

          const purchase = sqlite
            .prepare('SELECT id, supplier_cufe FROM purchases WHERE id = ?')
            .get('pur1') as { id: string; supplier_cufe: string | null };
          expect(purchase).toEqual({ id: 'pur1', supplier_cufe: null });

          // CHECK XOR: rechaza un intento con ambos sale_id y purchase_id nulos o ambos poblados.
          expect(() =>
            sqlite
              .prepare(
                `INSERT INTO fiscal_emission_intents (id, tenant_id, source, source_id, sale_id, purchase_id, kind, requested_by_user_id, status, payload)
                 VALUES ('bad1', 't1', 'purchase', 'pur1', NULL, NULL, 'DSE', 'u1', 'queued', '{}')`
              )
              .run()
          ).toThrow(/CHECK constraint failed/i);

          expect(() =>
            sqlite
              .prepare(
                `INSERT INTO fiscal_emission_intents (id, tenant_id, source, source_id, sale_id, purchase_id, kind, requested_by_user_id, status, payload)
                 VALUES ('bad2', 't1', 'purchase', 'pur1', 'sale1', 'pur1', 'DSE', 'u1', 'queued', '{}')`
              )
              .run()
          ).toThrow(/CHECK constraint failed/i);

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
