/**
 * Registry of the local table behind each synced entity type.
 *
 * The only copy: `sync.push`, the conflict screens and the desktop drain read
 * it, and it is exhaustive over the contract's outbound types, so a new type
 * does not compile until it has an entry here.
 *
 * @module services/sync/entities
 */

import type Database from 'better-sqlite3';
import type { DatabaseInstance } from '../../db/index.js';
import type { OutboundSyncEntityType, SyncEntityType } from './contract.js';

export type SyncEntityConfig =
  | {
      tableName: string;
      supportsSyncMetadata: boolean;
      touchUpdatedAt: boolean;
      parent?: never;
    }
  | {
      tableName: string;
      supportsSyncMetadata: false;
      touchUpdatedAt: false;
      /** Owner of the tenant scope for a child table without `tenant_id`. */
      parent: { table: string; foreignKey: string };
    };

/** Inventory counts never leave the device; the conflict screens still look them up. */
type ConfiguredSyncEntityType =
  | OutboundSyncEntityType
  | Extract<SyncEntityType, `inventory_count_${string}`>;

export const syncEntityConfig = {
  category_x_provider: {
    tableName: 'category_x_provider',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  categories: { tableName: 'categories', supportsSyncMetadata: false, touchUpdatedAt: false },
  cities: { tableName: 'cities', supportsSyncMetadata: false, touchUpdatedAt: false },
  client_types: { tableName: 'client_types', supportsSyncMetadata: false, touchUpdatedAt: false },
  commercial_activities: {
    tableName: 'commercial_activities',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  companies: { tableName: 'companies', supportsSyncMetadata: false, touchUpdatedAt: false },
  countries: { tableName: 'countries', supportsSyncMetadata: false, touchUpdatedAt: false },
  customers: { tableName: 'customers', supportsSyncMetadata: true, touchUpdatedAt: true },
  departments: { tableName: 'departments', supportsSyncMetadata: false, touchUpdatedAt: false },
  identification_types: {
    tableName: 'identification_types',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  initial_inventory: {
    tableName: 'initial_inventory',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  inventory_movements: {
    tableName: 'inventory_movements',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  inventory_count_sessions: {
    tableName: 'inventory_count_sessions',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  inventory_count_identities: {
    tableName: 'inventory_count_identities',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  inventory_count_lines: {
    tableName: 'inventory_count_lines',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  inventory_lots: {
    tableName: 'inventory_lots',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  inventory_transformations: {
    tableName: 'inventory_transformations',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  inventory_transformation_recipes: {
    tableName: 'inventory_transformation_recipes',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  product_serials: {
    tableName: 'product_serials',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  product_serial_transfers: {
    tableName: 'product_serial_transfers',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  promotions: { tableName: 'promotions', supportsSyncMetadata: false, touchUpdatedAt: false },
  logos: { tableName: 'logos', supportsSyncMetadata: false, touchUpdatedAt: false },
  locations: { tableName: 'locations', supportsSyncMetadata: false, touchUpdatedAt: false },
  location_x_site: {
    tableName: 'location_x_site',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  order_items: {
    tableName: 'order_items',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
    parent: { table: 'orders', foreignKey: 'order_id' },
  },
  orders: { tableName: 'orders', supportsSyncMetadata: true, touchUpdatedAt: true },
  person_types: { tableName: 'person_types', supportsSyncMetadata: false, touchUpdatedAt: false },
  products: { tableName: 'products', supportsSyncMetadata: true, touchUpdatedAt: true },
  provider_payable_allocations: {
    tableName: 'provider_payable_allocations',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  provider_payable_credits: {
    tableName: 'provider_payable_credits',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  provider_payable_invoices: {
    tableName: 'provider_payable_invoices',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  provider_payable_invoice_purchases: {
    tableName: 'provider_payable_invoice_purchases',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  provider_payable_payments: {
    tableName: 'provider_payable_payments',
    supportsSyncMetadata: true,
    touchUpdatedAt: false,
  },
  providers: { tableName: 'providers', supportsSyncMetadata: false, touchUpdatedAt: false },
  purchases: { tableName: 'purchases', supportsSyncMetadata: true, touchUpdatedAt: true },
  purchase_return_items: {
    tableName: 'purchase_return_items',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
    parent: { table: 'purchase_returns', foreignKey: 'purchase_return_id' },
  },
  purchase_returns: {
    tableName: 'purchase_returns',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  regime_types: { tableName: 'regime_types', supportsSyncMetadata: false, touchUpdatedAt: false },
  sale_items: {
    tableName: 'sale_items',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
    parent: { table: 'sales', foreignKey: 'sale_id' },
  },
  sale_item_promotions: {
    tableName: 'sale_item_promotions',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  sale_item_serials: {
    tableName: 'sale_item_serials',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  sale_exchanges: {
    tableName: 'sale_exchanges',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  sale_returns: { tableName: 'sale_returns', supportsSyncMetadata: true, touchUpdatedAt: true },
  sales: { tableName: 'sales', supportsSyncMetadata: true, touchUpdatedAt: true },
  sequentials: { tableName: 'sequentials', supportsSyncMetadata: false, touchUpdatedAt: false },
  sites: { tableName: 'sites', supportsSyncMetadata: false, touchUpdatedAt: false },
  store_credit_accounts: {
    tableName: 'store_credit_accounts',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  store_credit_movements: {
    tableName: 'store_credit_movements',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  transfer_orders: {
    tableName: 'transfer_orders',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  units: { tableName: 'units', supportsSyncMetadata: false, touchUpdatedAt: false },
  users: { tableName: 'users', supportsSyncMetadata: false, touchUpdatedAt: false },
  vat_rates: { tableName: 'vat_rates', supportsSyncMetadata: false, touchUpdatedAt: false },
  sale_payments: { tableName: 'sale_payments', supportsSyncMetadata: true, touchUpdatedAt: false },
  sale_item_lots: {
    tableName: 'sale_item_lots',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  cash_sessions: { tableName: 'cash_sessions', supportsSyncMetadata: false, touchUpdatedAt: false },
  cash_movements: {
    tableName: 'cash_movements',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  employee_shifts: {
    tableName: 'employee_shifts',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  manager_approval_requests: {
    tableName: 'manager_approval_requests',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  fiscal_documents: {
    tableName: 'fiscal_documents',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  fiscal_document_items: {
    tableName: 'fiscal_document_items',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
    parent: { table: 'fiscal_documents', foreignKey: 'fiscal_document_id' },
  },
  fiscal_numbering_resolutions: {
    tableName: 'fiscal_numbering_resolutions',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  fiscal_certificates: {
    tableName: 'fiscal_certificates',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  inventory_balances: {
    tableName: 'inventory_balances',
    supportsSyncMetadata: true,
    touchUpdatedAt: true,
  },
  price_suggestions: {
    tableName: 'price_suggestions',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  loyalty_accounts: {
    tableName: 'loyalty_accounts',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  loyalty_movements: {
    tableName: 'loyalty_movements',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  transfer_order_items: {
    tableName: 'transfer_order_items',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
    parent: { table: 'transfer_orders', foreignKey: 'transfer_order_id' },
  },
  audit_logs: { tableName: 'audit_logs', supportsSyncMetadata: false, touchUpdatedAt: false },
  receipt_templates: {
    tableName: 'receipt_templates',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  site_peripherals: {
    tableName: 'site_peripherals',
    supportsSyncMetadata: false,
    touchUpdatedAt: false,
  },
  // Declared in the contract, but no table stores them: a queued row is unsupported.
  stock_adjustments: null,
  customer_catalogs: null,
} as const satisfies Record<ConfiguredSyncEntityType, SyncEntityConfig | null>;

export function getSyncEntityConfiguration(entityType: string): SyncEntityConfig | undefined {
  if (!Object.hasOwn(syncEntityConfig, entityType)) return undefined;
  return syncEntityConfig[entityType as ConfiguredSyncEntityType] ?? undefined;
}

function getSqliteClient(db: DatabaseInstance) {
  return (db as DatabaseInstance & { $client: Database.Database }).$client;
}

/** Look the record up inside its tenant; a child without `tenant_id` is scoped through its parent. */
export function findEntity(
  db: DatabaseInstance,
  config: SyncEntityConfig,
  tenantId: string,
  entityId: string
) {
  const { tableName, parent } = config;
  const query = parent
    ? `SELECT child.id
       FROM ${tableName} child
       INNER JOIN ${parent.table} parent ON parent.id = child.${parent.foreignKey}
       WHERE child.id = ? AND parent.tenant_id = ?
       LIMIT 1`
    : `SELECT id FROM ${tableName} WHERE id = ? AND tenant_id = ? LIMIT 1`;
  return getSqliteClient(db).prepare(query).get(entityId, tenantId) as { id: string } | undefined;
}

export function markEntityAsSynced(
  db: DatabaseInstance,
  config: SyncEntityConfig,
  tenantId: string,
  entityId: string,
  now: string
) {
  if (!config.supportsSyncMetadata) {
    return;
  }

  const statement = config.touchUpdatedAt
    ? getSqliteClient(db).prepare(
        `UPDATE ${config.tableName}
         SET sync_status = 'synced', sync_version = COALESCE(sync_version, 0) + 1, updated_at = ?
         WHERE id = ? AND tenant_id = ?`
      )
    : getSqliteClient(db).prepare(
        `UPDATE ${config.tableName}
         SET sync_status = 'synced', sync_version = COALESCE(sync_version, 0) + 1
         WHERE id = ? AND tenant_id = ?`
      );

  if (config.touchUpdatedAt) {
    statement.run(now, entityId, tenantId);
    return;
  }

  statement.run(entityId, tenantId);
}
