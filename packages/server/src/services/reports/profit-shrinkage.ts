/**
 * Valued shrinkage for Profitability: losses on the same cost basis as sales COGS,
 * and movements without a frozen cost counted apart, never estimated.
 */

import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, gte, inArray, isNotNull, lt, lte, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  initialInventory,
  inventoryMovements,
  products,
  sites,
  transferOrderItems,
  transferOrders,
  unitXProduct,
  units,
} from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';
import { fromInventoryCents } from '../inventory-valuation.js';

export type InventoryShrinkageReason = 'expiry' | 'damage' | 'shrinkage' | 'transfer_shortage';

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

export interface InventoryShrinkageTransferRow {
  transferItemId: string;
  transferId: string;
  receivedAt: string;
  fromSiteId: string;
  fromSiteName: string;
  toSiteId: string;
  toSiteName: string;
  productId: string;
  productName: string;
  productSku: string;
  unitAbbreviation: string | null;
  quantity: number;
  cost: number;
  unvalued: boolean;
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
  transferShortages: InventoryShrinkageTransferRow[];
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

const REASON_ORDER: readonly InventoryShrinkageReason[] = [
  'expiry',
  'damage',
  'shrinkage',
  'transfer_shortage',
];
const TOP_PRODUCTS_LIMIT = 10;
const TOP_TRANSFER_SHORTAGES_LIMIT = 20;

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
 * Compute valued inventory shrinkage, expiry write-offs, and inter-site transfer
 * shortages for the report range. Uses `idx_inventory_movements_tenant_site_created`
 * when `siteId` is supplied and `idx_inventory_movements_tenant_created` otherwise.
 * Transfer shortages are dated by `received_at` and attributed to the origin site
 * (`from_site_id`) when `siteId` filters the report.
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

  const transferUpperBound = input.toDateExclusive
    ? lt(transferOrders.receivedAt, input.toDate)
    : lte(transferOrders.receivedAt, input.toDate);

  const transferConditions = [
    eq(transferOrders.tenantId, input.tenantId),
    ...(input.siteId ? [eq(transferOrders.fromSiteId, input.siteId)] : []),
    inArray(transferOrders.status, ['completed', 'void']),
    isNotNull(transferOrders.receivedAt),
    gte(transferOrders.receivedAt, input.fromDate),
    transferUpperBound,
    isNotNull(transferOrderItems.receivedQuantity),
    sql`${transferOrderItems.receivedQuantity} < ${transferOrderItems.quantity}`,
  ];

  const transferRows = db
    .select({
      transferItemId: transferOrderItems.id,
      transferId: transferOrders.id,
      receivedAt: transferOrders.receivedAt,
      fromSiteId: transferOrders.fromSiteId,
      toSiteId: transferOrders.toSiteId,
      productId: transferOrderItems.productId,
      productName: products.name,
      productSku: products.sku,
      quantity: transferOrderItems.quantity,
      receivedQuantity: transferOrderItems.receivedQuantity,
      shippedCogsValueCents: transferOrderItems.shippedCogsValueCents,
      receivedCogsValueCents: transferOrderItems.receivedCogsValueCents,
    })
    .from(transferOrderItems)
    .innerJoin(
      transferOrders,
      and(
        eq(transferOrders.id, transferOrderItems.transferOrderId),
        eq(transferOrders.tenantId, input.tenantId)
      )
    )
    .innerJoin(
      products,
      and(eq(products.id, transferOrderItems.productId), eq(products.tenantId, input.tenantId))
    )
    .where(and(...transferConditions))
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

  function recordLoss(entry: {
    productId: string;
    productName: string;
    productSku: string;
    reason: InventoryShrinkageReason;
    lostQty: number;
    lossCents: number;
    isUnvalued: boolean;
  }): void {
    totalMovements += 1;
    totalCostCents += entry.lossCents;
    if (entry.isUnvalued) unvaluedMovementCount += 1;

    let reasonBucket = reasonBuckets.get(entry.reason);
    if (!reasonBucket) {
      reasonBucket = {
        movementCount: 0,
        unvaluedMovementCount: 0,
        quantity: 0,
        costCents: 0,
      };
      reasonBuckets.set(entry.reason, reasonBucket);
    }
    reasonBucket.movementCount += 1;
    if (entry.isUnvalued) reasonBucket.unvaluedMovementCount += 1;
    reasonBucket.quantity = roundQuantity(reasonBucket.quantity + entry.lostQty);
    reasonBucket.costCents += entry.lossCents;

    let productBucket = productBuckets.get(entry.productId);
    if (!productBucket) {
      productBucket = {
        productId: entry.productId,
        name: entry.productName,
        sku: entry.productSku,
        movementCount: 0,
        unvaluedMovementCount: 0,
        quantity: 0,
        costCents: 0,
        reasonCostCents: new Map(),
        reasonCount: new Map(),
      };
      productBuckets.set(entry.productId, productBucket);
    }
    productBucket.movementCount += 1;
    if (entry.isUnvalued) productBucket.unvaluedMovementCount += 1;
    productBucket.quantity = roundQuantity(productBucket.quantity + entry.lostQty);
    productBucket.costCents += entry.lossCents;
    productBucket.reasonCostCents.set(
      entry.reason,
      (productBucket.reasonCostCents.get(entry.reason) ?? 0) + entry.lossCents
    );
    productBucket.reasonCount.set(
      entry.reason,
      (productBucket.reasonCount.get(entry.reason) ?? 0) + 1
    );
  }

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

    recordLoss({
      productId: row.productId,
      productName: row.productName,
      productSku: row.productSku,
      reason,
      lostQty,
      lossCents,
      isUnvalued,
    });
  }

  const transferShortageCandidates: Array<{
    transferItemId: string;
    transferId: string;
    receivedAt: string;
    fromSiteId: string;
    toSiteId: string;
    productId: string;
    productName: string;
    productSku: string;
    quantity: number;
    costCents: number;
    unvalued: boolean;
  }> = [];

  for (const row of transferRows) {
    if (row.receivedAt === null || row.receivedQuantity === null) continue;
    const lostQty = roundQuantity(row.quantity - row.receivedQuantity);
    const isUnvalued = row.shippedCogsValueCents === null || row.receivedCogsValueCents === null;
    const lossCents =
      !isUnvalued && row.shippedCogsValueCents! > row.receivedCogsValueCents!
        ? row.shippedCogsValueCents! - row.receivedCogsValueCents!
        : 0;
    if (lostQty <= 0 && lossCents <= 0) continue;

    recordLoss({
      productId: row.productId,
      productName: row.productName,
      productSku: row.productSku,
      reason: 'transfer_shortage',
      lostQty,
      lossCents,
      isUnvalued,
    });

    transferShortageCandidates.push({
      transferItemId: row.transferItemId,
      transferId: row.transferId,
      receivedAt: row.receivedAt,
      fromSiteId: row.fromSiteId,
      toSiteId: row.toSiteId,
      productId: row.productId,
      productName: row.productName,
      productSku: row.productSku,
      quantity: lostQty,
      costCents: lossCents,
      unvalued: isUnvalued,
    });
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

  const rankedTransferShortages = transferShortageCandidates
    .sort(
      (a, b) =>
        b.costCents - a.costCents ||
        b.receivedAt.localeCompare(a.receivedAt) ||
        a.productSku.localeCompare(b.productSku) ||
        a.transferItemId.localeCompare(b.transferItemId)
    )
    .slice(0, TOP_TRANSFER_SHORTAGES_LIMIT);

  const productIdsForUnits = [
    ...new Set([
      ...rankedProducts.map(item => item.productId),
      ...rankedTransferShortages.map(item => item.productId),
    ]),
  ];
  const unitAbbrByProduct = new Map<string, string>();
  if (productIdsForUnits.length > 0) {
    const unitRows = db
      .select({
        productId: unitXProduct.productId,
        abbreviation: units.abbreviation,
      })
      .from(unitXProduct)
      .innerJoin(units, and(eq(units.id, unitXProduct.unitId), eq(units.tenantId, input.tenantId)))
      .where(
        and(inArray(unitXProduct.productId, productIdsForUnits), eq(unitXProduct.isBase, true))
      )
      .all();
    for (const unitRow of unitRows) {
      if (unitRow.abbreviation) {
        unitAbbrByProduct.set(unitRow.productId, unitRow.abbreviation);
      }
    }
  }

  const siteNameById = new Map<string, string>();
  if (rankedTransferShortages.length > 0) {
    const siteIds = [
      ...new Set(rankedTransferShortages.flatMap(item => [item.fromSiteId, item.toSiteId])),
    ];
    const siteRows = db
      .select({ id: sites.id, name: sites.name })
      .from(sites)
      .where(and(eq(sites.tenantId, input.tenantId), inArray(sites.id, siteIds)))
      .all();
    for (const siteRow of siteRows) {
      siteNameById.set(siteRow.id, siteRow.name);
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

  const transferShortages: InventoryShrinkageTransferRow[] = rankedTransferShortages.map(item => ({
    transferItemId: item.transferItemId,
    transferId: item.transferId,
    receivedAt: item.receivedAt,
    fromSiteId: item.fromSiteId,
    fromSiteName: siteNameById.get(item.fromSiteId) ?? item.fromSiteId,
    toSiteId: item.toSiteId,
    toSiteName: siteNameById.get(item.toSiteId) ?? item.toSiteId,
    productId: item.productId,
    productName: item.productName,
    productSku: item.productSku,
    unitAbbreviation: unitAbbrByProduct.get(item.productId) ?? null,
    quantity: item.quantity,
    cost: fromInventoryCents(item.costCents),
    unvalued: item.unvalued,
  }));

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
    transferShortages,
  };
}
