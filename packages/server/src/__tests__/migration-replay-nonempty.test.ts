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
    name: 'existing sale_payments referenced by return allocations through 0117 table rebuild',
    afterIdx: 116,
    because:
      '0117 rebuilds sale_payments to add transfer destination snapshot and commission columns with CHECK constraints; populated rows and return allocations must survive intact with zero defaults',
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
];

let workdir: string | null = null;

afterEach(() => {
  closeDatabase();
  if (workdir) rmSync(workdir, { recursive: true, force: true });
  workdir = null;
});

/** A migrations folder whose journal stops after `afterIdx`. */
function migrationsPrefix(afterIdx: number): string {
  const prefix = join(workdir!, 'migrations');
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

  it('replays 0117 sale_payments rebuild cleanly on a SQLCipher-encrypted populated DB', async () => {
    workdir = mkdtempSync(join(tmpdir(), 'puntovivo-replay-cipher-'));
    const dbPath = join(workdir, 'cipher-117.db');
    const encryptionKey = '0123456789abcdef'.repeat(4);

    await initDatabase({
      dbPath,
      encryptionKey,
      seedData: false,
      migrationsFolder: migrationsPrefix(116),
    });
    const fixture117 = FIXTURES.find(f => f.afterIdx === 116)!;
    fixture117.seed(rawClient());
    closeDatabase();

    await initDatabase({
      dbPath,
      encryptionKey,
      seedData: false,
      migrationsFolder: MIGRATIONS,
    });
    fixture117.survives(rawClient());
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

  it('extends the payment snapshot rather than replacing its migration with analytics scope', () => {
    const previous = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/0091_snapshot.json'), 'utf8'));
    const current = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/0092_snapshot.json'), 'utf8'));
    expect(current.prevId).toBe(previous.id);
    expect(previous.tables.payment_reconciliation_proposals).toBeDefined();
    expect(Object.keys(current.tables).sort()).toEqual(Object.keys(previous.tables).sort());
    for (const [name, table] of Object.entries(previous.tables)) {
      if (name !== 'ai_audit_log') expect(current.tables[name]).toEqual(table);
    }
    expect(current.tables.payment_reconciliation_proposals).toEqual(
      previous.tables.payment_reconciliation_proposals
    );
    expect(current.tables.ai_audit_log.columns.scope_site_ids).toMatchObject({
      name: 'scope_site_ids',
      type: 'text',
      notNull: false,
    });
    expect(previous.tables.ai_audit_log.columns).not.toHaveProperty('scope_site_ids');
    const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8')) as {
      entries: Array<{ idx: number; tag: string; when: number }>;
    };
    expect(journal.entries[91]?.tag).toBe('0091_puzzling_sunfire');
    expect(journal.entries[92]?.tag).toBe('0092_ai_copilot_scope_sites');
    expect(journal.entries.map(entry => entry.idx)).toEqual(
      journal.entries.map((_entry, index) => index)
    );
    expect(new Set(journal.entries.map(entry => entry.tag)).size).toBe(journal.entries.length);
    expect(journal.entries[92]!.when).toBeGreaterThan(journal.entries[91]!.when);
  });

  it('extends analytics scope and payment history with only the budget reservation table', () => {
    const previous = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/0092_snapshot.json'), 'utf8'));
    const current = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/0093_snapshot.json'), 'utf8'));
    expect(current.prevId).toBe(previous.id);
    expect(previous.tables.payment_reconciliation_proposals).toBeDefined();
    expect(previous.tables.ai_audit_log.columns.scope_site_ids).toBeDefined();
    expect(Object.keys(current.tables).sort()).toEqual(
      [...Object.keys(previous.tables), 'ai_budget_reservations'].sort()
    );
    for (const [name, table] of Object.entries(previous.tables)) {
      expect(current.tables[name], name).toEqual(table);
    }
    expect(current.tables.ai_budget_reservations.columns).toHaveProperty('audit_log_id');
    expect(
      current.tables.ai_budget_reservations.indexes.idx_ai_budget_reservations_tenant_month
    ).toMatchObject({ isUnique: true, columns: ['tenant_id', 'month_start'] });
    const journal = JSON.parse(readFileSync(join(MIGRATIONS, 'meta/_journal.json'), 'utf8'));
    expect(journal.entries[93]).toMatchObject({ idx: 93, tag: '0093_ai_budget_reservations' });
    expect(journal.entries[93].when).toBeGreaterThan(journal.entries[92].when);
  });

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
