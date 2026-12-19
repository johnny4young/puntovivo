/**
 * Operational inventory shrinkage and expiry write-off summary for Profitability.
 *
 * Reads strictly negative operational `adjustment` movements from
 * `inventory_movements` inside the tenant's business window (optionally scoped
 * to one site) and sums their frozen integer `cogsValueDeltaCents`, the same
 * commercial cost basis as sales COGS, without mutating or contaminating
 * commercial sales margins (`summary.grossProfit`, `byPaymentMethod`,
 * `byPaymentChannel`, or `products`).
 *
 * Movements without a frozen cost (legacy rows, lot- or serial-tracked count
 * differences) carry `cogsValueDeltaCents IS NULL`; they are counted separately
 * in `unvaluedMovementCount` and never estimated from today's catalog cost.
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
import { fromInventoryCents } from '../inventory-valuation.js';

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

// Word-start anchors keep everyday words (ciudadano, protocolo, por defecto) out of a reason.
const EXPIRY_PATTERN = /\b(?:vencid|vencim|caducad|caducid|expir)/i;
const DAMAGE_PATTERN =
  /\b(?:rot[oa]s?\b|rotura|dañ|danad|dano\b|quebr|quiebr|averí|averia|deterior|damage|broken|breakage|spoil|defectuos|defective)/i;

function marginPct(profit: number, revenue: number): number {
  if (revenue <= 0) return 0;
  return roundMoney((profit / revenue) * 100);
}

function classifyShrinkageReason(
  reference: string | null,
  notes: string | null
): InventoryShrinkageReason {
  // References carry generated ids, so only the server-owned prefix is read from them.
  if (reference?.startsWith('inventory-count:')) return 'shrinkage';
  const text = notes ?? '';
  if (EXPIRY_PATTERN.test(text)) return 'expiry';
  if (DAMAGE_PATTERN.test(text)) return 'damage';
  if (reference?.startsWith('pharmacy-destruction:')) return 'expiry';
  return 'shrinkage';
}

function isExcludedAdjustment(row: {
  reference: string | null;
  initialInventoryMode: string | null;
}): boolean {
  return row.initialInventoryMode === 'initial' || row.reference === 'product-update';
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
      cogsValueDeltaCents: inventoryMovements.cogsValueDeltaCents,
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
    const isUnvalued = row.cogsValueDeltaCents === null;
    const lossCents =
      row.cogsValueDeltaCents !== null && row.cogsValueDeltaCents < 0
        ? -row.cogsValueDeltaCents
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
      cost: fromInventoryCents(bucket.costCents),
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
      .innerJoin(units, and(eq(units.id, unitXProduct.unitId), eq(units.tenantId, input.tenantId)))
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
      cost: fromInventoryCents(bucket.costCents),
      primaryReason,
    };
  });

  const totalCost = fromInventoryCents(totalCostCents);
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
