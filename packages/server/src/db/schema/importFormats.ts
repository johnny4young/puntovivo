/**
 * Drizzle schema — tenant-saved product import column mappings.
 *
 * @module db/schema/importFormats
 */
import {
  IMPORT_DECIMAL_FORMATS,
  type PartialProductImportMapping,
} from '@puntovivo/shared/product-import';
import { relations, sql } from 'drizzle-orm';
import { check, integer, sqliteTable, text, uniqueIndex } from 'drizzle-orm/sqlite-core';

import { tenants, users } from './auth.js';
import { nowIso, sqliteNow } from './base.js';

export const productImportFormats = sqliteTable(
  'product_import_formats',
  {
    id: text('id').primaryKey(),
    tenantId: text('tenant_id')
      .notNull()
      .references(() => tenants.id),
    name: text('name').notNull(),
    normalizedName: text('normalized_name').notNull(),
    mapping: text('mapping', { mode: 'json' }).$type<PartialProductImportMapping>().notNull(),
    signature: text('signature', { mode: 'json' }).$type<string[]>().notNull(),
    decimalFormat: text('decimal_format', { enum: IMPORT_DECIMAL_FORMATS })
      .notNull()
      .default('auto'),
    version: integer('version').notNull().default(0),
    createdBy: text('created_by')
      .notNull()
      .references(() => users.id),
    updatedBy: text('updated_by').references(() => users.id),
    createdAt: text('created_at').notNull().default(sqliteNow).$defaultFn(nowIso),
    updatedAt: text('updated_at').notNull().default(sqliteNow).$defaultFn(nowIso),
  },
  table => [
    uniqueIndex('idx_product_import_formats_tenant_name').on(table.tenantId, table.normalizedName),
    check('chk_product_import_formats_name_nonempty', sql`length(trim(${table.name})) > 0`),
    check(
      'chk_product_import_formats_decimal_format',
      sql`${table.decimalFormat} IN ('auto', 'dot', 'comma')`
    ),
    check('chk_product_import_formats_version_nonneg', sql`${table.version} >= 0`),
  ]
);

export const productImportFormatsRelations = relations(productImportFormats, ({ one }) => ({
  tenant: one(tenants, {
    fields: [productImportFormats.tenantId],
    references: [tenants.id],
  }),
  createdByUser: one(users, {
    fields: [productImportFormats.createdBy],
    references: [users.id],
  }),
  updatedByUser: one(users, {
    fields: [productImportFormats.updatedBy],
    references: [users.id],
  }),
}));
