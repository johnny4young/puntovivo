/**
 * Replay the migration chain against a NON-EMPTY database.
 *
 * Every existing migration gate runs the chain on an empty file, which proves
 * the SQL parses and the final shape matches the schema — and proves nothing
 * about the only run that matters, the one on a customer's data. A tightening
 * (NOT NULL, a CHECK, a UNIQUE index) is invisible on an empty table and
 * fails on the first upgrade that meets a row an earlier migration wrote.
 *
 * That is not hypothetical: `0090` tightened
 * `sale_return_items.product_name_snapshot` to NOT NULL, and `0052` writes
 * exactly that column as NULL on purpose — its own comment says "Unknown
 * provenance stays explicitly unknown", because inventing a name from the
 * current catalog would fabricate sale-time evidence on a legally binding
 * credit note.
 *
 * Each fixture seeds the shape a REAL customer DB carries at a point in the
 * chain, then replays everything after it. The seeds are deliberately written
 * as pre-migration state rather than as the rows a later migration produces:
 * letting the migration itself derive the row is what keeps the fixture honest
 * when that migration changes.
 *
 * Adding a tightening means adding a fixture here. That is the point.
 *
 * @module __tests__/migration-replay-nonempty.test
 */

import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import type DatabaseType from 'better-sqlite3';

import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';

const MIGRATIONS = resolve(process.cwd(), 'src/db/migrations');

interface HistoricalFixture {
  /** What a customer DB carries here that an empty one does not. */
  name: string;
  /** Journal index the seed is written at; everything after it is replayed. */
  afterIdx: number;
  /** Why a real database has this shape. */
  because: string;
  seed: (sqlite: DatabaseType.Database) => void;
  /** Asserted on the fully migrated database. */
  survives: (sqlite: DatabaseType.Database) => void;
}

const FIXTURES: HistoricalFixture[] = [
  {
    name: 'a full-ticket return recorded before line snapshots existed',
    // Seeded just before 0052, so 0052's own backfill derives the return line
    // and decides for itself what the snapshots should be.
    afterIdx: 51,
    because:
      'sale_items.product_name_snapshot is nullable and stays NULL for sales written before the ' +
      'snapshot columns existed; 0052 copies it VERBATIM into sale_return_items rather than ' +
      'substituting the catalog name',
    seed: sqlite => {
      sqlite.exec(`
        INSERT INTO tenants (id, name, slug) VALUES ('tenant-legacy', 'Legacy', 'legacy');
        INSERT INTO companies (id, tenant_id, name) VALUES ('company-legacy', 'tenant-legacy', 'Legacy');
        INSERT INTO sites (id, tenant_id, company_id, name)
          VALUES ('site-legacy', 'tenant-legacy', 'company-legacy', 'Central');
        INSERT INTO users (id, tenant_id, name, email, password_hash, role)
          VALUES ('user-legacy', 'tenant-legacy', 'Cashier', 'legacy@example.test', 'unused', 'admin');
        INSERT INTO products (id, tenant_id, name, sku)
          VALUES ('product-legacy', 'tenant-legacy', 'Renamed since', 'SKU-LEGACY');
        -- A completed sale must name its cash session (chk_sales_cash_session_or_draft),
        -- and a returned sale is necessarily completed.
        INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_count_denominations)
          VALUES ('cash-legacy', 'tenant-legacy', 'site-legacy', 'user-legacy', 'Caja 1', '[]');
        INSERT INTO sales (id, tenant_id, sale_number, total, status, created_by, cash_session_id)
          VALUES ('sale-legacy', 'tenant-legacy', 'VTA-LEGACY-1', 10, 'completed', 'user-legacy', 'cash-legacy');
        -- The load-bearing part: both snapshots NULL, as a pre-snapshot sale has.
        INSERT INTO sale_items (id, sale_id, product_id, product_name_snapshot, product_sku_snapshot, quantity, unit_price, total)
          VALUES ('sale-item-legacy', 'sale-legacy', 'product-legacy', NULL, NULL, 1, 10, 10);
        INSERT INTO sale_returns (id, tenant_id, sale_id, refund_amount, created_by)
          VALUES ('sale-return-legacy', 'tenant-legacy', 'sale-legacy', 10, 'user-legacy');
      `);
    },
    survives: sqlite => {
      const row = sqlite
        .prepare(
          'SELECT product_name_snapshot AS name, product_sku_snapshot AS sku ' +
            'FROM sale_return_items WHERE sale_return_id = ?'
        )
        .get('sale-return-legacy') as { name: string | null; sku: string | null } | undefined;
      // The row must exist AND must still say "unknown". A migration that
      // backfilled it with the catalog's current name would pass the replay
      // and quietly fabricate evidence, so assert the value, not just survival.
      expect(row, 'the legacy return line was dropped by the replay').toBeDefined();
      expect(row?.name).toBeNull();
      expect(row?.sku).toBeNull();
    },
  },
  {
    name: 'a sync config row written by the removed desktop channel',
    afterIdx: 96,
    because:
      'any signed-in desktop role could write desktop_sync_config through sync:setConfig, and ' +
      'nothing ever read it; 0098 deletes that key and only that key',
    seed: sqlite => {
      sqlite.exec(`
        INSERT INTO app_settings (key, value, updated_at) VALUES
          ('desktop_sync_config', '{"enabled":true,"endpoint":"https://example.test"}', '2026-11-01T00:00:00.000Z'),
          ('receipt_print_settings', '{"silent":true}', '2026-11-01T00:00:00.000Z'),
          ('sync_last_sync:tenant-legacy', '"2026-11-01T00:00:00.000Z"', '2026-11-01T00:00:00.000Z');
      `);
    },
    survives: sqlite => {
      const keys = sqlite
        .prepare('SELECT key FROM app_settings ORDER BY key')
        .all()
        .map(row => (row as { key: string }).key);
      expect(keys).not.toContain('desktop_sync_config');
      expect(keys).toEqual(
        expect.arrayContaining(['receipt_print_settings', 'sync_last_sync:tenant-legacy'])
      );
    },
  },
  {
    name: 'existing sale_payments referenced by return allocations through 0118 table rebuild',
    afterIdx: 117,
    because:
      '0118 rebuilds sale_payments to add transfer destination label and commission columns with CHECK constraints; populated rows and return allocations must survive intact with zero defaults',
    seed: sqlite => {
      sqlite.exec(`
        INSERT INTO tenants (id, name, slug) VALUES ('t-pay-117', 'Pay117', 'pay-117');
        INSERT INTO companies (id, tenant_id, name) VALUES ('c-pay-117', 't-pay-117', 'Pay117');
        INSERT INTO sites (id, tenant_id, company_id, name)
          VALUES ('s-pay-117', 't-pay-117', 'c-pay-117', 'Central');
        INSERT INTO users (id, tenant_id, name, email, password_hash, role)
          VALUES ('u-pay-117', 't-pay-117', 'Owner', 'pay117@example.test', 'unused', 'admin');
        INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_count_denominations)
          VALUES ('cs-pay-117', 't-pay-117', 's-pay-117', 'u-pay-117', 'Caja 1', '[]');
        INSERT INTO sales (id, tenant_id, sale_number, total, status, created_by, cash_session_id)
          VALUES ('sale-117', 't-pay-117', 'V-117', 100, 'completed', 'u-pay-117', 'cs-pay-117');
        INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, reference)
          VALUES ('sp-117', 't-pay-117', 'sale-117', 'card', 100, 'AUTH-1');
        INSERT INTO sale_returns (id, tenant_id, sale_id, refund_amount, created_by)
          VALUES ('sr-117', 't-pay-117', 'sale-117', 50, 'u-pay-117');
        INSERT INTO sale_return_payment_allocations (id, tenant_id, sale_return_id, sale_payment_id, original_method, destination, amount)
          VALUES ('srpa-117', 't-pay-117', 'sr-117', 'sp-117', 'card', 'external', 50);
      `);
    },
    survives: sqlite => {
      const payment = sqlite
        .prepare(
          'SELECT id, method, amount, transfer_destination_id, transfer_destination_label, fee_rate_pct, fee_amount FROM sale_payments WHERE id = ?'
        )
        .get('sp-117') as Record<string, unknown>;
      expect(payment).toEqual({
        id: 'sp-117',
        method: 'card',
        amount: 100,
        transfer_destination_id: null,
        transfer_destination_label: null,
        fee_rate_pct: 0,
        fee_amount: 0,
      });
      expect(sqlite.prepare('PRAGMA integrity_check').get()).toEqual({ integrity_check: 'ok' });
      expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
      expect(() =>
        sqlite.exec(
          `INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, fee_rate_pct)
           VALUES ('sp-bad-rate', 't-pay-117', 'sale-117', 'card', 10, 101)`
        )
      ).toThrow(/chk_sale_payments_fee_rate/);
      expect(() =>
        sqlite.exec(
          `INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount, transfer_destination_label)
           VALUES ('sp-bad-dest', 't-pay-117', 'sale-117', 'cash', 10, 'Nequi')`
        )
      ).toThrow(/chk_sale_payments_transfer_destination/);
    },
  },
  {
    name: 'credit return allocations and store-credit movements upgraded through 0122 index rules',
    afterIdx: 118,
    because:
      '0122 widens idx_sale_return_allocations_return_payment to include destination and adds idx_store_credit_movements_void_issue so collected credit sales split cleanly without losing duplicate-allocation or duplicate-void-issue guards',
    seed: sqlite => {
      sqlite.exec(`
        INSERT INTO tenants (id, name, slug) VALUES ('t-ret-118', 'Ret118', 'ret-118');
        INSERT INTO companies (id, tenant_id, name) VALUES ('c-ret-118', 't-ret-118', 'Ret118');
        INSERT INTO sites (id, tenant_id, company_id, name)
          VALUES ('s-ret-118', 't-ret-118', 'c-ret-118', 'Principal');
        INSERT INTO users (id, tenant_id, name, email, password_hash, role)
          VALUES ('u-ret-118', 't-ret-118', 'Admin', 'ret118@example.test', 'unused', 'admin');
        INSERT INTO customers (id, tenant_id, name) VALUES ('cust-ret-118', 't-ret-118', 'Cliente 118');
        INSERT INTO cash_sessions (id, tenant_id, site_id, cashier_id, register_name, opening_count_denominations)
          VALUES ('cs-ret-118', 't-ret-118', 's-ret-118', 'u-ret-118', 'Caja 1', '[]');
        INSERT INTO sales (id, tenant_id, sale_number, customer_id, total, status, created_by, cash_session_id)
          VALUES ('sale-118', 't-ret-118', 'V-118', 'cust-ret-118', 40000, 'completed', 'u-ret-118', 'cs-ret-118');
        INSERT INTO sale_payments (id, tenant_id, sale_id, method, amount)
          VALUES ('sp-credit-118', 't-ret-118', 'sale-118', 'credit', 40000);
        INSERT INTO sale_returns (id, tenant_id, sale_id, refund_amount, created_by)
          VALUES ('sr-118', 't-ret-118', 'sale-118', 20000, 'u-ret-118');
        INSERT INTO sale_return_payment_allocations (id, tenant_id, sale_return_id, sale_payment_id, original_method, destination, amount)
          VALUES ('srpa-118-rec', 't-ret-118', 'sr-118', 'sp-credit-118', 'credit', 'receivable', 5000);
      `);
    },
    survives: sqlite => {
      sqlite.exec(`
        INSERT INTO sale_return_payment_allocations (id, tenant_id, sale_return_id, sale_payment_id, original_method, destination, amount)
          VALUES ('srpa-118-sc', 't-ret-118', 'sr-118', 'sp-credit-118', 'credit', 'store_credit', 15000);
      `);
      expect(() =>
        sqlite.exec(`
          INSERT INTO sale_return_payment_allocations (id, tenant_id, sale_return_id, sale_payment_id, original_method, destination, amount)
            VALUES ('srpa-118-dup', 't-ret-118', 'sr-118', 'sp-credit-118', 'credit', 'store_credit', 1000);
        `)
      ).toThrow(/UNIQUE constraint failed/);
      sqlite.exec(`
        INSERT INTO store_credit_accounts (id, tenant_id, customer_id, currency_code, balance)
          VALUES ('sca-118', 't-ret-118', 'cust-ret-118', 'COP', 35000);
        INSERT INTO store_credit_movements (id, tenant_id, account_id, customer_id, sale_return_id, sale_id, kind, amount, balance_after, currency_code, created_by)
          VALUES ('scm-void-1', 't-ret-118', 'sca-118', 'cust-ret-118', NULL, 'sale-118', 'issue', 35000, 35000, 'COP', 'u-ret-118');
      `);
      expect(() =>
        sqlite.exec(`
          INSERT INTO store_credit_movements (id, tenant_id, account_id, customer_id, sale_return_id, sale_id, kind, amount, balance_after, currency_code, created_by)
            VALUES ('scm-void-dup', 't-ret-118', 'sca-118', 'cust-ret-118', NULL, 'sale-118', 'issue', 35000, 70000, 'COP', 'u-ret-118');
        `)
      ).toThrow(/UNIQUE constraint failed/);
      expect(sqlite.prepare('PRAGMA integrity_check').get()).toEqual({ integrity_check: 'ok' });
      expect(sqlite.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
    },
  },
];

let workdir: string | null = null;

afterEach(() => {
  closeDatabase();
  if (workdir) rmSync(workdir, { recursive: true, force: true });
  workdir = null;
});

/** A migrations folder whose journal stops after `afterIdx`. */
function migrationsPrefix(afterIdx: number, baseDir = workdir!): string {
  const prefix = join(baseDir, 'migrations');
  cpSync(MIGRATIONS, prefix, { recursive: true });
  const journalPath = join(prefix, 'meta/_journal.json');
  const journal = JSON.parse(readFileSync(journalPath, 'utf8')) as {
    entries: Array<{ idx: number }>;
  };
  const kept = journal.entries.filter(entry => entry.idx <= afterIdx);
  // Guards the guard: an off-by-one that kept the whole chain would make the
  // replay a no-op and every assertion below vacuous.
  expect(kept.length, 'journal prefix is not shorter than the full chain').toBeLessThan(
    journal.entries.length
  );
  expect(kept).toHaveLength(afterIdx + 1);
  journal.entries = kept;
  writeFileSync(journalPath, JSON.stringify(journal));
  return prefix;
}

function rawClient(): DatabaseType.Database {
  return (getDatabase() as unknown as { $client: DatabaseType.Database }).$client;
}

function quoteSqliteIdentifier(name: string): string {
  return `"${name.replaceAll('"', '""')}"`;
}

interface SchemaObject {
  table: string;
  sql: string | null;
  columns: Array<Record<string, unknown> & { name: string }>;
  foreignKeys?: Array<Record<string, unknown>>;
  unique?: boolean;
  partial?: boolean;
}

const shapes = new Map<number, { objects: Map<string, SchemaObject> }>();

/** The schema an empty database has after replaying the journal through `afterIdx`. */
async function schemaAfter(afterIdx: number): Promise<{ objects: Map<string, SchemaObject> }> {
  const cached = shapes.get(afterIdx);
  if (cached) return cached;
  const dir = mkdtempSync(join(tmpdir(), 'puntovivo-replay-shape-'));
  try {
    await initDatabase({
      dbPath: join(dir, 'shape.db'),
      seedData: false,
      migrationsFolder: migrationsPrefix(afterIdx, dir),
    });
    const sqlite = rawClient();
    const rows = sqlite
      .prepare(
        `SELECT type, name, tbl_name AS tableName, sql FROM sqlite_master
         WHERE name NOT LIKE 'sqlite_%' AND name <> '__drizzle_migrations'`
      )
      .all() as Array<{ type: string; name: string; tableName: string; sql: string | null }>;
    const objects = new Map<string, SchemaObject>();
    for (const row of rows) {
      const object: SchemaObject = { table: row.tableName, sql: row.sql, columns: [] };
      if (row.type === 'table') {
        const quoted = quoteSqliteIdentifier(row.name);
        object.columns = sqlite
          .prepare(`PRAGMA table_xinfo(${quoted})`)
          .all() as SchemaObject['columns'];
        object.foreignKeys = sqlite.prepare(`PRAGMA foreign_key_list(${quoted})`).all() as Array<
          Record<string, unknown>
        >;
      } else if (row.type === 'index') {
        object.columns = sqlite
          .prepare(`PRAGMA index_info(${quoteSqliteIdentifier(row.name)})`)
          .all() as SchemaObject['columns'];
        const listed = sqlite
          .prepare(`PRAGMA index_list(${quoteSqliteIdentifier(row.tableName)})`)
          .all() as Array<{ name: string; unique: number; partial: number }>;
        const entry = listed.find(index => index.name === row.name);
        object.unique = entry?.unique === 1;
        object.partial = entry?.partial === 1;
      }
      objects.set(`${row.type}:${row.name}`, object);
    }
    const shape = { objects };
    shapes.set(afterIdx, shape);
    return shape;
  } finally {
    closeDatabase();
    rmSync(dir, { recursive: true, force: true });
  }
}

describe('migration replay against a non-empty database', () => {
  for (const fixture of FIXTURES) {
    it(`survives ${fixture.name}`, async () => {
      workdir = mkdtempSync(join(tmpdir(), 'puntovivo-replay-'));
      const dbPath = join(workdir, 'history.db');

      await initDatabase({
        dbPath,
        seedData: false,
        migrationsFolder: migrationsPrefix(fixture.afterIdx),
      });
      fixture.seed(rawClient());
      closeDatabase();

      // The rest of the chain, exactly as a customer's upgrade runs it.
      await initDatabase({ dbPath, seedData: false, migrationsFolder: MIGRATIONS });
      fixture.survives(rawClient());
    }, 180_000);
  }

  it('replays 0118 sale_payments rebuild cleanly on a SQLCipher-encrypted populated DB', async () => {
    workdir = mkdtempSync(join(tmpdir(), 'puntovivo-replay-cipher-'));
    const dbPath = join(workdir, 'cipher-118.db');
    const encryptionKey = '0123456789abcdef'.repeat(4);

    await initDatabase({
      dbPath,
      encryptionKey,
      seedData: false,
      migrationsFolder: migrationsPrefix(117),
    });
    const fixture118 = FIXTURES.find(f => f.afterIdx === 117)!;
    fixture118.seed(rawClient());
    closeDatabase();

    await initDatabase({
      dbPath,
      encryptionKey,
      seedData: false,
      migrationsFolder: MIGRATIONS,
    });
    fixture118.survives(rawClient());
  }, 180_000);

  it('adds the proposal inbox without changing existing payment state or inventing reviews', async () => {
    workdir = mkdtempSync(join(tmpdir(), 'puntovivo-payment-upgrade-'));
    const dbPath = join(workdir, 'payments.db');
    await initDatabase({
      dbPath,
      seedData: false,
      migrationsFolder: migrationsPrefix(90),
    });
    rawClient().exec(`
      INSERT INTO tenants (id, name, slug)
        VALUES ('payment-upgrade', 'Payment upgrade', 'payment-upgrade');
      INSERT INTO payment_outbox
        (id, tenant_id, rail_id, kind, status, amount, currency_code, reference,
         provider_transaction_id, payload, attempts, idempotency_key, created_at, updated_at)
      VALUES
        ('unreviewed', 'payment-upgrade', 'wompi', 'charge', 'approved', 123.45, 'COP',
         'POS-awaiting-review', NULL, '{"historical":true}', 2, 'original-attempt-a',
         '2026-09-01T10:00:00.000Z', '2026-09-01T10:01:00.000Z'),
        ('settled', 'payment-upgrade', 'wompi', 'charge', 'settled', 678.90, 'COP',
         'POS-already-settled', 'provider-immutable', '{}', 1, 'original-attempt-b',
         '2026-09-01T11:00:00.000Z', '2026-09-01T11:01:00.000Z');
    `);
    const paymentsBefore = rawClient().prepare('SELECT * FROM payment_outbox ORDER BY id').all();
    expect(
      rawClient()
        .prepare("SELECT name FROM sqlite_master WHERE name = 'payment_reconciliation_proposals'")
        .get()
    ).toBeUndefined();
    closeDatabase();

    // Replay the real journal, then reopen it again: an upgrade must neither
    // settle historical rows nor manufacture a human decision on restart.
    for (let boot = 0; boot < 2; boot += 1) {
      await initDatabase({ dbPath, seedData: false, migrationsFolder: MIGRATIONS });
      expect(rawClient().prepare('SELECT * FROM payment_outbox ORDER BY id').all()).toEqual(
        paymentsBefore
      );
      expect(rawClient().prepare('SELECT * FROM payment_reconciliation_proposals').all()).toEqual(
        []
      );
      expect(rawClient().prepare('PRAGMA foreign_key_check').all()).toEqual([]);
      closeDatabase();
    }
  }, 180_000);

  it.each([90, 91, 92])(
    'preserves historical AI calls and payment evidence when upgrading from journal index %i',
    async afterIdx => {
      workdir = mkdtempSync(join(tmpdir(), 'puntovivo-ai-scope-upgrade-'));
      const dbPath = join(workdir, 'scope.db');
      await initDatabase({
        dbPath,
        seedData: false,
        migrationsFolder: migrationsPrefix(afterIdx),
      });
      rawClient().exec(`
        INSERT INTO tenants (id, name, slug) VALUES ('scope-upgrade', 'Scope upgrade', 'scope-upgrade');
        INSERT INTO companies (id, tenant_id, name) VALUES ('scope-company', 'scope-upgrade', 'Scope');
        INSERT INTO sites (id, tenant_id, company_id, name)
          VALUES ('scope-site', 'scope-upgrade', 'scope-company', 'Original site');
        INSERT INTO ai_audit_log
          (id, tenant_id, site_id, feature, provider_id, model_id, input_tokens, output_tokens,
           cost_usd, duration_ms, error_code, created_at)
          VALUES ('historical-call', 'scope-upgrade', 'scope-site', 'copilot', 'ollama', 'local',
            12, 7, 0.0123, 45, NULL, '2026-09-01T10:00:00.000Z');
        INSERT INTO payment_outbox
          (id, tenant_id, rail_id, kind, status, amount, currency_code, reference,
           payload, attempts, idempotency_key, created_at, updated_at)
          VALUES ('scope-payment', 'scope-upgrade', 'wompi', 'charge', 'approved', 123.45,
            'COP', 'Unchanged evidence', '{}', 0, 'scope-payment-original',
            '2026-09-01T10:00:00.000Z', '2026-09-01T10:00:00.000Z');
      `);
      if (afterIdx >= 92) {
        rawClient().exec(`UPDATE ai_audit_log SET scope_site_ids = '["scope-site"]'`);
      }
      const auditBefore = rawClient().prepare('SELECT * FROM ai_audit_log').get() as Record<
        string,
        unknown
      >;
      const paymentBefore = rawClient().prepare('SELECT * FROM payment_outbox').all();
      closeDatabase();

      for (let boot = 0; boot < 2; boot += 1) {
        await initDatabase({ dbPath, seedData: false, migrationsFolder: MIGRATIONS });
        expect(rawClient().prepare('SELECT * FROM ai_audit_log').get()).toEqual({
          ...auditBefore,
          scope_site_ids: auditBefore.scope_site_ids ?? null,
        });
        expect(rawClient().prepare('SELECT * FROM payment_outbox').all()).toEqual(paymentBefore);
        expect(rawClient().prepare('SELECT * FROM payment_reconciliation_proposals').all()).toEqual(
          []
        );
        const reservations = rawClient().prepare('SELECT * FROM ai_budget_reservations').all();
        if (boot === 0) {
          expect(reservations).toEqual([]);
          rawClient().exec(`INSERT INTO ai_budget_reservations
            (id, tenant_id, month_start, state, created_at)
            VALUES ('upgrade-pending', 'scope-upgrade', '2026-09-01T00:00:00.000Z',
              'pending', '2026-09-30T23:59:59.000Z')`);
        } else {
          expect(reservations).toEqual([
            {
              id: 'upgrade-pending',
              tenant_id: 'scope-upgrade',
              month_start: '2026-09-01T00:00:00.000Z',
              state: 'pending',
              audit_log_id: null,
              created_at: '2026-09-30T23:59:59.000Z',
            },
          ]);
        }
        expect(rawClient().prepare('PRAGMA integrity_check').get()).toEqual({
          integrity_check: 'ok',
        });
        expect(rawClient().prepare('PRAGMA foreign_key_check').all()).toEqual([]);
        closeDatabase();
      }
    },
    180_000
  );

  it('extends payment history with only the analytics scope column at 0092', async () => {
    const previous = await schemaAfter(91);
    const current = await schemaAfter(92);
    expect(previous.objects.has('table:payment_reconciliation_proposals')).toBe(true);
    expect([...current.objects.keys()].sort()).toEqual([...previous.objects.keys()].sort());
    for (const [name, shape] of previous.objects) {
      if (name !== 'table:ai_audit_log') expect(current.objects.get(name), name).toEqual(shape);
    }
    const beforeTable = previous.objects.get('table:ai_audit_log')!;
    const afterTable = current.objects.get('table:ai_audit_log')!;
    const before = beforeTable.columns;
    const after = afterTable.columns;
    expect(before.map(column => column.name)).not.toContain('scope_site_ids');
    expect(after.slice(0, before.length)).toEqual(before);
    expect(after.slice(before.length)).toEqual([
      expect.objectContaining({
        name: 'scope_site_ids',
        type: 'TEXT',
        notnull: 0,
        dflt_value: null,
        pk: 0,
      }),
    ]);
    expect(afterTable.foreignKeys).toEqual(beforeTable.foreignKeys);
    const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8')) as {
      entries: Array<{ idx: number; tag: string; when: number }>;
    };
    const entry91 = journal.entries.find(entry => entry.idx === 91);
    const entry92 = journal.entries.find(entry => entry.idx === 92);
    expect(entry91?.tag).toBe('0091_puzzling_sunfire');
    expect(entry92?.tag).toBe('0092_ai_copilot_scope_sites');
    expect(journal.entries.map(entry => entry.idx)).toEqual(
      journal.entries.map((_entry, index) => index)
    );
    expect(new Set(journal.entries.map(entry => entry.tag)).size).toBe(journal.entries.length);
    expect(entry92!.when).toBeGreaterThan(entry91!.when);
  }, 180_000);

  it('extends analytics scope and payment history with only the budget reservation table at 0093', async () => {
    const previous = await schemaAfter(92);
    const current = await schemaAfter(93);
    expect(previous.objects.has('table:payment_reconciliation_proposals')).toBe(true);
    expect(
      previous.objects.get('table:ai_audit_log')!.columns.map(column => column.name)
    ).toContain('scope_site_ids');
    const added = [...current.objects.keys()].filter(name => !previous.objects.has(name)).sort();
    expect(added).toEqual([
      'index:idx_ai_budget_reservations_tenant_month',
      'table:ai_budget_reservations',
    ]);
    for (const [name, shape] of previous.objects) {
      expect(current.objects.get(name), name).toEqual(shape);
    }
    expect(
      current.objects.get('table:ai_budget_reservations')!.columns.map(column => column.name)
    ).toContain('audit_log_id');
    expect(current.objects.get('index:idx_ai_budget_reservations_tenant_month')).toMatchObject({
      table: 'ai_budget_reservations',
      unique: true,
      partial: false,
      columns: [{ name: 'tenant_id' }, { name: 'month_start' }],
    });
    const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8')) as {
      entries: Array<{ idx: number; tag: string; when: number }>;
    };
    const entry92 = journal.entries.find(entry => entry.idx === 92);
    const entry93 = journal.entries.find(entry => entry.idx === 93);
    expect(entry93).toMatchObject({ idx: 93, tag: '0093_ai_budget_reservations' });
    expect(entry93!.when).toBeGreaterThan(entry92!.when);
  }, 180_000);

  it('declares a fixture for every point the chain is seeded at', () => {
    // A fixture pinned past the end of the journal would silently replay
    // nothing at all.
    const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8')) as {
      entries: Array<{ idx: number; tag: string }>;
    };
    const lastIdx = Math.max(...journal.entries.map(entry => entry.idx));
    expect(FIXTURES.length).toBeGreaterThan(0);
    for (const fixture of FIXTURES) {
      expect(fixture.afterIdx, fixture.name).toBeLessThan(lastIdx);
      expect(fixture.because.length, `${fixture.name} needs a reason`).toBeGreaterThan(40);
    }
  });
});
