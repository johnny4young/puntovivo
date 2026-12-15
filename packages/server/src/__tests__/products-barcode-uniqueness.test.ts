import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import type Database from 'better-sqlite3';
import { asc, eq, sql } from 'drizzle-orm';
import { describe, expect, it } from 'vitest';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';
import { syncOutbox } from '../db/schema.js';
import { createServer } from '../index.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';
import {
  configureAuditAnchor,
  configureAuditAnchorKey,
  type AuditAnchorStore,
  type AuditAnchorStoredTenantEnvelope,
} from '../services/audit-anchor.js';
import { listAuditLogs, verifyAuditChain, writeAuditLog } from '../services/audit-logs.js';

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
    INSERT INTO users (id, tenant_id, email, name, password_hash, role, is_active, created_at) VALUES
      ('cashier-1', 'tenant-1', 'cashier@t1', 'Cashier', 'x', 'cashier', 1, '2026-01-01T00:00:00.000Z'),
      ('former-admin-1', 'tenant-1', 'former@t1', 'Former', 'x', 'admin', 0, '2026-01-01T00:00:00.000Z'),
      ('admin-1', 'tenant-1', 'admin@t1', 'Admin', 'x', 'admin', 1, '2026-01-02T00:00:00.000Z'),
      ('admin-2', 'tenant-2', 'admin@t2', 'Admin', 'x', 'admin', 1, '2026-01-01T00:00:00.000Z');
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
  insertProduct.run('prod-t2-dup', 'tenant-2', 'Tenant 2 duplicate', 'SKU-T2D', 'DUP-01', 1);
  insertProduct.run('prod-trim', 'tenant-1', 'Trimmed only', 'SKU-TR', ' SOLO-01 ', 1);
  insertProduct.run('prod-clean', 'tenant-1', 'Untouched', 'SKU-C', 'CLEAN-01', 1);
  // A padded code never scans, so it must not take the code from a package that does.
  insertProduct.run('prod-padded-case', 'tenant-1', 'Padded case code', 'SKU-PC', 'CASE-01 ', 1);
  insertProduct.run('prod-case', 'tenant-1', 'Sold by case', 'SKU-CA', null, 1);
  insertProduct.run('prod-padded-own', 'tenant-1', 'Padded rival', 'SKU-PO', 'OWN-01 ', 1);
  insertProduct.run('prod-own', 'tenant-1', 'Own base code', 'SKU-O', 'OWN-01 ', 1);
  sqlite.exec(`
    UPDATE products SET version = 4, sync_version = 7, sync_status = 'synced', updated_at = '2026-01-01T00:00:00.000Z';
    UPDATE products SET sync_version = NULL WHERE id = 'prod-nbsp';
  `);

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
  insertPackaging.run('uxp-scans-case', 'prod-case', 'unit-b', 12, 0, 'CASE-01');
  // The own base presentation may repeat the product code, and it wins the scan over another case.
  insertPackaging.run('uxp-own-base', 'prod-own', 'unit-b', 1, 1, 'OWN-01');
  insertPackaging.run('uxp-own-loser', 'prod-case', 'unit-a', 6, 0, 'OWN-01');
  sqlite.exec("UPDATE unit_x_product SET updated_at = '2026-01-01T00:00:00.000Z'");
}

const BUMPED = { version: 5, sync_version: 8, sync_status: 'pending', updated: 1 };
const UNTOUCHED = { version: 4, sync_version: 7, sync_status: 'synced', updated: 0 };

function clearedRow(
  kind: 'product' | 'packaging',
  id: string,
  row: {
    tenantId?: string;
    actorId?: string;
    productId: string;
    name: string;
    barcode: string;
    unitId?: string;
  }
) {
  return {
    id: `${TARGET_TAG}:${kind}:${id}`,
    tenantId: row.tenantId ?? 'tenant-1',
    actorId: row.actorId ?? 'admin-1',
    action: 'product.update',
    resourceType: 'product',
    resourceId: row.productId,
    before: { barcode: row.barcode },
    after: { barcode: null },
    metadata: {
      name: row.name,
      source: 'migration',
      migration: TARGET_TAG,
      reason: 'duplicate_active_barcode',
      ...(kind === 'packaging' ? { packagingId: id, unitId: row.unitId } : {}),
    },
  };
}

const CLEARED_ROWS = [
  clearedRow('packaging', 'uxp-case', {
    productId: 'prod-a-later',
    name: 'Later duplicate',
    barcode: 'PACK-DUP',
    unitId: 'unit-b',
  }),
  clearedRow('packaging', 'uxp-own-loser', {
    productId: 'prod-case',
    name: 'Sold by case',
    barcode: 'OWN-01',
    unitId: 'unit-a',
  }),
  clearedRow('packaging', 'uxp-shadowed', {
    productId: 'prod-a-later',
    name: 'Later duplicate',
    barcode: 'DUP-01',
    unitId: 'unit-a',
  }),
  clearedRow('product', 'prod-a-later', {
    productId: 'prod-a-later',
    name: 'Later duplicate',
    barcode: 'DUP-01',
  }),
  clearedRow('product', 'prod-nbsp', {
    productId: 'prod-nbsp',
    name: 'Unicode padded',
    barcode: 'DUP-01\u00a0\t',
  }),
  clearedRow('product', 'prod-padded', {
    productId: 'prod-padded',
    name: 'Padded duplicate',
    barcode: '  DUP-01  ',
  }),
  clearedRow('product', 'prod-padded-case', {
    productId: 'prod-padded-case',
    name: 'Padded case code',
    barcode: 'CASE-01 ',
  }),
  clearedRow('product', 'prod-padded-own', {
    productId: 'prod-padded-own',
    name: 'Padded rival',
    barcode: 'OWN-01 ',
  }),
  clearedRow('product', 'prod-t2-dup', {
    tenantId: 'tenant-2',
    actorId: 'admin-2',
    productId: 'prod-t2-dup',
    name: 'Tenant 2 duplicate',
    barcode: 'DUP-01',
  }),
];

function migrationAuditRows() {
  return ['tenant-1', 'tenant-2']
    .flatMap(tenantId =>
      listAuditLogs(getDatabase(), tenantId, { action: 'product.update' }).map(entry => ({
        id: entry.id,
        tenantId,
        actorId: entry.actorId,
        action: entry.action,
        resourceType: entry.resourceType,
        resourceId: entry.resourceId,
        before: entry.before,
        after: entry.after,
        metadata: entry.metadata,
      }))
    )
    .sort((a, b) => a.id.localeCompare(b.id));
}

/** Runs the case against a populated database that stops right before the target migration. */
async function withPopulatedPreviousVersion(
  encrypted: boolean,
  run: (options: { dbPath: string; seedData: false; encryptionKey?: string }) => Promise<void>,
  anchor?: { source: string; store: AuditAnchorStore }
) {
  const dir = mkdtempSync(join(tmpdir(), 'pv-barcode-upgrade-'));
  const prefix = join(dir, 'migrations');
  const options = {
    dbPath: join(dir, 'history.db'),
    seedData: false as const,
    ...(encrypted ? { encryptionKey: 'ab'.repeat(32) } : {}),
  };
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

    await initDatabase({ ...options, migrationsFolder: prefix });
    seedDuplicateBarcodes(client());
    // Tenant 1 already has a live audit chain; tenant 2 has none yet.
    configureAuditAnchor(anchor ?? { source: options.encryptionKey });
    getDatabase().transaction(tx =>
      writeAuditLog({
        tx,
        tenantId: 'tenant-1',
        actorId: 'admin-1',
        action: 'product.create',
        resourceType: 'product',
        resourceId: 'prod-clean',
      })
    );
    await run(options);
  } finally {
    configureAuditAnchorKey(undefined);
    closeDatabase();
    rmSync(dir, { recursive: true, force: true });
  }
}

/** A row shaped exactly like a migration row, written by someone with database access. */
type ForgedRow = Record<string, string | null>;

/** Plants a row shaped like a migration row; with pending, also its pending copy. */
function forgeClearedRow(productId: string, pending = false, overrides: ForgedRow = {}) {
  const row: ForgedRow = {
    id: `${TARGET_TAG}:product:${productId}`,
    tenant_id: 'tenant-1',
    actor_id: 'admin-1',
    action: 'product.update',
    resource_type: 'product',
    resource_id: productId,
    before: '{"barcode":"FORGED"}',
    after: '{"barcode":null}',
    metadata: JSON.stringify({
      name: 'Untouched',
      source: 'migration',
      migration: TARGET_TAG,
      reason: 'duplicate_active_barcode',
    }),
    created_at: '2999-01-01T00:00:00.000Z',
    ...overrides,
  };
  const insert = (table: string, columns: string[]) =>
    client()
      .prepare(
        `INSERT INTO ${table} (${columns.join(', ')}) VALUES (${columns.map(() => '?').join(', ')})`
      )
      .run(...columns.map(column => row[column] ?? null));
  insert('audit_logs', Object.keys(row));
  if (pending) {
    insert('pending_audit_chain_rows', PENDING_COLUMNS);
  }
  return row.id;
}

const PENDING_COLUMNS = [
  'id',
  'tenant_id',
  'actor_id',
  'action',
  'resource_type',
  'resource_id',
  'before',
  'after',
  'metadata',
  'created_at',
];

function unchainedIds() {
  return client()
    .prepare('SELECT id FROM audit_logs WHERE chain_hash IS NULL ORDER BY id')
    .pluck()
    .all();
}

function pendingCounts() {
  const count = (table: string) =>
    client().prepare(`SELECT COUNT(*) FROM ${table}`).pluck().get() as number;
  return { audit: count('pending_audit_chain_rows'), products: count('pending_product_sync') };
}

function productSyncEvents() {
  return getDatabase()
    .select({ id: syncOutbox.entityId })
    .from(syncOutbox)
    .where(eq(syncOutbox.entityType, 'products'))
    .all();
}

const CHAIN_BROKEN = { valid: false, reason: 'unchained-after-adoption' };

for (const encrypted of [false, true]) {
  describe(`${TARGET_TAG} upgrade (encrypted=${encrypted})`, () => {
    it('boots a populated N-1 database, keeps one owner per barcode and enforces uniqueness', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        let server = await createServer({ verbose: false, ...options });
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
          'prod-t2-dup': null,
          'prod-trim': 'SOLO-01',
          'prod-clean': 'CLEAN-01',
          'prod-padded-case': null,
          'prod-case': null,
          'prod-padded-own': null,
          'prod-own': 'OWN-01',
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
          'uxp-scans-case': 'CASE-01',
          'uxp-own-base': 'OWN-01',
          'uxp-own-loser': null,
        });

        expect(migrationAuditRows()).toEqual(CLEARED_ROWS);
        expect(
          Object.fromEntries(
            (
              sqlite
                .prepare(
                  "SELECT id, version, sync_version, sync_status, updated_at > '2026-01-01T00:00:00.000Z' AS updated FROM products"
                )
                .all() as Array<{ id: string }>
            ).map(({ id, ...state }) => [id, state])
          )
        ).toEqual({
          'prod-z-scans': UNTOUCHED,
          'prod-a-later': BUMPED,
          'prod-padded': BUMPED,
          'prod-nbsp': { ...BUMPED, sync_version: 1 },
          'prod-deleted': UNTOUCHED,
          'prod-retired': UNTOUCHED,
          'prod-blank': BUMPED,
          'prod-t2': UNTOUCHED,
          'prod-t2-dup': BUMPED,
          'prod-trim': BUMPED,
          'prod-clean': UNTOUCHED,
          'prod-padded-case': BUMPED,
          'prod-case': BUMPED,
          'prod-padded-own': BUMPED,
          'prod-own': BUMPED,
        });
        expect(
          sqlite
            .prepare(
              "SELECT id FROM unit_x_product WHERE updated_at > '2026-01-01T00:00:00.000Z' ORDER BY id"
            )
            .pluck()
            .all()
        ).toEqual(['uxp-case', 'uxp-own-loser', 'uxp-shadowed']);

        const insert = sqlite.prepare(
          "INSERT INTO products (id, tenant_id, name, sku, barcode, is_active) VALUES (?, 'tenant-1', ?, ?, 'DUP-01', ?)"
        );
        expect(() => insert.run('prod-new', 'New', 'SKU-NEW', 1)).toThrow(
          /UNIQUE constraint failed/i
        );
        expect(() => insert.run('prod-new-off', 'New off', 'SKU-NEW-OFF', 0)).not.toThrow();

        // Migration SQL cannot hash, so the boot that migrates links these rows into the audit chain.
        for (let boot = 0; boot < 2; boot += 1) {
          expect(migrationAuditRows()).toEqual(CLEARED_ROWS);
          expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject({
            valid: true,
            checkedCount: 10,
            unchainedCount: 0,
            anchored: encrypted,
          });
          expect(await verifyAuditChain(getDatabase(), 'tenant-2')).toMatchObject({
            valid: true,
            checkedCount: 2,
            unchainedCount: 0,
          });
          await server.close();
          server = await createServer({ verbose: false, ...options });
        }
        await server.close();
      });
    });

    it('never chains a forged row, planted before or after the upgrade', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        forgeClearedRow('prod-clean');
        closeDatabase();

        let server = await createServer({ verbose: false, ...options });
        expect(unchainedIds()).toEqual([`${TARGET_TAG}:product:prod-clean`]);
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject(CHAIN_BROKEN);
        client().prepare('DELETE FROM audit_logs WHERE chain_hash IS NULL').run();
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject({ valid: true });

        // A pending copy added after the finish is never accepted, even without its record.
        forgeClearedRow('prod-z-scans', true);
        client().prepare("DELETE FROM app_settings WHERE key LIKE 'migration:0125%'").run();
        await server.close();
        server = await createServer({ verbose: false, ...options });
        expect(unchainedIds()).toEqual([`${TARGET_TAG}:product:prod-z-scans`]);
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject(CHAIN_BROKEN);
        await server.close();
      });
    });

    it('keeps the finish provable when the migration cleared nothing', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        client().exec(
          'UPDATE products SET barcode = NULL; UPDATE unit_x_product SET barcode = NULL;'
        );
        closeDatabase();
        let server = await createServer({ verbose: false, ...options });
        expect(
          client()
            .prepare(
              "SELECT tenant_id FROM audit_logs WHERE action = 'data_migration.finished' AND chain_hash IS NOT NULL ORDER BY tenant_id"
            )
            .pluck()
            .all()
        ).toEqual(['tenant-1', 'tenant-2']);
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject({ valid: true });

        client().prepare("DELETE FROM app_settings WHERE key LIKE 'migration:0125%'").run();
        const forged = forgeClearedRow('prod-clean', true);
        await server.close();
        server = await createServer({ verbose: false, ...options });
        expect(unchainedIds()).toEqual([forged]);
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject(CHAIN_BROKEN);
        await server.close();
      });
    });

    it('keeps the finish provable for an installation set up after it', async () => {
      const dir = mkdtempSync(join(tmpdir(), 'pv-barcode-fresh-'));
      const options = {
        dbPath: join(dir, 'fresh.db'),
        seedData: false as const,
        verbose: false,
        ...(encrypted ? { encryptionKey: 'ab'.repeat(32) } : {}),
      };
      try {
        let server = await createServer(options);
        await server.app.installationSetup.complete({
          ownerName: 'New Owner',
          email: 'owner@example.com',
          password: 'StrongOwnerPassword42!',
          businessName: 'Everyday Retail',
          siteName: 'Main Store',
          countryCode: 'CO',
          presetId: 'retail',
          token: server.getSetupToken()!,
        });
        const owner = client()
          .prepare("SELECT id, tenant_id AS tenantId FROM users WHERE role = 'admin'")
          .get() as { id: string; tenantId: string };
        client().prepare("DELETE FROM app_settings WHERE key LIKE 'migration:0125%'").run();
        const forged = forgeClearedRow('prod-x', true, {
          tenant_id: owner.tenantId,
          actor_id: owner.id,
        });
        await server.close();

        server = await createServer(options);
        expect(unchainedIds()).toEqual([forged]);
        expect(await verifyAuditChain(getDatabase(), owner.tenantId)).toMatchObject(CHAIN_BROKEN);
        await server.close();
      } finally {
        closeDatabase();
        rmSync(dir, { recursive: true, force: true });
      }
    });

    it('chains nothing for a tenant whose finish entry was planted', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        forgeClearedRow('planted', false, {
          id: `${TARGET_TAG}:finished:tenant-1`,
          action: 'data_migration.finished',
          resource_type: 'tenant',
          resource_id: 'tenant-1',
        });
        closeDatabase();
        const server = await createServer({ verbose: false, ...options });
        const cleared = CLEARED_ROWS.filter(row => row.tenantId === 'tenant-1').map(row => row.id);
        expect(unchainedIds()).toEqual([...cleared, `${TARGET_TAG}:finished:tenant-1`].sort());
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject(CHAIN_BROKEN);
        expect(await verifyAuditChain(getDatabase(), 'tenant-2')).toMatchObject({ valid: true });
        expect(pendingCounts()).toEqual({ audit: 0, products: 0 });
        const proof = client()
          .prepare(
            "SELECT metadata FROM audit_logs WHERE tenant_id = 'tenant-1' AND action = 'data_migration.finished' AND chain_hash IS NOT NULL"
          )
          .pluck()
          .all() as string[];
        expect(proof.map(metadata => JSON.parse(metadata).tamperedIds)).toEqual([
          [`${TARGET_TAG}:finished:tenant-1`],
        ]);

        // Removing the planted row and the settings record still reopens nothing.
        client().prepare('DELETE FROM audit_logs WHERE chain_hash IS NULL').run();
        client().prepare("DELETE FROM app_settings WHERE key LIKE 'migration:0125%'").run();
        const forged = forgeClearedRow('prod-clean', true);
        await server.close();
        const again = await createServer({ verbose: false, ...options });
        expect(unchainedIds()).toEqual([forged]);
        await again.close();
      });
    });

    it('writes a real finish entry over a planted one that looks chained', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        const planted = forgeClearedRow('planted', false, {
          id: `${TARGET_TAG}:finished:tenant-1`,
          action: 'data_migration.finished',
          resource_type: 'tenant',
          resource_id: 'tenant-1',
          created_at: '2026-06-01T00:00:00.000Z',
          chain_hash: 'f'.repeat(64),
        });
        closeDatabase();
        const server = await createServer({ verbose: false, ...options });
        const proofs = client()
          .prepare(
            "SELECT tenant_id AS tenantId, metadata FROM audit_logs WHERE action = 'data_migration.finished' AND id != ? ORDER BY tenant_id"
          )
          .all(planted) as Array<{ tenantId: string; metadata: string }>;
        expect(proofs.map(row => [row.tenantId, JSON.parse(row.metadata).tamperedIds])).toEqual([
          ['tenant-1', [planted]],
          ['tenant-2', undefined],
        ]);
        expect(unchainedIds()).toEqual(CLEARED_ROWS.map(row => row.id).sort());
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject({ valid: false });
        await server.close();
      });
    });

    it('chains only pending rows with the exact shape the migration writes', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        await initDatabase(options);
        const metadata = (reason: string) =>
          JSON.stringify({ source: 'migration', migration: TARGET_TAG, reason });
        const forged = [
          forgeClearedRow('prod-clean', true, { id: 'other_migration:product:prod-clean' }),
          forgeClearedRow('f-action', true, { action: 'product.delete' }),
          forgeClearedRow('f-type', true, { resource_type: 'customer' }),
          forgeClearedRow('f-reason', true, { metadata: metadata('other') }),
          forgeClearedRow('f-operation', true, { operation_id: 'op-1' }),
          forgeClearedRow('f-redacted', true, { redacted_at: '2999-01-01T00:00:00.000Z' }),
          forgeClearedRow('f-content', true, { content_hash: 'x' }),
          forgeClearedRow('f-prev', true, { prev_hash: 'x' }),
          forgeClearedRow('f-after', true, { after: '{"barcode":"X"}' }),
          forgeClearedRow('f-before-keys', true, { before: '{"barcode":"X","price":1}' }),
          forgeClearedRow('f-before-type', true, { before: '{"barcode":1}' }),
          forgeClearedRow('f-suffix', true, { resource_id: 'prod-clean' }),
          forgeClearedRow('f-packaging', true, { id: `${TARGET_TAG}:packaging:f-packaging` }),
        ];
        closeDatabase();
        const server = await createServer({ verbose: false, ...options });
        expect(unchainedIds()).toEqual([...forged].sort());
        expect(pendingCounts()).toEqual({ audit: 0, products: 0 });
        await server.close();
      });
    });

    it('leaves a row unchained when it no longer matches what the migration wrote', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        await initDatabase(options);
        const edited = `${TARGET_TAG}:product:prod-a-later`;
        client()
          .prepare('UPDATE audit_logs SET before = ? WHERE id = ?')
          .run('{"barcode":"EDITED"}', edited);
        closeDatabase();
        const server = await createServer({ verbose: false, ...options });
        expect(unchainedIds()).toEqual([edited]);
        expect(pendingCounts()).toEqual({ audit: 0, products: 0 });
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject(CHAIN_BROKEN);
        await server.close();
      });
    });

    it('finishes the pending work on a later boot after startup failures', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        await expect(
          createServer({ verbose: false, ...options, auditAnchorKey: 'f'.repeat(64) })
        ).rejects.toThrow('AUDIT_CHAIN_HEAD_UNTRUSTED');
        await expect(
          createServer({ verbose: false, ...options, pharmacyEvidenceKey: 'weak' })
        ).rejects.toThrow();

        // The finisher itself fails: the boot goes on and nothing is half done.
        await initDatabase({ ...options, runMigrations: false });
        client().exec(
          "CREATE TRIGGER fail_sync BEFORE INSERT ON sync_outbox BEGIN SELECT RAISE(ABORT, 'disk full'); END"
        );
        closeDatabase();
        let server = await createServer({ verbose: false, ...options });
        expect(pendingCounts()).toEqual({ audit: 9, products: 10 });
        expect(unchainedIds()).toEqual(CLEARED_ROWS.map(row => row.id));
        expect(productSyncEvents()).toEqual([]);
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject(CHAIN_BROKEN);
        client().exec('DROP TRIGGER fail_sync');
        await server.close();

        server = await createServer({ verbose: false, ...options });
        expect(pendingCounts()).toEqual({ audit: 0, products: 0 });
        expect(unchainedIds()).toEqual([]);
        expect(productSyncEvents()).toHaveLength(10);
        expect(migrationAuditRows()).toEqual(CLEARED_ROWS);
        expect(await verifyAuditChain(getDatabase(), 'tenant-1')).toMatchObject({ valid: true });
        await server.close();
      });
    });

    it('finishes on the next server boot when another runner applied the migration', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        // The path seed:dev takes: initDatabase migrates and the process ends.
        await initDatabase(options);
        expect(pendingCounts()).toEqual({ audit: 9, products: 10 });
        closeDatabase();

        const server = await createServer({ verbose: false, ...options });
        expect(pendingCounts()).toEqual({ audit: 0, products: 0 });
        expect(unchainedIds()).toEqual([]);
        expect(productSyncEvents()).toHaveLength(10);
        for (const tenantId of ['tenant-1', 'tenant-2']) {
          expect(await verifyAuditChain(getDatabase(), tenantId)).toMatchObject({ valid: true });
        }
        await server.close();
      });
    });

    it('moves the external anchor a fixed number of times per tenant, whatever the number of rows', async () => {
      const envelopes = new Map<string, AuditAnchorStoredTenantEnvelope>();
      let longestPending = 0;
      const anchor = {
        source: 'a'.repeat(64),
        store: {
          read: (tenantId: string) => envelopes.get(tenantId) ?? null,
          write: (tenantId: string, envelope: AuditAnchorStoredTenantEnvelope) => {
            envelopes.set(tenantId, structuredClone(envelope));
            if (Array.isArray(envelope.pending)) {
              longestPending = Math.max(longestPending, envelope.pending.length);
            }
          },
        },
      };
      await withPopulatedPreviousVersion(
        encrypted,
        async options => {
          closeDatabase();
          const server = await createServer({
            verbose: false,
            ...options,
            auditAnchorKey: anchor.source,
            auditAnchorStore: anchor.store,
          });
          for (const [tenantId, counter] of [
            ['tenant-1', 3],
            ['tenant-2', 2],
          ] as const) {
            expect(await verifyAuditChain(getDatabase(), tenantId)).toMatchObject({
              valid: true,
              unchainedCount: 0,
              freshnessAnchored: true,
            });
            expect(envelopes.get(tenantId)).toMatchObject({ confirmed: { counter }, pending: [] });
          }
          expect(longestPending).toBe(2);
          await server.close();
        },
        anchor
      );
    });

    it('queues one product update per changed product for the other systems', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        for (let boot = 0; boot < 2; boot += 1) {
          const server = await createServer({ verbose: false, ...options });
          const events = getDatabase()
            .select()
            .from(syncOutbox)
            .where(eq(syncOutbox.entityType, 'products'))
            .all();
          expect(events.map(event => event.entityId).sort()).toEqual([
            'prod-a-later',
            'prod-blank',
            'prod-case',
            'prod-nbsp',
            'prod-own',
            'prod-padded',
            'prod-padded-case',
            'prod-padded-own',
            'prod-t2-dup',
            'prod-trim',
          ]);
          const byId = new Map(events.map(event => [event.entityId, event]));
          expect(byId.get('prod-t2-dup')).toMatchObject({
            tenantId: 'tenant-2',
            operation: 'update',
            status: 'queued',
            payload: { id: 'prod-t2-dup', barcode: null, version: 5, syncVersion: 8 },
          });
          // Only a packaging code of this product changed.
          expect(byId.get('prod-case')).toMatchObject({
            tenantId: 'tenant-1',
            payload: {
              id: 'prod-case',
              version: 5,
              unitAssignments: expect.arrayContaining([
                expect.objectContaining({ unitId: 'unit-a', barcode: null }),
                expect.objectContaining({ unitId: 'unit-b', barcode: 'CASE-01' }),
              ]),
            },
          });
          await server.close();
        }
      });
    });

    it('syncs the same fields as a normal barcode edit', async () => {
      await withPopulatedPreviousVersion(encrypted, async options => {
        closeDatabase();
        const server = await createServer({ verbose: false, ...options });
        const caller = appRouter.createCaller({
          req: { server: server.app, headers: {} },
          res: {},
          db: getDatabase(),
          user: { id: 'admin-1', email: 'admin@t1', role: 'admin', tenantId: 'tenant-1' },
          tenantId: 'tenant-1',
          siteId: null,
        } as unknown as Context);
        await caller.products.update({ id: 'prod-own', version: 5, barcode: 'OWN-02' });
        const [migrated, edited] = getDatabase()
          .select()
          .from(syncOutbox)
          .where(eq(syncOutbox.entityId, 'prod-own'))
          .orderBy(asc(sql`rowid`))
          .all()
          .map(event => Object.keys(event.payload).sort());
        expect(migrated).toEqual(edited);
        await server.close();
      });
    });
  });
}
