/**
 * Operational inventory shrinkage and expiry write-off summary for Profitability.
 *
 * Reads strictly negative operational `adjustment` movements from
 * `inventory_movements` inside the tenant's business window (optionally scoped
 * to one site) and sums their frozen integer `inventoryValueDeltaCents` without
 * mutating or contaminating commercial sales margins (`summary.grossProfit`,
 * `byPaymentMethod`, `byPaymentChannel`, or `products`).
 *
 * Historical movements recorded before cent-level inventory valuation carry
 * `inventoryValueDeltaCents IS NULL`; they are counted separately in
 * `unvaluedMovementCount` and never estimated from today's catalog cost.
 *
 * @module services/reports/profit-shrinkage
 */

import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, gte, inArray, lt, lte, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  initialInventory,
  inventoryMovements,
  products,
  unitXProduct,
  units,
} from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';

export type InventoryShrinkageReason = 'expiry' | 'damage' | 'shrinkage';

export interface InventoryShrinkageReasonRow {
  reason: InventoryShrinkageReason;
  movementCount: number;
  unvaluedMovementCount: number;
  quantity: number;
  cost: number;
}

export interface InventoryShrinkageProductRow {
  productId: string;
  name: string;
  sku: string;
  unitAbbreviation: string | null;
  movementCount: number;
  unvaluedMovementCount: number;
  quantity: number;
  cost: number;
  primaryReason: InventoryShrinkageReason;
}

export interface ProfitMarginInventoryShrinkage {
  totalCost: number;
  totalMovements: number;
  unvaluedMovementCount: number;
  commercialGrossProfit: number;
  commercialGrossMarginPct: number;
  netMerchandiseProfit: number;
  netMerchandiseMarginPct: number;
  byReason: InventoryShrinkageReasonRow[];
  topProducts: InventoryShrinkageProductRow[];
}

export interface ComputeInventoryShrinkageInput {
  tenantId: string;
  fromDate: string;
  toDate: string;
  toDateExclusive?: boolean | undefined;
  siteId?: string | undefined;
  commercialRevenue: number;
  commercialGrossProfit: number;
}

const REASON_ORDER: readonly InventoryShrinkageReason[] = ['expiry', 'damage', 'shrinkage'];
const TOP_PRODUCTS_LIMIT = 10;

const EXCLUDED_REFERENCES = new Set(['product-create', 'product-update']);
const EXPIRY_PATTERN = /vencim|vencid|caduc|expir/i;
const DAMAGE_PATTERN =
  /rotur|da[nñ]|quiebr|averi|deterior|roto|damage|broken|breakage|spoil|defect/i;

function marginPct(profit: number, revenue: number): number {
  if (revenue <= 0) return 0;
  return roundMoney((profit / revenue) * 100);
}

function classifyShrinkageReason(
  reference: string | null,
  notes: string | null
): InventoryShrinkageReason {
  const combined = `${reference ?? ''} ${notes ?? ''}`;
  if (EXPIRY_PATTERN.test(combined)) return 'expiry';
  if (DAMAGE_PATTERN.test(combined)) return 'damage';
  if (reference?.startsWith('pharmacy-destruction:')) return 'expiry';
  return 'shrinkage';
}

function isExcludedAdjustment(row: {
  reference: string | null;
  notes: string | null;
  initialInventoryMode: string | null;
}): boolean {
  if (row.initialInventoryMode === 'initial') return true;
  if (row.reference && EXCLUDED_REFERENCES.has(row.reference)) return true;
  if (row.reference?.startsWith('DEV-COMP-')) return true;
  if (row.notes?.trim() === 'Initial inventory entry') return true;
  return false;
}

/**
 * Compute valued inventory shrinkage and expiry write-offs for the report range.
 * Uses `idx_inventory_movements_tenant_site_created` when `siteId` is supplied
 * and `idx_inventory_movements_tenant_created` otherwise.
 */
export function computeProfitInventoryShrinkage(
  db: Pick<DatabaseInstance, 'select'>,
  input: ComputeInventoryShrinkageInput
): ProfitMarginInventoryShrinkage {
  const upperBound = input.toDateExclusive
    ? lt(inventoryMovements.createdAt, input.toDate)
    : lte(inventoryMovements.createdAt, input.toDate);

  const conditions = [
    eq(inventoryMovements.tenantId, input.tenantId),
    ...(input.siteId ? [eq(inventoryMovements.siteId, input.siteId)] : []),
    gte(inventoryMovements.createdAt, input.fromDate),
    upperBound,
    eq(inventoryMovements.type, 'adjustment'),
    sql`${inventoryMovements.newStock} < ${inventoryMovements.previousStock}`,
  ];

  const rows = db
    .select({
      productId: inventoryMovements.productId,
      productName: products.name,
      productSku: products.sku,
      previousStock: inventoryMovements.previousStock,
      newStock: inventoryMovements.newStock,
      inventoryValueDeltaCents: inventoryMovements.inventoryValueDeltaCents,
      reference: inventoryMovements.reference,
      notes: inventoryMovements.notes,
      initialInventoryMode: initialInventory.mode,
    })
    .from(inventoryMovements)
    .innerJoin(
      products,
      and(eq(products.id, inventoryMovements.productId), eq(products.tenantId, input.tenantId))
    )
    .leftJoin(
      initialInventory,
      and(
        eq(initialInventory.id, inventoryMovements.reference),
        eq(initialInventory.tenantId, input.tenantId)
      )
    )
    .where(and(...conditions))
    .all();

  const reasonBuckets = new Map<
    InventoryShrinkageReason,
    {
      movementCount: number;
      unvaluedMovementCount: number;
      quantity: number;
      costCents: number;
    }
  >();

  const productBuckets = new Map<
    string,
    {
      productId: string;
      name: string;
      sku: string;
      movementCount: number;
      unvaluedMovementCount: number;
      quantity: number;
      costCents: number;
      reasonCostCents: Map<InventoryShrinkageReason, number>;
      reasonCount: Map<InventoryShrinkageReason, number>;
    }
  >();

  let totalCostCents = 0;
  let totalMovements = 0;
  let unvaluedMovementCount = 0;

  for (const row of rows) {
    if (isExcludedAdjustment(row)) continue;

    const lostQty = roundQuantity(row.previousStock - row.newStock);
    if (lostQty <= 0) continue;

    const reason = classifyShrinkageReason(row.reference, row.notes);
    const isUnvalued = row.inventoryValueDeltaCents === null;
    const lossCents =
      row.inventoryValueDeltaCents !== null && row.inventoryValueDeltaCents < 0
        ? -row.inventoryValueDeltaCents
        : 0;

    totalMovements += 1;
    totalCostCents += lossCents;
    if (isUnvalued) unvaluedMovementCount += 1;

    let reasonBucket = reasonBuckets.get(reason);
    if (!reasonBucket) {
      reasonBucket = {
        movementCount: 0,
        unvaluedMovementCount: 0,
        quantity: 0,
        costCents: 0,
      };
      reasonBuckets.set(reason, reasonBucket);
    }
    reasonBucket.movementCount += 1;
    if (isUnvalued) reasonBucket.unvaluedMovementCount += 1;
    reasonBucket.quantity = roundQuantity(reasonBucket.quantity + lostQty);
    reasonBucket.costCents += lossCents;

    let productBucket = productBuckets.get(row.productId);
    if (!productBucket) {
      productBucket = {
        productId: row.productId,
        name: row.productName,
        sku: row.productSku,
        movementCount: 0,
        unvaluedMovementCount: 0,
        quantity: 0,
        costCents: 0,
        reasonCostCents: new Map(),
        reasonCount: new Map(),
      };
      productBuckets.set(row.productId, productBucket);
    }
    productBucket.movementCount += 1;
    if (isUnvalued) productBucket.unvaluedMovementCount += 1;
    productBucket.quantity = roundQuantity(productBucket.quantity + lostQty);
    productBucket.costCents += lossCents;
    productBucket.reasonCostCents.set(
      reason,
      (productBucket.reasonCostCents.get(reason) ?? 0) + lossCents
    );
    productBucket.reasonCount.set(reason, (productBucket.reasonCount.get(reason) ?? 0) + 1);
  }

  const byReason: InventoryShrinkageReasonRow[] = [];
  for (const reason of REASON_ORDER) {
    const bucket = reasonBuckets.get(reason);
    if (!bucket || bucket.movementCount === 0) continue;
    byReason.push({
      reason,
      movementCount: bucket.movementCount,
      unvaluedMovementCount: bucket.unvaluedMovementCount,
      quantity: bucket.quantity,
      cost: roundMoney(bucket.costCents / 100),
    });
  }

  const rankedProducts = [...productBuckets.values()]
    .sort(
      (a, b) =>
        b.costCents - a.costCents || b.movementCount - a.movementCount || a.sku.localeCompare(b.sku)
    )
    .slice(0, TOP_PRODUCTS_LIMIT);

  const unitAbbrByProduct = new Map<string, string>();
  if (rankedProducts.length > 0) {
    const unitRows = db
      .select({
        productId: unitXProduct.productId,
        abbreviation: units.abbreviation,
      })
      .from(unitXProduct)
      .innerJoin(units, eq(units.id, unitXProduct.unitId))
      .where(
        and(
          inArray(
            unitXProduct.productId,
            rankedProducts.map(item => item.productId)
          ),
          eq(unitXProduct.isBase, true)
        )
      )
      .all();
    for (const unitRow of unitRows) {
      if (unitRow.abbreviation) {
        unitAbbrByProduct.set(unitRow.productId, unitRow.abbreviation);
      }
    }
  }

  const topProducts: InventoryShrinkageProductRow[] = rankedProducts.map(bucket => {
    let primaryReason: InventoryShrinkageReason = 'shrinkage';
    let bestCost = -1;
    let bestCount = -1;
    for (const reason of REASON_ORDER) {
      const rCost = bucket.reasonCostCents.get(reason) ?? 0;
      const rCount = bucket.reasonCount.get(reason) ?? 0;
      if (rCount === 0) continue;
      if (rCost > bestCost || (rCost === bestCost && rCount > bestCount)) {
        bestCost = rCost;
        bestCount = rCount;
        primaryReason = reason;
      }
    }
    return {
      productId: bucket.productId,
      name: bucket.name,
      sku: bucket.sku,
      unitAbbreviation: unitAbbrByProduct.get(bucket.productId) ?? null,
      movementCount: bucket.movementCount,
      unvaluedMovementCount: bucket.unvaluedMovementCount,
      quantity: bucket.quantity,
      cost: roundMoney(bucket.costCents / 100),
      primaryReason,
    };
  });

  const totalCost = roundMoney(totalCostCents / 100);
  const netMerchandiseProfit = roundMoney(input.commercialGrossProfit - totalCost);

  return {
    totalCost,
    totalMovements,
    unvaluedMovementCount,
    commercialGrossProfit: input.commercialGrossProfit,
    commercialGrossMarginPct: marginPct(input.commercialGrossProfit, input.commercialRevenue),
    netMerchandiseProfit,
    netMerchandiseMarginPct: marginPct(netMerchandiseProfit, input.commercialRevenue),
    byReason,
    topProducts,
  };
}
