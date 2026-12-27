/**
 * Moves catalog products to a tax rate in one transaction.
 *
 * Products keep a copy of the percentage they were saved with, so editing a
 * rate never changes them by itself. These helpers show which products carry a
 * rate and re-stamp the ones the administrator picked: product row, normalized
 * tax components, audit entry and sync entry together. Prices never change
 * here; sales already recorded keep the tax they froze.
 */
import { and, asc, eq, exists, inArray, like, ne, notExists, or, sql, type SQL } from 'drizzle-orm';

import type { DatabaseInstance } from '../../db/index.js';
import { categories, productTaxComponents, products, type TaxKind } from '../../db/schema.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { productAuditDiff } from '../../services/products/catalog-audit.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import {
  getProductTaxComponents,
  legacyComponent,
  replaceProductTaxComponents,
  summarizeTaxComponents,
  type TaxComponentDefinition,
} from '../../services/tax-components.js';
import type { ProductMutationContext } from './types.js';

const WRITE_CHUNK_SIZE = 200;

interface TargetRate {
  id: string;
  rate: number;
  kind: TaxKind;
}

function componentRows(db: DatabaseInstance, tenantId: string, ...conditions: SQL[]) {
  return db
    .select({ found: sql`1` })
    .from(productTaxComponents)
    .where(
      and(
        eq(productTaxComponents.tenantId, tenantId),
        eq(productTaxComponents.productId, products.id),
        ...conditions
      )
    );
}

/** The rate can be the only tax of a product or one of several components. */
function carriesRate(db: DatabaseInstance, tenantId: string, vatRateId: string): SQL {
  return and(
    eq(products.tenantId, tenantId),
    or(
      eq(products.vatRateId, vatRateId),
      exists(componentRows(db, tenantId, eq(productTaxComponents.vatRateId, vatRateId)))
    )
  )!;
}

function componentsOf(
  product: Pick<typeof products.$inferSelect, 'id' | 'vatRateId' | 'taxKind' | 'taxRate'>,
  componentsByProduct: Map<string, TaxComponentDefinition[]>
): TaxComponentDefinition[] {
  return componentsByProduct.get(product.id) ?? [legacyComponent(product)];
}

export function getVatRateProductUsage(
  db: DatabaseInstance,
  tenantId: string,
  args: { rate: TargetRate; search?: string | undefined; limit: number }
) {
  const onRate = carriesRate(db, tenantId, args.rate.id);
  const count = (where: SQL | undefined) =>
    db
      .select({ value: sql<number>`count(*)` })
      .from(products)
      .leftJoin(categories, eq(categories.id, products.categoryId))
      .where(where)
      .get()?.value ?? 0;

  // Products saved before the rate's percentage was edited still charge the
  // previous one. The administrator cannot tell them apart from the rate list.
  const outdated = and(
    onRate,
    or(
      exists(
        componentRows(
          db,
          tenantId,
          eq(productTaxComponents.vatRateId, args.rate.id),
          ne(productTaxComponents.taxRate, args.rate.rate)
        )
      ),
      and(notExists(componentRows(db, tenantId)), ne(products.taxRate, args.rate.rate))
    )
  )!;

  const term = args.search ? `%${args.search}%` : null;
  const matching = term
    ? and(
        onRate,
        or(like(products.name, term), like(products.sku, term), like(categories.name, term))
      )
    : onRate;
  const rows = db
    .select({
      id: products.id,
      name: products.name,
      sku: products.sku,
      price: products.price,
      isActive: products.isActive,
      categoryName: categories.name,
      vatRateId: products.vatRateId,
      taxKind: products.taxKind,
      taxRate: products.taxRate,
    })
    .from(products)
    .leftJoin(categories, eq(categories.id, products.categoryId))
    .where(matching)
    // Products with a stale percentage come first: they are the ones to review.
    .orderBy(sql`(${outdated}) desc`, asc(products.name), asc(products.id))
    .limit(args.limit)
    .all();
  const componentsByProduct = getProductTaxComponents(
    db,
    tenantId,
    rows.map(row => row.id)
  );

  return {
    total: count(onRate),
    outdated: count(outdated),
    matching: term ? count(matching) : count(onRate),
    items: rows.map(row => {
      const component = componentsOf(row, componentsByProduct).find(
        entry => entry.vatRateId === args.rate.id
      );
      return {
        id: row.id,
        name: row.name,
        sku: row.sku,
        price: row.price,
        isActive: row.isActive ?? true,
        categoryName: row.categoryName,
        /** Everything the product charges today, all components together. */
        taxRate: row.taxRate,
        /** The part of that total that belongs to this rate. */
        componentRate: component?.taxRate ?? row.taxRate,
      };
    }),
  };
}

/**
 * Re-stamps the products that carry `fromVatRateId` with the target rate and
 * returns how many changed. Other tax components of the product stay as they
 * are. Must run inside the caller's write transaction.
 */
export function retaxProductsInTransaction(
  ctx: ProductMutationContext,
  tx: DatabaseInstance,
  args: {
    fromVatRateId: string;
    target: TargetRate;
    /** Leave out to update every product that carries the rate. */
    productIds?: readonly string[];
    now: string;
  }
): number {
  const { fromVatRateId, target, now } = args;
  const onRate = carriesRate(tx, ctx.tenantId, fromVatRateId);
  const ids = tx
    .select({ id: products.id })
    .from(products)
    .where(args.productIds ? and(onRate, inArray(products.id, [...args.productIds])) : onRate)
    .all()
    .map(row => row.id);

  let updated = 0;
  for (let offset = 0; offset < ids.length; offset += WRITE_CHUNK_SIZE) {
    const chunk = ids.slice(offset, offset + WRITE_CHUNK_SIZE);
    const componentsByProduct = getProductTaxComponents(tx, ctx.tenantId, chunk);
    const rows = tx
      .select()
      .from(products)
      .where(and(eq(products.tenantId, ctx.tenantId), inArray(products.id, chunk)))
      .all();

    for (const product of rows) {
      const current = componentsOf(product, componentsByProduct);
      const alreadyApplied = current.every(
        component =>
          component.vatRateId !== fromVatRateId ||
          (component.vatRateId === target.id &&
            component.taxRate === target.rate &&
            component.taxKind === target.kind)
      );
      if (alreadyApplied) continue;

      const next = current.map(component =>
        component.vatRateId === fromVatRateId
          ? {
              componentKey: `vat:${target.id}`,
              vatRateId: target.id,
              taxKind: target.kind,
              taxRate: target.rate,
              position: component.position,
            }
          : component
      );
      const updateData = {
        ...summarizeTaxComponents(next),
        // An edit form opened before this change must not save the old tax back.
        version: product.version + 1,
        syncStatus: 'pending' as const,
        syncVersion: (product.syncVersion ?? 0) + 1,
        updatedAt: now,
      };
      tx.update(products)
        .set(updateData)
        .where(and(eq(products.id, product.id), eq(products.tenantId, ctx.tenantId)))
        .run();
      replaceProductTaxComponents(tx, ctx.tenantId, product.id, next, now);

      const change = productAuditDiff(product, updateData);
      if (change) {
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user.id,
          action: 'product.update',
          resourceType: 'product',
          resourceId: product.id,
          ...change,
          metadata: { name: product.name, source: 'vat_rate', fromVatRateId },
        });
      }
      enqueueSyncInTransaction(
        { ...ctx, db: tx },
        {
          entityType: 'products',
          entityId: product.id,
          operation: 'update',
          data: { id: product.id, ...updateData, taxComponents: next },
        }
      );
      updated += 1;
    }
  }
  return updated;
}
