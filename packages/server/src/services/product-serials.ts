import { assertSerialValueUnchanged, serialValueCents } from './serial-valuation.js';
/** deterministic per-unit receipt, checkout, reversal and lookup. */
import { and, asc, eq, inArray, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import type { DatabaseInstance } from '../db/index.js';
import {
  customers,
  cashSessions,
  inventoryBalances,
  inventoryMovements,
  productSerialEvents,
  productSerials,
  productSerialTransfers,
  products,
  purchaseItems,
  purchases,
  saleItemSerials,
  saleItems,
  sales,
  sites,
  users,
  type ProductSerialEventType,
  type ProductSerialStatus,
} from '../db/schema.js';
import { throwServerError } from '../lib/errorCodes.js';
import { writeAuditLog } from './audit-logs.js';
import { applyInventoryBalanceDelta, getProductStockTotal } from './inventory-balances.js';
import { inventoryValueGuard } from './inventory-value-errors.js';
import {
  fromInventoryCents,
  addInventoryValues,
  partitionInventoryValue,
} from './inventory-valuation.js';
import { roundMoney } from '../lib/money.js';
import { enqueueSyncInTransaction, type EnqueueSyncContext } from './sync/enqueue.js';

type SerialDb = DatabaseInstance;

/** Serial identity is case-insensitive at every API and persistence boundary. */
export function normalizeSerialNumber(value: string): string {
  return value.trim().normalize('NFKC').toLocaleUpperCase('en-US');
}

export function normalizeSerialReceiptNumbers(input: {
  tracksSerials: boolean;
  normalizedQuantity: number;
  serialNumbers?: readonly string[] | undefined;
}): string[] {
  const serialNumbers = (input.serialNumbers ?? []).map(normalizeSerialNumber);
  if (!input.tracksSerials) {
    if (serialNumbers.length > 0) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PRODUCT_SERIAL_TRACKING_REQUIRED',
        message: 'Serial numbers can only be supplied for a serialized product',
      });
    }
    return [];
  }

  const requiredCount = assertWholeUnitCount(input.normalizedQuantity);
  if (
    serialNumbers.some(serialNumber => serialNumber.length === 0) ||
    new Set(serialNumbers).size !== serialNumbers.length
  ) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PRODUCT_SERIAL_DUPLICATE',
      message: 'Serial numbers must be non-empty and unique within a receipt',
    });
  }
  if (serialNumbers.length !== requiredCount) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PRODUCT_SERIAL_SELECTION_REQUIRED',
      message: 'Provide exactly one serial number per received serialized unit',
      details: { requiredCount, suppliedCount: serialNumbers.length },
    });
  }
  return serialNumbers;
}

function assertWholeUnitCount(quantity: number): number {
  if (!Number.isInteger(quantity) || quantity <= 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED',
      message: 'Serialized products must be sold as whole base units',
      details: { quantity },
    });
  }
  return quantity;
}

function enqueueSerialSnapshot(
  syncContext: EnqueueSyncContext | undefined,
  serial: Record<string, unknown>,
  operation: 'create' | 'update'
): void {
  if (!syncContext || typeof serial.id !== 'string') return;
  enqueueSyncInTransaction(syncContext, {
    entityType: 'product_serials',
    entityId: serial.id,
    operation,
    data: serial,
  });
}

function enqueueSaleItemSerialSnapshot(
  syncContext: EnqueueSyncContext | undefined,
  row: Record<string, unknown>
): void {
  if (!syncContext || typeof row.id !== 'string') return;
  enqueueSyncInTransaction(syncContext, {
    entityType: 'sale_item_serials',
    entityId: row.id,
    operation: 'create',
    data: row,
  });
}

function insertProductSerialEvent(
  db: SerialDb,
  input: {
    tenantId: string;
    productSerialId: string;
    productId: string;
    siteId: string;
    serialNumber: string;
    eventType: ProductSerialEventType;
    previousStatus: ProductSerialStatus | null;
    nextStatus: ProductSerialStatus;
    unitCost: number;
    purchaseItemId: string | null;
    reason: string | null;
    actorId: string | null;
    occurredAt: string;
  },
  syncContext?: EnqueueSyncContext | undefined
) {
  const row = {
    id: nanoid(),
    tenantId: input.tenantId,
    productSerialId: input.productSerialId,
    productId: input.productId,
    siteId: input.siteId,
    serialNumber: input.serialNumber,
    eventType: input.eventType,
    previousStatus: input.previousStatus,
    nextStatus: input.nextStatus,
    unitCost: roundMoney(input.unitCost),
    purchaseItemId: input.purchaseItemId,
    reason: input.reason,
    actorId: input.actorId,
    occurredAt: input.occurredAt,
    createdAt: input.occurredAt,
  };
  db.insert(productSerialEvents).values(row).run();
  if (syncContext) {
    enqueueSyncInTransaction(syncContext, {
      entityType: 'product_serial_events',
      entityId: row.id,
      operation: 'create',
      data: row,
    });
  }
  return row;
}

export function receiveProductSerialUnits(
  db: SerialDb,
  input: {
    tenantId: string;
    siteId: string;
    productId: string;
    serialNumbers: string[];
    unitCost: number;
    /** Purchase-unit totals may contain a cent not representable by a rounded base cost. */
    totalCost?: number;
    warrantyExpiresAt: string | null;
    notes: string | null;
    sourcePurchaseItemId?: string | null;
    actorId?: string | null;
    now: string;
    syncContext?: EnqueueSyncContext | undefined;
  }
) {
  const normalizedSerialNumbers = input.serialNumbers.map(normalizeSerialNumber);
  if (
    normalizedSerialNumbers.some(serialNumber => serialNumber.length === 0) ||
    new Set(normalizedSerialNumbers).size !== normalizedSerialNumbers.length
  ) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PRODUCT_SERIAL_DUPLICATE',
      message: 'Serial numbers must be non-empty and unique within a receipt',
    });
  }

  const existing = db
    .select()
    .from(productSerials)
    .where(
      and(
        eq(productSerials.tenantId, input.tenantId),
        eq(productSerials.productId, input.productId),
        inArray(productSerials.serialNumber, normalizedSerialNumbers)
      )
    )
    .all();

  const conflicting = existing.filter(row => row.status !== 'returned_to_supplier');
  if (conflicting.length > 0) {
    const conflicts = conflicting.map(row => ({
      serialNumber: row.serialNumber,
      status: row.status,
    }));
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_DUPLICATE',
      message: `Serial numbers already exist for this product: ${conflicts
        .map(conflict => `${conflict.serialNumber} (${conflict.status})`)
        .join(', ')}`,
      details: {
        serialNumbers: conflicting.map(row => row.serialNumber),
        conflicts,
      },
    });
  }

  const reactivableByNumber = new Map(existing.map(row => [row.serialNumber, row]));
  const values =
    input.totalCost === undefined
      ? null
      : inventoryValueGuard(() =>
          partitionInventoryValue(
            input.totalCost!,
            normalizedSerialNumbers.map(() => 1)
          )
        );

  const result: Array<typeof productSerials.$inferSelect> = [];
  for (let index = 0; index < normalizedSerialNumbers.length; index++) {
    const serialNumber = normalizedSerialNumbers[index]!;
    const resolvedUnitCost = values?.[index] ?? roundMoney(input.unitCost);
    const prev = reactivableByNumber.get(serialNumber);

    if (prev) {
      const nextSyncVersion = (prev.syncVersion ?? 0) + 1;
      const applied = db
        .update(productSerials)
        .set({
          currentSiteId: input.siteId,
          sourcePurchaseItemId: input.sourcePurchaseItemId ?? null,
          status: 'in_stock',
          stockStatusBeforeMissing: null,
          saleItemId: null,
          unitCost: resolvedUnitCost,
          warrantyExpiresAt: input.warrantyExpiresAt,
          receivedAt: input.now,
          soldAt: null,
          returnedAt: null,
          notes: input.notes,
          syncStatus: 'pending',
          syncVersion: nextSyncVersion,
          updatedAt: input.now,
        })
        .where(
          and(
            eq(productSerials.id, prev.id),
            eq(productSerials.tenantId, input.tenantId),
            eq(productSerials.productId, input.productId),
            eq(productSerials.status, 'returned_to_supplier'),
            eq(productSerials.custodyVersion, prev.custodyVersion)
          )
        )
        .run();
      if (applied.changes !== 1) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PRODUCT_SERIAL_DUPLICATE',
          message: `Serial number ${serialNumber} changed during reactivation`,
          details: { serialNumbers: [serialNumber] },
        });
      }
      // Re-read after UPDATE so the sync snapshot carries the trigger-bumped custodyVersion.
      const updated = db
        .select()
        .from(productSerials)
        .where(and(eq(productSerials.id, prev.id), eq(productSerials.tenantId, input.tenantId)))
        .get()!;
      insertProductSerialEvent(
        db,
        {
          tenantId: input.tenantId,
          productSerialId: updated.id,
          productId: input.productId,
          siteId: input.siteId,
          serialNumber,
          eventType: 'reactivated',
          previousStatus: 'returned_to_supplier',
          nextStatus: 'in_stock',
          unitCost: resolvedUnitCost,
          purchaseItemId: input.sourcePurchaseItemId ?? null,
          reason: input.notes,
          actorId: input.actorId ?? null,
          occurredAt: input.now,
        },
        input.syncContext
      );
      enqueueSerialSnapshot(input.syncContext, updated, 'update');
      result.push(updated);
    } else {
      const row = {
        id: nanoid(),
        tenantId: input.tenantId,
        currentSiteId: input.siteId,
        productId: input.productId,
        sourcePurchaseItemId: input.sourcePurchaseItemId ?? null,
        serialNumber,
        status: 'in_stock' as const,
        custodyVersion: 0,
        stockStatusBeforeMissing: null,
        saleItemId: null,
        unitCost: resolvedUnitCost,
        warrantyExpiresAt: input.warrantyExpiresAt,
        receivedAt: input.now,
        soldAt: null,
        returnedAt: null,
        notes: input.notes,
        syncStatus: 'pending' as const,
        syncVersion: 1,
        createdAt: input.now,
        updatedAt: input.now,
      };
      db.insert(productSerials).values(row).run();
      insertProductSerialEvent(
        db,
        {
          tenantId: input.tenantId,
          productSerialId: row.id,
          productId: input.productId,
          siteId: input.siteId,
          serialNumber,
          eventType: 'received',
          previousStatus: null,
          nextStatus: 'in_stock',
          unitCost: resolvedUnitCost,
          purchaseItemId: input.sourcePurchaseItemId ?? null,
          reason: input.notes,
          actorId: input.actorId ?? null,
          occurredAt: input.now,
        },
        input.syncContext
      );
      enqueueSerialSnapshot(input.syncContext, row, 'create');
      result.push(row);
    }
  }
  return result;
}

function enqueueSerialTransferSnapshot(
  syncContext: EnqueueSyncContext | undefined,
  row: Record<string, unknown>
): void {
  if (!syncContext || typeof row.id !== 'string') return;
  enqueueSyncInTransaction(syncContext, {
    entityType: 'product_serial_transfers',
    entityId: row.id,
    operation: 'create',
    data: row,
  });
}

export function assignProductSerialsToTransferLine(
  db: SerialDb,
  input: {
    tenantId: string;
    fromSiteId: string;
    toSiteId: string;
    productId: string;
    transferOrderItemId: string;
    serialIds: readonly string[];
    quantity: number;
    deferred: boolean;
    now: string;
    syncContext?: EnqueueSyncContext | undefined;
  }
): void {
  const requiredCount = assertWholeUnitCount(input.quantity);
  const uniqueIds = [...new Set(input.serialIds)];
  if (uniqueIds.length !== requiredCount || uniqueIds.length !== input.serialIds.length) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PRODUCT_SERIAL_SELECTION_REQUIRED',
      message: 'Select exactly one unique serial number per transferred unit',
      details: { requiredCount, selectedCount: uniqueIds.length },
    });
  }

  const rows = db
    .select()
    .from(productSerials)
    .where(
      and(
        eq(productSerials.tenantId, input.tenantId),
        eq(productSerials.currentSiteId, input.fromSiteId),
        eq(productSerials.productId, input.productId),
        inArray(productSerials.id, uniqueIds),
        or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))
      )
    )
    .all();
  if (rows.length !== requiredCount) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'A selected serial number is unavailable at the transfer origin',
      details: { requiredCount, availableCount: rows.length },
    });
  }

  for (const serial of rows) {
    const next = {
      ...serial,
      currentSiteId: input.deferred ? input.fromSiteId : input.toSiteId,
      status: input.deferred ? ('in_transit' as const) : serial.status,
      syncStatus: 'pending' as const,
      syncVersion: (serial.syncVersion ?? 0) + 1,
      updatedAt: input.now,
    };
    const applied = db
      .update(productSerials)
      .set({
        currentSiteId: next.currentSiteId,
        status: next.status,
        syncStatus: 'pending',
        syncVersion: next.syncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(productSerials.id, serial.id),
          eq(productSerials.tenantId, input.tenantId),
          eq(productSerials.currentSiteId, input.fromSiteId),
          or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))
        )
      )
      .run();
    if (applied.changes !== 1) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'A serialized unit changed during transfer creation',
      });
    }
    const bridge = {
      id: nanoid(),
      tenantId: input.tenantId,
      transferOrderItemId: input.transferOrderItemId,
      productSerialId: serial.id,
      serialNumber: serial.serialNumber,
      createdAt: input.now,
    };
    db.insert(productSerialTransfers).values(bridge).run();
    enqueueSerialSnapshot(input.syncContext, next, 'update');
    enqueueSerialTransferSnapshot(input.syncContext, bridge);
  }
}

export function receiveTransferredProductSerials(
  db: SerialDb,
  input: {
    tenantId: string;
    transferOrderItemId: string;
    productId: string;
    fromSiteId: string;
    toSiteId: string;
    quantity: number;
    now: string;
    syncContext?: EnqueueSyncContext | undefined;
  }
): string[] {
  const requiredCount = assertWholeUnitCount(input.quantity);
  const rows = db
    .select({ serial: productSerials })
    .from(productSerialTransfers)
    .innerJoin(productSerials, eq(productSerialTransfers.productSerialId, productSerials.id))
    .where(
      and(
        eq(productSerialTransfers.tenantId, input.tenantId),
        eq(productSerialTransfers.transferOrderItemId, input.transferOrderItemId),
        eq(productSerials.productId, input.productId),
        eq(productSerials.currentSiteId, input.fromSiteId),
        eq(productSerials.status, 'in_transit')
      )
    )
    .all();
  if (rows.length !== requiredCount) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'Transferred serial identities no longer match the shipment',
      details: { requiredCount, availableCount: rows.length },
    });
  }
  for (const { serial } of rows) {
    const next = {
      ...serial,
      currentSiteId: input.toSiteId,
      status: 'in_stock' as const,
      syncStatus: 'pending' as const,
      syncVersion: (serial.syncVersion ?? 0) + 1,
      updatedAt: input.now,
    };
    const applied = db
      .update(productSerials)
      .set({
        currentSiteId: input.toSiteId,
        status: 'in_stock',
        syncStatus: 'pending',
        syncVersion: next.syncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(productSerials.id, serial.id),
          eq(productSerials.tenantId, input.tenantId),
          eq(productSerials.currentSiteId, input.fromSiteId),
          eq(productSerials.productId, input.productId),
          eq(productSerials.status, 'in_transit')
        )
      )
      .run();
    if (applied.changes !== 1) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'A serialized unit changed while receiving the transfer',
      });
    }
    enqueueSerialSnapshot(input.syncContext, next, 'update');
  }
  return rows.map(row => row.serial.id);
}

export function reverseTransferredProductSerials(
  db: SerialDb,
  input: {
    tenantId: string;
    transferOrderItemId: string;
    productId: string;
    fromSiteId: string;
    toSiteId: string;
    quantity: number;
    wasInTransit: boolean;
    now: string;
    syncContext?: EnqueueSyncContext | undefined;
  }
): string[] {
  const requiredCount = assertWholeUnitCount(input.quantity);
  const rows = db
    .select({ serial: productSerials })
    .from(productSerialTransfers)
    .innerJoin(productSerials, eq(productSerialTransfers.productSerialId, productSerials.id))
    .where(
      and(
        eq(productSerialTransfers.tenantId, input.tenantId),
        eq(productSerialTransfers.transferOrderItemId, input.transferOrderItemId),
        eq(productSerials.productId, input.productId),
        eq(productSerials.currentSiteId, input.wasInTransit ? input.fromSiteId : input.toSiteId),
        ...(input.wasInTransit
          ? [eq(productSerials.status, 'in_transit')]
          : [or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))!])
      )
    )
    .all();
  if (rows.length !== requiredCount) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'Transferred serial identities are no longer available to reverse',
      details: { requiredCount, availableCount: rows.length },
    });
  }
  for (const { serial } of rows) {
    const nextStatus = input.wasInTransit ? ('in_stock' as const) : serial.status;
    const next = {
      ...serial,
      currentSiteId: input.fromSiteId,
      status: nextStatus,
      syncStatus: 'pending' as const,
      syncVersion: (serial.syncVersion ?? 0) + 1,
      updatedAt: input.now,
    };
    const applied = db
      .update(productSerials)
      .set({
        currentSiteId: input.fromSiteId,
        status: nextStatus,
        syncStatus: 'pending',
        syncVersion: next.syncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(productSerials.id, serial.id),
          eq(productSerials.tenantId, input.tenantId),
          eq(productSerials.productId, input.productId),
          eq(productSerials.currentSiteId, input.wasInTransit ? input.fromSiteId : input.toSiteId),
          ...(input.wasInTransit
            ? [eq(productSerials.status, 'in_transit')]
            : [or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))!])
        )
      )
      .run();
    if (applied.changes !== 1) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'A serialized unit changed while reversing the transfer',
      });
    }
    enqueueSerialSnapshot(input.syncContext, next, 'update');
  }
  return rows.map(row => row.serial.id);
}

export function returnPurchasedProductSerials(
  db: SerialDb,
  input: {
    tenantId: string;
    siteId: string;
    purchaseItemId: string;
    productId: string;
    serialIds?: readonly string[] | undefined;
    quantity: number;
    reason?: string | null;
    actorId?: string | null;
    onValue?: (totalCost: number) => void;
    now: string;
    syncContext?: EnqueueSyncContext | undefined;
  }
): string[] {
  const requiredCount = assertWholeUnitCount(input.quantity);
  const selectedIds = input.serialIds ? [...new Set(input.serialIds)] : [];
  const filters = [
    eq(productSerials.tenantId, input.tenantId),
    eq(productSerials.currentSiteId, input.siteId),
    eq(productSerials.productId, input.productId),
    eq(productSerials.sourcePurchaseItemId, input.purchaseItemId),
    or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))!,
  ];
  if (input.serialIds) {
    if (selectedIds.length !== requiredCount || selectedIds.length !== input.serialIds.length) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PRODUCT_SERIAL_SELECTION_REQUIRED',
        message: 'Select exactly one unique serial number per returned unit',
        details: { requiredCount, selectedCount: selectedIds.length },
      });
    }
    filters.push(inArray(productSerials.id, selectedIds));
  }
  const rows = db
    .select()
    .from(productSerials)
    .where(and(...filters))
    .all();
  if (rows.length !== requiredCount) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'Purchased serial identities are no longer available at the receiving site',
      details: { requiredCount, availableCount: rows.length },
    });
  }
  for (const serial of rows) {
    const nextSyncVersion = (serial.syncVersion ?? 0) + 1;
    const applied = db
      .update(productSerials)
      .set({
        status: 'returned_to_supplier',
        syncStatus: 'pending',
        syncVersion: nextSyncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(productSerials.id, serial.id),
          eq(productSerials.tenantId, input.tenantId),
          eq(productSerials.currentSiteId, input.siteId),
          eq(productSerials.productId, input.productId),
          eq(productSerials.sourcePurchaseItemId, input.purchaseItemId),
          eq(productSerials.custodyVersion, serial.custodyVersion),
          or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))
        )
      )
      .run();
    if (applied.changes !== 1) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'A serialized unit changed while returning it to the supplier',
      });
    }
    const updated = db
      .select()
      .from(productSerials)
      .where(and(eq(productSerials.id, serial.id), eq(productSerials.tenantId, input.tenantId)))
      .get()!;
    insertProductSerialEvent(
      db,
      {
        tenantId: input.tenantId,
        productSerialId: serial.id,
        productId: input.productId,
        siteId: input.siteId,
        serialNumber: serial.serialNumber,
        eventType: 'returned_to_supplier',
        previousStatus: serial.status,
        nextStatus: 'returned_to_supplier',
        unitCost: serial.unitCost,
        purchaseItemId: input.purchaseItemId,
        reason: input.reason ?? null,
        actorId: input.actorId ?? null,
        occurredAt: input.now,
      },
      input.syncContext
    );
    enqueueSerialSnapshot(input.syncContext, updated, 'update');
  }
  input.onValue?.(
    inventoryValueGuard(() => addInventoryValues(...rows.map(row => roundMoney(row.unitCost))))
  );
  return rows.map(row => row.id);
}

export function markProductSerialDefective(
  db: SerialDb,
  input: {
    tenantId: string;
    serialId: string;
    reason: string;
    actorId: string;
    operationId?: string | undefined;
    now: string;
    syncContext?: EnqueueSyncContext | undefined;
  }
) {
  const serial = db
    .select()
    .from(productSerials)
    .where(and(eq(productSerials.id, input.serialId), eq(productSerials.tenantId, input.tenantId)))
    .get();
  if (!serial) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'PRODUCT_SERIAL_NOT_FOUND',
      message: 'Serial number not found for this tenant',
      details: { serialId: input.serialId },
    });
  }

  const site = db
    .select({ id: sites.id, isActive: sites.isActive })
    .from(sites)
    .where(and(eq(sites.id, serial.currentSiteId), eq(sites.tenantId, input.tenantId)))
    .get();
  if (!site || site.isActive === false) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'AUTHORITY_SITE_NOT_FOUND',
      message: 'Pairing site was not found for this tenant',
      details: { siteId: serial.currentSiteId },
    });
  }

  if (
    (serial.status !== 'in_stock' && serial.status !== 'returned') ||
    serial.saleItemId !== null
  ) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: `Serial number ${serial.serialNumber} cannot be marked defective from status ${serial.status}`,
      details: { serialNumber: serial.serialNumber, status: serial.status },
    });
  }

  // Read both balances before mutating stock so tenant-wide previousStock stays exact.
  const siteBalance = db
    .select({ onHand: inventoryBalances.onHand })
    .from(inventoryBalances)
    .where(
      and(
        eq(inventoryBalances.tenantId, input.tenantId),
        eq(inventoryBalances.siteId, serial.currentSiteId),
        eq(inventoryBalances.productId, serial.productId)
      )
    )
    .get();
  const siteOnHand = siteBalance?.onHand ?? 0;
  const previousStock = getProductStockTotal(db, input.tenantId, serial.productId);
  if (siteOnHand < 1 || previousStock < 1) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'INVENTORY_ADJUSTMENT_SITE_STOCK_INSUFFICIENT',
      message: 'Site balance is insufficient to write off this serialized unit',
      details: { siteId: serial.currentSiteId, productId: serial.productId, siteOnHand },
    });
  }

  const nextSyncVersion = (serial.syncVersion ?? 0) + 1;
  const applied = db
    .update(productSerials)
    .set({
      status: 'defective',
      notes: input.reason,
      syncStatus: 'pending',
      syncVersion: nextSyncVersion,
      updatedAt: input.now,
    })
    .where(
      and(
        eq(productSerials.id, serial.id),
        eq(productSerials.tenantId, input.tenantId),
        eq(productSerials.currentSiteId, serial.currentSiteId),
        eq(productSerials.productId, serial.productId),
        eq(productSerials.custodyVersion, serial.custodyVersion),
        or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))
      )
    )
    .run();
  if (applied.changes !== 1) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: `Serial number ${serial.serialNumber} changed while marking it defective`,
      details: { serialNumber: serial.serialNumber, status: serial.status },
    });
  }

  const updated = db
    .select()
    .from(productSerials)
    .where(and(eq(productSerials.id, serial.id), eq(productSerials.tenantId, input.tenantId)))
    .get()!;

  applyInventoryBalanceDelta(db, {
    tenantId: input.tenantId,
    siteId: serial.currentSiteId,
    productId: serial.productId,
    delta: -1,
    serialAware: true,
    now: input.now,
  });

  const costCents = serialValueCents(serial.unitCost);
  const valueDeltaCents = costCents === 0 ? 0 : -costCents;
  const movementId = nanoid();
  const movementRow = {
    id: movementId,
    tenantId: input.tenantId,
    productId: serial.productId,
    siteId: serial.currentSiteId,
    type: 'adjustment' as const,
    inventoryValueDeltaCents: valueDeltaCents,
    cogsValueDeltaCents: valueDeltaCents,
    quantity: 1,
    previousStock,
    newStock: previousStock - 1,
    reference: `serial-defective:${serial.id}`,
    notes: `Serial ${serial.serialNumber} defective: ${input.reason}`,
    createdBy: input.actorId,
    syncStatus: 'pending' as const,
    syncVersion: 1,
    createdAt: input.now,
  };
  db.insert(inventoryMovements).values(movementRow).run();

  insertProductSerialEvent(
    db,
    {
      tenantId: input.tenantId,
      productSerialId: serial.id,
      productId: serial.productId,
      siteId: serial.currentSiteId,
      serialNumber: serial.serialNumber,
      eventType: 'marked_defective',
      previousStatus: serial.status,
      nextStatus: 'defective',
      unitCost: serial.unitCost,
      purchaseItemId: serial.sourcePurchaseItemId,
      reason: input.reason,
      actorId: input.actorId,
      occurredAt: input.now,
    },
    input.syncContext
  );

  enqueueSerialSnapshot(input.syncContext, updated, 'update');
  if (input.syncContext) {
    enqueueSyncInTransaction(input.syncContext, {
      entityType: 'inventory_movements',
      entityId: movementId,
      operation: 'create',
      data: {
        id: movementId,
        productId: serial.productId,
        quantity: 1,
        inventoryValueDeltaCents: valueDeltaCents,
        cogsValueDeltaCents: valueDeltaCents,
      },
    });
  }

  writeAuditLog({
    tx: db,
    tenantId: input.tenantId,
    actorId: input.actorId,
    action: 'inventory.serial.mark_defective',
    resourceType: 'product',
    resourceId: serial.productId,
    before: {
      serialId: serial.id,
      serialNumber: serial.serialNumber,
      siteId: serial.currentSiteId,
      status: serial.status,
    },
    after: {
      serialId: updated.id,
      serialNumber: updated.serialNumber,
      siteId: updated.currentSiteId,
      status: updated.status,
    },
    metadata: {
      reason: input.reason,
      movementId,
      unitCost: serial.unitCost,
    },
    ...(input.operationId ? { operationId: input.operationId } : {}),
  });

  return updated;
}

export function assignProductSerialsToSaleLine(
  db: SerialDb,
  input: {
    tenantId: string;
    siteId: string;
    productId: string;
    saleItemId: string;
    serialIds: string[];
    normalizedQuantity: number;
    targetStatus: 'reserved' | 'sold';
    now: string;
    syncContext?: EnqueueSyncContext;
  }
): number {
  const requiredCount = assertWholeUnitCount(input.normalizedQuantity);
  const uniqueIds = [...new Set(input.serialIds)];
  if (uniqueIds.length !== requiredCount || uniqueIds.length !== input.serialIds.length) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PRODUCT_SERIAL_SELECTION_REQUIRED',
      message: 'Select exactly one unique serial number per serialized unit',
      details: { requiredCount, selectedCount: uniqueIds.length },
    });
  }

  const selected = db
    .select()
    .from(productSerials)
    .where(
      and(
        eq(productSerials.tenantId, input.tenantId),
        eq(productSerials.currentSiteId, input.siteId),
        eq(productSerials.productId, input.productId),
        inArray(productSerials.id, uniqueIds),
        or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))
      )
    )
    .all();
  if (selected.length !== requiredCount) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'A selected serial number is unavailable at this sale site',
      details: { requiredCount, availableCount: selected.length },
    });
  }

  for (const serial of selected) {
    const next = {
      ...serial,
      status: input.targetStatus,
      saleItemId: input.saleItemId,
      soldAt: input.targetStatus === 'sold' ? input.now : null,
      returnedAt: null,
      syncStatus: 'pending' as const,
      syncVersion: (serial.syncVersion ?? 0) + 1,
      updatedAt: input.now,
    };
    const applied = db
      .update(productSerials)
      .set({
        status: next.status,
        saleItemId: next.saleItemId,
        soldAt: next.soldAt,
        returnedAt: null,
        syncStatus: 'pending',
        syncVersion: next.syncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(productSerials.id, serial.id),
          eq(productSerials.tenantId, input.tenantId),
          eq(productSerials.currentSiteId, input.siteId),
          eq(productSerials.productId, input.productId),
          or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))
        )
      )
      .run();
    if (applied.changes !== 1) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'A selected serial number changed during checkout',
      });
    }

    const historyRow = {
      id: nanoid(),
      tenantId: input.tenantId,
      saleItemId: input.saleItemId,
      productSerialId: serial.id,
      serialNumber: serial.serialNumber,
      costCents: serialValueCents(serial.unitCost),
      createdAt: input.now,
    };
    db.insert(saleItemSerials).values(historyRow).run();
    enqueueSaleItemSerialSnapshot(input.syncContext, historyRow);
    enqueueSerialSnapshot(input.syncContext, next, 'update');
  }
  return inventoryValueGuard(() =>
    addInventoryValues(
      ...selected.map(serial => fromInventoryCents(serialValueCents(serial.unitCost)))
    )
  );
}

export function transitionSaleSerials(
  db: SerialDb,
  input: {
    tenantId: string;
    saleItemIds: string[];
    from: ProductSerialStatus;
    to: ProductSerialStatus;
    now: string;
    clearSaleItem?: boolean;
    syncContext?: EnqueueSyncContext;
  }
): string[] {
  if (input.saleItemIds.length === 0) return [];
  const serializedLines = db
    .select({
      saleItemId: saleItems.id,
      quantity: saleItems.quantity,
      unitEquivalence: saleItems.unitEquivalence,
    })
    .from(saleItems)
    .innerJoin(sales, and(eq(saleItems.saleId, sales.id), eq(sales.tenantId, input.tenantId)))
    .innerJoin(
      products,
      and(eq(saleItems.productId, products.id), eq(products.tenantId, input.tenantId))
    )
    .where(and(inArray(saleItems.id, input.saleItemIds), eq(products.tracksSerials, true)))
    .all();
  const expectedSerialCount = serializedLines.reduce(
    (total, line) => total + assertWholeUnitCount(line.quantity * line.unitEquivalence),
    0
  );
  const historyRows = db
    .select({
      saleItemId: saleItemSerials.saleItemId,
      productSerialId: saleItemSerials.productSerialId,
      costCents: saleItemSerials.costCents,
      productId: saleItems.productId,
      siteId: cashSessions.siteId,
    })
    .from(saleItemSerials)
    .innerJoin(saleItems, eq(saleItems.id, saleItemSerials.saleItemId))
    .innerJoin(sales, and(eq(sales.id, saleItems.saleId), eq(sales.tenantId, input.tenantId)))
    .leftJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, input.tenantId))
    )
    .where(
      and(
        eq(saleItemSerials.tenantId, input.tenantId),
        inArray(saleItemSerials.saleItemId, input.saleItemIds)
      )
    )
    .all();
  if (historyRows.length !== expectedSerialCount) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'Serialized sale provenance no longer matches the recorded sale quantity',
      details: { expectedCount: expectedSerialCount, historyCount: historyRows.length },
    });
  }
  if (historyRows.length === 0) return [];

  const serialIds = [...new Set(historyRows.map(row => row.productSerialId))];
  const rows = db
    .select()
    .from(productSerials)
    .where(
      and(
        eq(productSerials.tenantId, input.tenantId),
        inArray(productSerials.id, serialIds),
        inArray(productSerials.saleItemId, input.saleItemIds),
        eq(productSerials.status, input.from)
      )
    )
    .all();
  if (rows.length !== serialIds.length) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
      message: 'Serialized sale provenance no longer matches the current unit registry',
      details: { expectedCount: serialIds.length, availableCount: rows.length },
    });
  }
  const historyBySerial = new Map(historyRows.map(row => [row.productSerialId, row]));
  for (const serial of rows) {
    const history = historyBySerial.get(serial.id)!;
    if (
      history.saleItemId !== serial.saleItemId ||
      history.productId !== serial.productId ||
      ((history.costCents !== null || history.siteId !== null) &&
        history.siteId !== serial.currentSiteId)
    ) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'Serialized sale provenance changed product, line or site',
      });
    }
    assertSerialValueUnchanged(serial.unitCost, history.costCents);
    const next = {
      ...serial,
      status: input.to,
      saleItemId: input.clearSaleItem ? null : serial.saleItemId,
      soldAt: input.to === 'sold' ? input.now : input.clearSaleItem ? null : serial.soldAt,
      returnedAt: input.to === 'returned' ? input.now : null,
      syncStatus: 'pending' as const,
      syncVersion: (serial.syncVersion ?? 0) + 1,
      updatedAt: input.now,
    };
    const applied = db
      .update(productSerials)
      .set({
        status: next.status,
        saleItemId: next.saleItemId,
        soldAt: next.soldAt,
        returnedAt: next.returnedAt,
        syncStatus: 'pending',
        syncVersion: next.syncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(productSerials.id, serial.id),
          eq(productSerials.tenantId, input.tenantId),
          eq(productSerials.status, input.from)
        )
      )
      .run();
    if (applied.changes !== 1) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_UNAVAILABLE',
        message: 'A serialized unit changed during the sale lifecycle transition',
      });
    }
    enqueueSerialSnapshot(input.syncContext, next, 'update');
  }
  return rows.map(row => row.id);
}

export function listProductSerialUnits(
  db: SerialDb,
  input: { tenantId: string; siteId: string; productId: string; sellableOnly: boolean }
) {
  return db
    .select()
    .from(productSerials)
    .where(
      and(
        eq(productSerials.tenantId, input.tenantId),
        eq(productSerials.currentSiteId, input.siteId),
        eq(productSerials.productId, input.productId),
        ...(input.sellableOnly
          ? [or(eq(productSerials.status, 'in_stock'), eq(productSerials.status, 'returned'))!]
          : [])
      )
    )
    .orderBy(productSerials.serialNumber)
    .all();
}

export function lookupProductSerialWarranty(
  db: SerialDb,
  input: { tenantId: string; serialNumber: string }
) {
  const registryRows = db
    .select({
      id: productSerials.id,
      serialNumber: productSerials.serialNumber,
      status: productSerials.status,
      currentSiteId: productSerials.currentSiteId,
      receivedAt: productSerials.receivedAt,
      soldAt: productSerials.soldAt,
      returnedAt: productSerials.returnedAt,
      warrantyExpiresAt: productSerials.warrantyExpiresAt,
      productId: products.id,
      productName: products.name,
      productSku: products.sku,
      saleId: sales.id,
      saleNumber: sales.saleNumber,
      customerId: customers.id,
      customerName: customers.name,
      currentSiteName: sites.name,
    })
    .from(productSerials)
    .innerJoin(products, eq(productSerials.productId, products.id))
    .innerJoin(sites, eq(productSerials.currentSiteId, sites.id))
    .leftJoin(saleItems, eq(productSerials.saleItemId, saleItems.id))
    .leftJoin(sales, eq(saleItems.saleId, sales.id))
    .leftJoin(customers, eq(sales.customerId, customers.id))
    .where(
      and(
        eq(productSerials.tenantId, input.tenantId),
        eq(productSerials.serialNumber, normalizeSerialNumber(input.serialNumber))
      )
    )
    .all();

  return registryRows.map(registry => {
    const history = db
      .select({
        saleItemSerialId: saleItemSerials.id,
        saleItemId: saleItemSerials.saleItemId,
        saleId: sales.id,
        saleNumber: sales.saleNumber,
        saleStatus: sales.status,
        paymentStatus: sales.paymentStatus,
        customerId: customers.id,
        customerName: customers.name,
        soldAt: sales.createdAt,
      })
      .from(saleItemSerials)
      .innerJoin(saleItems, eq(saleItemSerials.saleItemId, saleItems.id))
      .innerJoin(sales, eq(saleItems.saleId, sales.id))
      .leftJoin(customers, eq(sales.customerId, customers.id))
      .where(
        and(
          eq(saleItemSerials.tenantId, input.tenantId),
          eq(saleItemSerials.productSerialId, registry.id)
        )
      )
      .orderBy(sales.createdAt)
      .all();

    const events = db
      .select({
        id: productSerialEvents.id,
        eventType: productSerialEvents.eventType,
        previousStatus: productSerialEvents.previousStatus,
        nextStatus: productSerialEvents.nextStatus,
        siteId: productSerialEvents.siteId,
        siteName: sites.name,
        unitCost: productSerialEvents.unitCost,
        purchaseId: purchases.id,
        purchaseNumber: purchases.purchaseNumber,
        reason: productSerialEvents.reason,
        actorId: productSerialEvents.actorId,
        actorName: users.name,
        occurredAt: productSerialEvents.occurredAt,
      })
      .from(productSerialEvents)
      .leftJoin(sites, eq(productSerialEvents.siteId, sites.id))
      .leftJoin(purchaseItems, eq(productSerialEvents.purchaseItemId, purchaseItems.id))
      .leftJoin(purchases, eq(purchaseItems.purchaseId, purchases.id))
      .leftJoin(users, eq(productSerialEvents.actorId, users.id))
      .where(
        and(
          eq(productSerialEvents.tenantId, input.tenantId),
          eq(productSerialEvents.productSerialId, registry.id)
        )
      )
      .orderBy(asc(productSerialEvents.occurredAt), sql`product_serial_events.rowid ASC`)
      .all();

    return { ...registry, history, events };
  });
}

export function listSaleItemSerialNumbers(
  db: SerialDb,
  input: { tenantId: string; saleItemIds: string[] }
): Map<string, string[]> {
  if (input.saleItemIds.length === 0) return new Map();
  const rows = db
    .select({
      saleItemId: saleItemSerials.saleItemId,
      serialNumber: saleItemSerials.serialNumber,
    })
    .from(saleItemSerials)
    .where(
      and(
        eq(saleItemSerials.tenantId, input.tenantId),
        inArray(saleItemSerials.saleItemId, input.saleItemIds)
      )
    )
    .orderBy(saleItemSerials.serialNumber)
    .all();
  const bySaleItem = new Map<string, string[]>();
  for (const row of rows) {
    const serialNumbers = bySaleItem.get(row.saleItemId) ?? [];
    serialNumbers.push(row.serialNumber);
    bySaleItem.set(row.saleItemId, serialNumbers);
  }
  return bySaleItem;
}
