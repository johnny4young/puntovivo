/**
 * Sync contract manifest exhaustiveness checks.
 *
 * Locks the per-entity conflict-policy mapping against ADR-0004's
 * lists and against the literal `entityType: '...'` strings every
 * router writer emits. New entity types added to a writer MUST
 * have an entry in `SYNC_CONFLICT_POLICY`; failing this test
 * prevents the writer rewrite from silently producing rows whose
 * conflict resolution is undefined.
 */

import { readdir, readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { rawSqliteClient } from '../db/raw-client.js';
import { createServer, getDatabase } from '../index.js';
import { getSyncEntityConfiguration, syncEntityConfig } from '../services/sync/entities.js';
import {
  SYNC_CONFLICT_POLICY,
  SYNC_ENTITY_TYPES,
  SYNC_PAYLOAD_VERSION,
  buildSyncContractManifest,
  resolveConflictPolicy,
  resolveDefaultPriority,
  resolveSyncTransportPolicy,
} from '../services/sync/contract.js';

describe('sync contract manifest', () => {
  it('advertises payload v4 for exact inventory snapshots and operator policy', () => {
    expect(SYNC_PAYLOAD_VERSION).toBe(4);
  });

  it('keys SYNC_CONFLICT_POLICY with the SYNC_ENTITY_TYPES literal list', () => {
    const declared = new Set<string>(SYNC_ENTITY_TYPES);
    const policyKeys = new Set(Object.keys(SYNC_CONFLICT_POLICY));
    expect(policyKeys).toEqual(declared);
  });

  it('classifies money / fiscal / cash / inventory / audit entities as manual', () => {
    const expectedManual = [
      'sales',
      'sale_items',
      'sale_payments',
      'sale_returns',
      'sale_exchanges',
      'store_credit_accounts',
      'store_credit_movements',
      'sale_item_lots',
      'sale_item_serials',
      'cash_sessions',
      'cash_movements',
      'fiscal_documents',
      'fiscal_document_items',
      'fiscal_numbering_resolutions',
      'fiscal_certificates',
      'inventory_movements',
      'inventory_balances',
      'inventory_lots',
      'inventory_lot_events',
      'product_serial_events',
      'pharmacy_product_profiles',
      'pharmacy_professional_authorizations',
      'pharmacy_prescription_evidence',
      'pharmacy_dispensations',
      'pharmacy_recalls',
      'pharmacy_recall_lots',
      'pharmacy_lot_fractionations',
      'pharmacy_environmental_logs',
      'pharmacy_invima_catalog',
      'pharmacy_fne_authorizations',
      'pharmacy_fne_ledger',
      'pharmacy_customer_allergies',
      'product_serials',
      'product_serial_events',
      'transfer_orders',
      'transfer_order_items',
      'stock_adjustments',
      'audit_logs',
    ] as const;
    for (const entity of expectedManual) {
      expect(SYNC_CONFLICT_POLICY[entity]).toBe('manual');
    }
  });

  it('keeps regulated pharmacy aggregates local-only until atomic encrypted sync exists', () => {
    const localOnly = [
      'inventory_lot_events',
      'product_serial_events',
      'pharmacy_product_profiles',
      'pharmacy_professional_authorizations',
      'pharmacy_prescription_evidence',
      'pharmacy_dispensations',
      'pharmacy_recalls',
      'pharmacy_recall_lots',
      'pharmacy_lot_fractionations',
      'pharmacy_environmental_logs',
      'pharmacy_invima_catalog',
      'pharmacy_fne_authorizations',
      'pharmacy_fne_ledger',
      'pharmacy_customer_allergies',
    ] as const;
    for (const entity of localOnly) {
      expect(resolveSyncTransportPolicy(entity)).toBe('local_only');
    }
    expect(resolveSyncTransportPolicy('inventory_lots')).toBe('outbound');
    expect(resolveSyncTransportPolicy('products')).toBe('outbound');
  });

  it('classifies catalog / preferences entities as auto_lww', () => {
    const expectedAutoLww = [
      'customers',
      'products',
      'categories',
      'units',
      'providers',
      'vat_rates',
      'identification_types',
      'client_types',
      'commercial_activities',
      'regime_types',
      'person_types',
      'sites',
      'locations',
      'site_peripherals',
      'receipt_templates',
    ] as const;
    for (const entity of expectedAutoLww) {
      expect(SYNC_CONFLICT_POLICY[entity]).toBe('auto_lww');
    }
  });

  it('returns the policy for known entities and throws for unknown', () => {
    expect(resolveConflictPolicy('sales')).toBe('manual');
    expect(resolveConflictPolicy('customers')).toBe('auto_lww');
    expect(() => resolveConflictPolicy('unknown_entity_type')).toThrow();
  });

  it('returns audit_logs with priority 10 and money entities with priority 5', () => {
    expect(resolveDefaultPriority('audit_logs')).toBe(10);
    expect(resolveDefaultPriority('sales')).toBe(5);
    expect(resolveDefaultPriority('sale_item_lots')).toBe(5);
    expect(resolveDefaultPriority('sale_item_serials')).toBe(5);
    expect(resolveDefaultPriority('product_serials')).toBe(5);
    expect(resolveDefaultPriority('cash_sessions')).toBe(5);
    expect(resolveDefaultPriority('customers')).toBe(0);
    expect(resolveDefaultPriority('products')).toBe(0);
  });

  it('builds a manifest with one entry per entity sorted in declaration order', () => {
    const manifest = buildSyncContractManifest();
    expect(manifest.payloadVersion).toBe(SYNC_PAYLOAD_VERSION);
    expect(manifest.entities).toHaveLength(SYNC_ENTITY_TYPES.length);
    expect(manifest.entities[0]?.entityType).toBe(SYNC_ENTITY_TYPES[0]);
    for (const entry of manifest.entities) {
      expect(SYNC_CONFLICT_POLICY[entry.entityType]).toBe(entry.conflictPolicy);
      expect(resolveSyncTransportPolicy(entry.entityType)).toBe(entry.transportPolicy);
    }
  });

  it('publishes operator recovery limits independently of transport and LWW markers', () => {
    const entries = buildSyncContractManifest().entities;
    expect(entries.find(entry => entry.entityType === 'products')).toMatchObject({
      conflictPolicy: 'auto_lww',
      transportPolicy: 'outbound',
      operatorPayloadPolicy: 'product_metadata_only',
    });
    for (const entityType of ['inventory_balances', 'inventory_lots', 'sales', 'purchases']) {
      expect(entries.find(entry => entry.entityType === entityType)).toMatchObject({
        operatorPayloadPolicy: 'blocked',
      });
    }
    expect(entries.find(entry => entry.entityType === 'categories')).toMatchObject({
      operatorPayloadPolicy: 'existing',
    });
  });

  it('covers every entityType literal emitted by any router writer', async () => {
    const routersDir = path.resolve(
      path.dirname(new URL(import.meta.url).pathname),
      '../trpc/routers'
    );
    const files = await readdir(routersDir);
    const writerFiles = files.filter(name => name.endsWith('.ts') && !name.endsWith('.test.ts'));
    const used = new Set<string>();
    for (const name of writerFiles) {
      const source = await readFile(path.join(routersDir, name), 'utf-8');
      const matches = source.matchAll(/entityType:\s*['"]([a-z_]+)['"]/g);
      for (const match of matches) {
        used.add(match[1]!);
      }
    }
    const declared = new Set<string>(SYNC_ENTITY_TYPES);
    const missing: string[] = [];
    for (const entity of used) {
      if (!declared.has(entity)) {
        missing.push(entity);
      }
    }
    expect(
      missing,
      `entityType literals missing from SYNC_ENTITY_TYPES: ${missing.join(', ')}`
    ).toEqual([]);
  });

  it('cada tipo transportable tiene una entrada que coincide con el esquema migrado', async () => {
    const outbound = SYNC_ENTITY_TYPES.filter(
      type => resolveSyncTransportPolicy(type) === 'outbound'
    );
    expect(outbound.filter(type => !Object.hasOwn(syncEntityConfig, type))).toEqual([]);
    expect(outbound.filter(type => !getSyncEntityConfiguration(type))).toEqual([
      'stock_adjustments',
      'customer_catalogs',
    ]);
    expect(getSyncEntityConfiguration('constructor')).toBeUndefined();

    const server = await createServer({ dbPath: ':memory:', verbose: false });
    try {
      const sqlite = rawSqliteClient(getDatabase())!;
      const columnsOf = (table: string) =>
        (sqlite.pragma(`table_info(${table})`) as { name: string }[]).map(column => column.name);
      const problems: string[] = [];
      for (const type of Object.keys(syncEntityConfig)) {
        const config = getSyncEntityConfiguration(type);
        if (!config) continue;
        const columns = columnsOf(config.tableName);
        if (!columns.includes('id')) problems.push(`${type}: sin tabla o sin id`);
        if (config.parent) {
          const { table, foreignKey } = config.parent;
          const keys = sqlite.pragma(`foreign_key_list(${config.tableName})`) as {
            table: string;
            from: string;
          }[];
          if (columns.includes('tenant_id')) problems.push(`${type}: tiene tenant_id propio`);
          if (!keys.some(key => key.table === table && key.from === foreignKey)) {
            problems.push(`${type}: ${foreignKey} no apunta a ${table}`);
          }
          if (!columnsOf(table).includes('tenant_id')) problems.push(`${type}: padre sin empresa`);
        } else if (!columns.includes('tenant_id')) {
          problems.push(`${type}: sin tenant_id ni padre`);
        }
        const hasMetadata = columns.includes('sync_status') && columns.includes('sync_version');
        if (config.supportsSyncMetadata !== hasMetadata) problems.push(`${type}: metadatos`);
        if (config.touchUpdatedAt !== (hasMetadata && columns.includes('updated_at'))) {
          problems.push(`${type}: updated_at`);
        }
      }
      expect(problems).toEqual([]);
    } finally {
      await server.close();
    }
  });

  it('el escritorio no tiene otra lista de entidades ni cambia filas de sync_outbox', async () => {
    const mainDir = path.resolve(
      path.dirname(new URL(import.meta.url).pathname),
      '../../../../apps/desktop/src/main'
    );
    const copies: string[] = [];
    for (const entry of await readdir(mainDir, { recursive: true })) {
      if (!entry.endsWith('.ts') || entry.includes('__tests__')) continue;
      const source = await readFile(path.join(mainDir, entry), 'utf-8');
      if (
        /supportsSyncMetadata|(update|delete)\(\s*syncOutbox\s*\)|(UPDATE|DELETE\s+FROM)\s+sync_outbox/i.test(
          source
        )
      ) {
        copies.push(entry);
      }
    }
    expect(copies).toEqual([]);
  });

  it('keeps Electron main from inserting sync_outbox rows outside enqueueSync', async () => {
    // A second writer would bypass resolveSyncOutboxStatus and could queue
    // regulated rows as transportable work, whatever this manifest says.
    const mainDir = path.resolve(
      path.dirname(new URL(import.meta.url).pathname),
      '../../../../apps/desktop/src/main'
    );
    const writers: string[] = [];
    for (const entry of await readdir(mainDir, { recursive: true })) {
      if (!entry.endsWith('.ts') || entry.includes('__tests__')) continue;
      const source = await readFile(path.join(mainDir, entry), 'utf-8');
      if (/insert\(\s*syncOutbox\s*\)|INSERT\s+(OR\s+\w+\s+)?INTO\s+sync_outbox/i.test(source)) {
        writers.push(entry);
      }
    }
    expect(writers).toEqual([]);
  });
});
