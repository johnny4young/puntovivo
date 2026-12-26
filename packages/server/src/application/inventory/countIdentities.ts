/** Exact physical identity counts; every write runs inside the count command transaction. */
import { inventoryValueGuard } from '../../services/inventory-value-errors.js';
import {
  addInventoryValues,
  allocateInventoryValue,
  fromInventoryCents,
  legacyInventoryValue,
  toInventoryCents,
} from '../../services/inventory-valuation.js';
import type { InventoryValueDelta } from '../../services/product-valuation.js';
import { TRPCError } from '@trpc/server';
import { roundQuantity } from '@puntovivo/shared/unit-math';
import { and, eq, inArray, ne, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  inventoryCountIdentities,
  inventoryCountLines,
  inventoryLots,
  productSerials,
} from '../../db/schema.js';
import { ServerErrorWithCode, throwServerError } from '../../lib/errorCodes.js';
import { normalizeSerialNumber } from '../../services/product-serials.js';
import { writeInventoryLotEvent } from '../../services/pharmacy/lot-events.js';
import { enqueueSyncInTransaction, type EnqueueSyncContext } from '../../services/sync/enqueue.js';
import {
  recordControlledStockMovementsInFneLedger,
  type FneLedgerMovement,
} from '../pharmacy/fne.js';

/** Snapshot mode is frozen on the count line, not inferred on read from a mutable product. */
export type CountTrackingMode = 'aggregate' | 'lots' | 'serials';
/** Operator observations identify known physical stock, never create receiving provenance. */
export interface CountIdentityObservation {
  code: string;
  quantity: number;
}
/** Uniform identity projection; sync acknowledgement metadata is deliberately excluded. */
interface CountSource {
  sourceId: string;
  code: string;
  expectedQuantity: number;
  expectedStatus: string;
  expectedCustodyVersion: number;
  expectedValueCents: number;
  expiresAt: string | null;
  unitCost: number;
  stockStatusBeforeMissing: string | null;
}
const MAX_IDENTITIES = 10_000;
const MAX_AUDIT_IDENTITY_OBSERVATIONS = 100;
const EPSILON = 1e-9;

function buildRedactedIdentityPayload(row: {
  id: string;
  tenantId: string;
  lineId: string;
  kind: 'lots' | 'serials';
  sourceId: string;
  code: string;
  expectedCustodyVersion: number;
  expiresAt: string | null;
  countedQuantity: number | null;
  syncStatus: 'pending' | 'synced' | 'conflict' | null;
  syncVersion: number | null;
  createdAt: string;
  updatedAt: string;
}) {
  // Never ship expected quantities, custody statuses, unit costs, or expected
  // values in sync_outbox while the line is blind.
  return {
    id: row.id,
    tenantId: row.tenantId,
    lineId: row.lineId,
    kind: row.kind,
    sourceId: row.sourceId,
    code: row.code,
    expectedCustodyVersion: row.expectedCustodyVersion,
    expiresAt: row.kind === 'lots' ? row.expiresAt : null,
    countedQuantity: row.countedQuantity,
    syncStatus: row.syncStatus,
    syncVersion: row.syncVersion,
    createdAt: row.createdAt,
    updatedAt: row.updatedAt,
  };
}

function countOtherSessionIdentities(
  db: DatabaseInstance,
  tenantId: string,
  sessionId: string,
  excludeLineId: string
): number {
  const row = db
    .select({ count: sql<number>`count(*)` })
    .from(inventoryCountIdentities)
    .innerJoin(
      inventoryCountLines,
      and(
        eq(inventoryCountIdentities.lineId, inventoryCountLines.id),
        eq(inventoryCountLines.tenantId, tenantId)
      )
    )
    .where(
      and(
        eq(inventoryCountIdentities.tenantId, tenantId),
        eq(inventoryCountLines.sessionId, sessionId),
        ne(inventoryCountIdentities.lineId, excludeLineId)
      )
    )
    .get();
  return row?.count ?? 0;
}

function invalidIdentities(): never {
  throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'INVENTORY_COUNT_IDENTITY_INVALID',
    message: 'Count each known identity once at this site; unknown stock requires a receipt',
  });
}
function changedIdentities(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'INVENTORY_COUNT_IDENTITY_CHANGED',
    message: 'Physical custody changed after the count started; reject and start a fresh count',
  });
}

export function countTrackingMode(product: {
  tracksLots: boolean | null;
  tracksSerials: boolean | null;
}): CountTrackingMode {
  if (product.tracksLots && product.tracksSerials) invalidIdentities();
  return product.tracksLots ? 'lots' : product.tracksSerials ? 'serials' : 'aggregate';
}

function loadSources(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string,
  productId: string,
  mode: CountTrackingMode
): CountSource[] {
  if (mode === 'aggregate') return [];
  let sources: CountSource[];
  if (mode === 'lots') {
    sources = db
      .select({
        sourceId: inventoryLots.id,
        code: inventoryLots.lotNumber,
        expectedQuantity: inventoryLots.onHand,
        expectedStatus: inventoryLots.status,
        expectedCustodyVersion: inventoryLots.custodyVersion,
        expiresAt: inventoryLots.expiresAt,
        unitCost: inventoryLots.unitCost,
        carryingValueCents: inventoryLots.carryingValueCents,
        valuationQuantity: inventoryLots.valuationQuantity,
      })
      .from(inventoryLots)
      .where(
        and(
          eq(inventoryLots.tenantId, tenantId),
          eq(inventoryLots.siteId, siteId),
          eq(inventoryLots.productId, productId)
        )
      )
      .orderBy(inventoryLots.id)
      .limit(MAX_IDENTITIES + 1)
      .all()
      .map(({ carryingValueCents, valuationQuantity, ...row }) => ({
        ...row,
        stockStatusBeforeMissing: null,
        expectedValueCents: toInventoryCents(
          countLotValue(row.expectedQuantity, row.unitCost, carryingValueCents, valuationQuantity)
        ),
      }));
  } else {
    const serials = db
      .select()
      .from(productSerials)
      .where(
        and(
          eq(productSerials.tenantId, tenantId),
          eq(productSerials.currentSiteId, siteId),
          eq(productSerials.productId, productId),
          inArray(productSerials.status, ['in_stock', 'returned', 'missing'])
        )
      )
      .orderBy(productSerials.id)
      .limit(MAX_IDENTITIES + 1)
      .all();
    sources = serials.map(row => {
      if (
        row.saleItemId !== null ||
        (row.status === 'missing' &&
          !['in_stock', 'returned'].includes(row.stockStatusBeforeMissing ?? ''))
      )
        changedIdentities();
      return {
        sourceId: row.id,
        code: row.serialNumber,
        expectedQuantity: row.status === 'missing' ? 0 : 1,
        expectedStatus: row.status,
        expectedCustodyVersion: row.custodyVersion,
        expectedValueCents: inventoryValueGuard(() =>
          toInventoryCents(legacyInventoryValue(row.status === 'missing' ? 0 : 1, row.unitCost))
        ),
        expiresAt: row.warrantyExpiresAt,
        unitCost: row.unitCost,
        stockStatusBeforeMissing: row.stockStatusBeforeMissing,
      };
    });
  }
  if (sources.length > MAX_IDENTITIES)
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'INVENTORY_COUNT_IDENTITY_LIMIT',
      message: 'A counted product exceeds the supported identity snapshot size',
    });
  if (sources.some(row => !Number.isFinite(row.expectedQuantity) || row.expectedQuantity < 0))
    changedIdentities();
  return sources;
}

function rowsForLine(db: DatabaseInstance, tenantId: string, lineId: string) {
  return db
    .select()
    .from(inventoryCountIdentities)
    .where(
      and(
        eq(inventoryCountIdentities.tenantId, tenantId),
        eq(inventoryCountIdentities.lineId, lineId)
      )
    )
    .orderBy(inventoryCountIdentities.sourceId)
    .all();
}

export function snapshotCountIdentities(
  db: DatabaseInstance,
  sync: EnqueueSyncContext,
  input: {
    lineId: string;
    productId: string;
    siteId: string;
    mode: CountTrackingMode;
    expectedQuantity: number;
    now: string;
    remainingIdentities: number;
  }
): number {
  if (input.mode === 'aggregate') return 0;
  const sources = loadSources(db, sync.tenantId, input.siteId, input.productId, input.mode);
  if (sources.length > input.remainingIdentities)
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'INVENTORY_COUNT_IDENTITY_LIMIT',
      message: 'Split this count into fewer products before capturing identities',
    });
  const total = sources.reduce((sum, row) => sum + row.expectedQuantity, 0);
  if (Math.abs(total - input.expectedQuantity) > EPSILON) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED',
      message: 'Book balance and physical identity stock must reconcile before opening a count',
    });
  }
  for (const source of sources) {
    const row = {
      id: nanoid(),
      tenantId: sync.tenantId,
      lineId: input.lineId,
      kind: input.mode,
      ...source,
      countedQuantity: null,
      syncStatus: 'pending' as const,
      syncVersion: 1,
      createdAt: input.now,
      updatedAt: input.now,
    };
    db.insert(inventoryCountIdentities).values(row).run();
    // Unscanned serials stay out of sync_outbox while blind; full identity
    // rows are emitted once the line is submitted or approved.
    if (input.mode === 'lots') {
      enqueueSyncInTransaction(sync, {
        entityType: 'inventory_count_identities',
        entityId: row.id,
        operation: 'create',
        data: buildRedactedIdentityPayload(row),
      });
    }
  }
  return sources.length;
}

/**
 * Refresh identity snapshots on a line's first save or recount save.
 * Defers outbox emission for kept/inserted rows to `saveCountIdentities` so
 * each row emits at most one final redacted payload per command.
 */
export function refreshCountIdentitiesForSave(
  db: DatabaseInstance,
  sync: EnqueueSyncContext,
  input: {
    sessionId: string;
    lineId: string;
    productId: string;
    siteId: string;
    mode: CountTrackingMode;
    expectedQuantity: number;
    now: string;
  }
): { refreshed: boolean; newlyInsertedIds: Set<string> } {
  const newlyInsertedIds = new Set<string>();
  if (input.mode === 'aggregate') return { refreshed: true, newlyInsertedIds };

  let sources: CountSource[];
  try {
    sources = loadSources(db, sync.tenantId, input.siteId, input.productId, input.mode);
  } catch (error) {
    if (
      error instanceof TRPCError &&
      error.cause instanceof ServerErrorWithCode &&
      error.cause.errorCode === 'INVENTORY_COUNT_IDENTITY_LIMIT'
    ) {
      throw error;
    }
    return { refreshed: false, newlyInsertedIds };
  }

  const total = sources.reduce((sum, row) => sum + row.expectedQuantity, 0);
  if (Math.abs(total - input.expectedQuantity) > EPSILON) {
    return { refreshed: false, newlyInsertedIds };
  }

  const existingRows = rowsForLine(db, sync.tenantId, input.lineId);

  if (input.mode === 'lots') {
    if (existingRows.length !== sources.length) {
      return { refreshed: false, newlyInsertedIds };
    }
    const sourceById = new Map(sources.map(source => [source.sourceId, source]));
    if (existingRows.some(row => !sourceById.has(row.sourceId))) {
      return { refreshed: false, newlyInsertedIds };
    }
    for (const row of existingRows) {
      const source = sourceById.get(row.sourceId)!;
      db.update(inventoryCountIdentities)
        .set({
          code: source.code,
          expectedQuantity: source.expectedQuantity,
          expectedStatus: source.expectedStatus,
          expectedCustodyVersion: source.expectedCustodyVersion,
          expectedValueCents: source.expectedValueCents,
          expiresAt: source.expiresAt,
          unitCost: source.unitCost,
          stockStatusBeforeMissing: source.stockStatusBeforeMissing,
          updatedAt: input.now,
        })
        .where(
          and(
            eq(inventoryCountIdentities.id, row.id),
            eq(inventoryCountIdentities.tenantId, sync.tenantId),
            eq(inventoryCountIdentities.lineId, input.lineId)
          )
        )
        .run();
    }
    return { refreshed: true, newlyInsertedIds };
  }

  // Serials: reconcile departed, kept, and newly received serials under the session cap.
  const otherLineCount = countOtherSessionIdentities(
    db,
    sync.tenantId,
    input.sessionId,
    input.lineId
  );
  if (otherLineCount + sources.length > MAX_IDENTITIES) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'INVENTORY_COUNT_IDENTITY_LIMIT',
      message: 'Split this count into fewer products before capturing identities',
    });
  }

  const existingBySource = new Map(existingRows.map(row => [row.sourceId, row]));
  const sourceById = new Map(sources.map(source => [source.sourceId, source]));

  for (const row of existingRows) {
    if (!sourceById.has(row.sourceId)) {
      db.delete(inventoryCountIdentities)
        .where(
          and(
            eq(inventoryCountIdentities.id, row.id),
            eq(inventoryCountIdentities.tenantId, sync.tenantId),
            eq(inventoryCountIdentities.lineId, input.lineId)
          )
        )
        .run();
      enqueueSyncInTransaction(sync, {
        entityType: 'inventory_count_identities',
        entityId: row.id,
        operation: 'delete',
        data: { id: row.id, tenantId: sync.tenantId, lineId: input.lineId },
      });
    }
  }

  for (const source of sources) {
    const existing = existingBySource.get(source.sourceId);
    if (existing) {
      db.update(inventoryCountIdentities)
        .set({
          code: source.code,
          expectedQuantity: source.expectedQuantity,
          expectedStatus: source.expectedStatus,
          expectedCustodyVersion: source.expectedCustodyVersion,
          expectedValueCents: source.expectedValueCents,
          expiresAt: source.expiresAt,
          unitCost: source.unitCost,
          stockStatusBeforeMissing: source.stockStatusBeforeMissing,
          updatedAt: input.now,
        })
        .where(
          and(
            eq(inventoryCountIdentities.id, existing.id),
            eq(inventoryCountIdentities.tenantId, sync.tenantId),
            eq(inventoryCountIdentities.lineId, input.lineId)
          )
        )
        .run();
    } else {
      const id = nanoid();
      db.insert(inventoryCountIdentities)
        .values({
          id,
          tenantId: sync.tenantId,
          lineId: input.lineId,
          kind: 'serials',
          ...source,
          countedQuantity: null,
          syncStatus: 'pending',
          syncVersion: 1,
          createdAt: input.now,
          updatedAt: input.now,
        })
        .run();
      newlyInsertedIds.add(id);
    }
  }

  return { refreshed: true, newlyInsertedIds };
}

/**
 * Rebuild or clear identity rows when approval returns a line for recount.
 * Emits redacted payloads only (omitting unscanned serials while blind).
 */
export function resnapshotCountIdentitiesForRecount(
  db: DatabaseInstance,
  sync: EnqueueSyncContext,
  input: {
    sessionId: string;
    lineId: string;
    productId: string;
    siteId: string;
    mode: CountTrackingMode;
    currentTrackingMode: CountTrackingMode | null;
    catalogValid: boolean;
    liveExpectedQuantity: number;
    now: string;
  }
): { resnapshotted: boolean } {
  if (input.mode === 'aggregate') return { resnapshotted: false };
  const existingRows = rowsForLine(db, sync.tenantId, input.lineId);

  let canResnapshot = input.catalogValid && input.currentTrackingMode === input.mode;
  let sources: CountSource[] = [];
  if (canResnapshot) {
    try {
      sources = loadSources(db, sync.tenantId, input.siteId, input.productId, input.mode);
      const total = sources.reduce((sum, row) => sum + row.expectedQuantity, 0);
      const otherLineCount = countOtherSessionIdentities(
        db,
        sync.tenantId,
        input.sessionId,
        input.lineId
      );
      if (
        Math.abs(total - input.liveExpectedQuantity) > EPSILON ||
        otherLineCount + sources.length > MAX_IDENTITIES
      ) {
        canResnapshot = false;
      }
    } catch {
      canResnapshot = false;
    }
  }

  if (canResnapshot) {
    for (const row of existingRows) {
      db.delete(inventoryCountIdentities)
        .where(
          and(
            eq(inventoryCountIdentities.id, row.id),
            eq(inventoryCountIdentities.tenantId, sync.tenantId),
            eq(inventoryCountIdentities.lineId, input.lineId)
          )
        )
        .run();
      enqueueSyncInTransaction(sync, {
        entityType: 'inventory_count_identities',
        entityId: row.id,
        operation: 'delete',
        data: { id: row.id, tenantId: sync.tenantId, lineId: input.lineId },
      });
    }
    for (const source of sources) {
      const row = {
        id: nanoid(),
        tenantId: sync.tenantId,
        lineId: input.lineId,
        kind: input.mode,
        ...source,
        countedQuantity: null,
        syncStatus: 'pending' as const,
        syncVersion: 1,
        createdAt: input.now,
        updatedAt: input.now,
      };
      db.insert(inventoryCountIdentities).values(row).run();
      if (input.mode === 'lots') {
        enqueueSyncInTransaction(sync, {
          entityType: 'inventory_count_identities',
          entityId: row.id,
          operation: 'create',
          data: buildRedactedIdentityPayload(row),
        });
      }
    }
    return { resnapshotted: true };
  }

  // Fallback when resnapshot cannot run: clear prior counts so stale observations never re-hydrate.
  for (const row of existingRows) {
    const nextSyncVersion = (row.syncVersion ?? 0) + 1;
    db.update(inventoryCountIdentities)
      .set({
        countedQuantity: null,
        appliedValueBeforeCents: null,
        appliedValueDeltaCents: null,
        syncStatus: 'pending',
        syncVersion: nextSyncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(inventoryCountIdentities.id, row.id),
          eq(inventoryCountIdentities.tenantId, sync.tenantId),
          eq(inventoryCountIdentities.lineId, input.lineId)
        )
      )
      .run();
    if (input.mode === 'lots' || row.countedQuantity === 1) {
      enqueueSyncInTransaction(sync, {
        entityType: 'inventory_count_identities',
        entityId: row.id,
        operation: 'update',
        data: buildRedactedIdentityPayload({
          ...row,
          countedQuantity: null,
          syncStatus: 'pending',
          syncVersion: nextSyncVersion,
          updatedAt: input.now,
        }),
      });
    }
  }
  return { resnapshotted: false };
}

/** Emit full unredacted identity rows when a line leaves blind counting (submit). */
export function emitRevealedCountIdentities(
  db: DatabaseInstance,
  sync: EnqueueSyncContext,
  lineId: string,
  now: string
): void {
  const rows = rowsForLine(db, sync.tenantId, lineId);
  for (const row of rows) {
    const nextSyncVersion = (row.syncVersion ?? 0) + 1;
    const next = {
      ...row,
      syncStatus: 'pending' as const,
      syncVersion: nextSyncVersion,
      updatedAt: now,
    };
    db.update(inventoryCountIdentities)
      .set({
        syncStatus: 'pending',
        syncVersion: nextSyncVersion,
        updatedAt: now,
      })
      .where(
        and(
          eq(inventoryCountIdentities.id, row.id),
          eq(inventoryCountIdentities.tenantId, sync.tenantId),
          eq(inventoryCountIdentities.lineId, lineId)
        )
      )
      .run();
    enqueueSyncInTransaction(sync, {
      entityType: 'inventory_count_identities',
      entityId: row.id,
      operation: 'update',
      data: next,
    });
  }
}

/** Capture bounded prior-round identity observations for audit evidence before recount clears them. */
export function readCountIdentityObservationsForAudit(
  db: DatabaseInstance,
  tenantId: string,
  lineId: string
): {
  identityObservations: Array<{
    code: string;
    expectedQuantity: number;
    countedQuantity: number | null;
  }>;
  identityObservationCount: number;
  identityObservationsTruncated: boolean;
} {
  const rows = rowsForLine(db, tenantId, lineId).filter(
    row => row.kind === 'lots' || row.countedQuantity === 1
  );
  const identityObservationCount = rows.length;
  const identityObservationsTruncated = rows.length > MAX_AUDIT_IDENTITY_OBSERVATIONS;
  const identityObservations = rows.slice(0, MAX_AUDIT_IDENTITY_OBSERVATIONS).map(row => ({
    code: row.code,
    expectedQuantity: row.expectedQuantity,
    countedQuantity: row.countedQuantity,
  }));
  return {
    identityObservations,
    identityObservationCount,
    identityObservationsTruncated,
  };
}

/** Blind serial counts show only identities actually scanned, never the expected inventory list. */
export function readCountIdentities(
  db: DatabaseInstance,
  tenantId: string,
  lineIds: string[],
  reveal: boolean | Map<string, boolean>
) {
  const result = new Map<
    string,
    Array<{
      code: string;
      countedQuantity: number | null;
      expectedQuantity: number | null;
      status: string | null;
      expiresAt: string | null;
    }>
  >();
  if (lineIds.length === 0) return result;
  const rows = db
    .select()
    .from(inventoryCountIdentities)
    .where(
      and(
        eq(inventoryCountIdentities.tenantId, tenantId),
        inArray(inventoryCountIdentities.lineId, lineIds)
      )
    )
    .orderBy(inventoryCountIdentities.code)
    .all();
  for (const row of rows) {
    const revealLine = typeof reveal === 'boolean' ? reveal : (reveal.get(row.lineId) ?? false);
    if (!revealLine && row.kind === 'serials' && row.countedQuantity !== 1) continue;
    const list = result.get(row.lineId) ?? [];
    list.push({
      code: row.code,
      countedQuantity: row.countedQuantity,
      expectedQuantity: revealLine ? row.expectedQuantity : null,
      status: revealLine ? row.expectedStatus : null,
      expiresAt: row.kind === 'lots' ? row.expiresAt : null,
    });
    result.set(row.lineId, list);
  }
  return result;
}

export function saveCountIdentities(
  db: DatabaseInstance,
  sync: EnqueueSyncContext,
  input: {
    lineId: string;
    mode: CountTrackingMode;
    countedQuantity: number;
    identities?: CountIdentityObservation[] | undefined;
    now: string;
    newlyInsertedIds?: Set<string> | undefined;
  }
): void {
  if (input.mode === 'aggregate') {
    if (input.identities !== undefined) invalidIdentities();
    return;
  }
  if (!input.identities) invalidIdentities();
  const observations = input.identities.map(row => ({
    code: input.mode === 'serials' ? normalizeSerialNumber(row.code) : row.code.trim(),
    quantity: roundQuantity(row.quantity),
  }));
  const byCode = new Map(observations.map(row => [row.code, row.quantity]));
  if (
    byCode.size !== observations.length ||
    observations.some(
      row =>
        !Number.isFinite(row.quantity) ||
        row.quantity < 0 ||
        (input.mode === 'serials' && row.quantity !== 1)
    )
  )
    invalidIdentities();
  const rows = rowsForLine(db, sync.tenantId, input.lineId);
  const knownCodes = new Set(rows.map(row => row.code));
  if (
    observations.some(row => !knownCodes.has(row.code)) ||
    (input.mode === 'lots' && rows.length !== observations.length)
  )
    invalidIdentities();
  const total = roundQuantity(observations.reduce((sum, row) => sum + row.quantity, 0));
  if (total !== roundQuantity(input.countedQuantity)) invalidIdentities();
  const newlyInserted = input.newlyInsertedIds ?? new Set<string>();
  for (const row of rows) {
    const quantity = byCode.get(row.code) ?? 0;
    const isNew = newlyInserted.has(row.id);
    const nextSyncVersion = isNew ? (row.syncVersion ?? 1) : (row.syncVersion ?? 0) + 1;
    const next = {
      ...row,
      countedQuantity: quantity,
      syncStatus: 'pending' as const,
      syncVersion: nextSyncVersion,
      updatedAt: input.now,
    };
    db.update(inventoryCountIdentities)
      .set({
        countedQuantity: quantity,
        syncStatus: 'pending',
        syncVersion: nextSyncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(inventoryCountIdentities.id, row.id),
          eq(inventoryCountIdentities.tenantId, sync.tenantId),
          eq(inventoryCountIdentities.lineId, input.lineId)
        )
      )
      .run();
    if (input.mode === 'lots' || quantity === 1 || row.countedQuantity === 1) {
      enqueueSyncInTransaction(sync, {
        entityType: 'inventory_count_identities',
        entityId: row.id,
        operation: isNew ? 'create' : 'update',
        data: buildRedactedIdentityPayload(next),
      });
    }
  }
}

/** Validate the full identity set, not just a total: equal-quantity substitutions and ABA must fail. */
export function checkCountIdentitiesUnchanged(
  db: DatabaseInstance,
  tenantId: string,
  input: {
    lineId: string;
    mode: CountTrackingMode;
    siteId: string;
    productId: string;
    countedQuantity: number;
  }
): {
  errorCode: 'INVENTORY_COUNT_IDENTITY_CHANGED' | 'INVENTORY_COUNT_IDENTITY_INVALID';
  message: string;
} | null {
  if (input.mode === 'aggregate') return null;
  const rows = rowsForLine(db, tenantId, input.lineId);
  let current: CountSource[];
  try {
    current = loadSources(db, tenantId, input.siteId, input.productId, input.mode);
  } catch (error) {
    if (error instanceof TRPCError && error.cause instanceof ServerErrorWithCode) {
      return {
        errorCode: 'INVENTORY_COUNT_IDENTITY_CHANGED',
        message: error.cause.message,
      };
    }
    throw error;
  }
  const changed = {
    errorCode: 'INVENTORY_COUNT_IDENTITY_CHANGED' as const,
    message:
      'Physical custody changed after the count snapshot; recount or cancel the affected line',
  };
  if (rows.length !== current.length) return changed;
  for (let index = 0; index < rows.length; index += 1) {
    const row = rows[index]!;
    const source = current[index]!;
    if (
      row.kind !== input.mode ||
      row.countedQuantity === null ||
      row.sourceId !== source.sourceId ||
      row.code !== source.code ||
      row.expectedQuantity !== source.expectedQuantity ||
      row.expectedStatus !== source.expectedStatus ||
      row.expectedCustodyVersion !== source.expectedCustodyVersion ||
      (row.expectedValueCents !== null && row.expectedValueCents !== source.expectedValueCents) ||
      row.unitCost !== source.unitCost ||
      row.expiresAt !== source.expiresAt ||
      row.stockStatusBeforeMissing !== source.stockStatusBeforeMissing
    )
      return changed;
  }
  if (
    roundQuantity(rows.reduce((sum, row) => sum + (row.countedQuantity ?? 0), 0)) !==
    input.countedQuantity
  ) {
    return {
      errorCode: 'INVENTORY_COUNT_IDENTITY_INVALID',
      message: 'Count each known identity once at this site; unknown stock requires a receipt',
    };
  }
  return null;
}

/** Cost remains tied to the exact identity quantity, including zero-cost and legacy stock. */
function countLotValue(
  quantity: number,
  unitCost: number,
  cents: number | null,
  basisQuantity: number | null
): number {
  return inventoryValueGuard(() => {
    if (
      (cents === null) !== (basisQuantity === null) ||
      (cents !== null && basisQuantity !== quantity)
    )
      changedIdentities();
    const value =
      cents === null ? legacyInventoryValue(quantity, unitCost) : fromInventoryCents(cents);
    if (value < 0 || (quantity === 0 && value !== 0))
      throw new RangeError('Invalid count identity value');
    return value;
  });
}

/** Losses consume their exact pool; found units use the frozen observed identity's unit basis. */
function countedValueDelta(value: number, before: number, after: number, unitCost: number): number {
  return inventoryValueGuard(() =>
    after < before
      ? -allocateInventoryValue(value, before, roundQuantity(before - after, 12)).consumedValue
      : legacyInventoryValue(roundQuantity(after - before, 12), unitCost)
  );
}

export function applyCountIdentities(
  db: DatabaseInstance,
  sync: EnqueueSyncContext,
  input: {
    lineId: string;
    mode: CountTrackingMode;
    siteId: string;
    productId: string;
    sessionId: string;
    actorId: string;
    now: string;
    businessDate: string;
  }
): InventoryValueDelta | null {
  if (input.mode === 'aggregate') return null;
  let totalValueDelta = 0;
  const fneMovements: FneLedgerMovement[] = [];
  for (const row of rowsForLine(db, sync.tenantId, input.lineId)) {
    if (row.countedQuantity === null) invalidIdentities();
    if (row.countedQuantity === row.expectedQuantity) continue;
    let valueBefore = 0;
    let valueDelta = 0;
    if (input.mode === 'lots') {
      const current = db
        .select()
        .from(inventoryLots)
        .where(
          and(
            eq(inventoryLots.id, row.sourceId),
            eq(inventoryLots.tenantId, sync.tenantId),
            eq(inventoryLots.siteId, input.siteId),
            eq(inventoryLots.productId, input.productId)
          )
        )
        .get();
      if (!current) changedIdentities();
      valueBefore = countLotValue(
        current.onHand,
        current.unitCost,
        current.carryingValueCents,
        current.valuationQuantity
      );
      valueDelta = countedValueDelta(
        valueBefore,
        current.onHand,
        row.countedQuantity,
        row.unitCost
      );
      const nextValue = inventoryValueGuard(() => addInventoryValues(valueBefore, valueDelta));
      // Counting is not a release workflow. Rediscovered depleted stock needs
      // explicit inspection; quarantine, recall and expiry always survive.
      const status =
        (current.status === 'depleted' || (current.status === 'active' && current.onHand === 0)) &&
        row.countedQuantity > 0
          ? 'quarantined'
          : current.status === 'active' && row.countedQuantity === 0
            ? 'depleted'
            : current.status;
      const changed = db
        .update(inventoryLots)
        .set({
          onHand: row.countedQuantity,
          carryingValueCents: toInventoryCents(nextValue),
          valuationQuantity: row.countedQuantity,
          status,
          syncStatus: 'pending',
          syncVersion: (current.syncVersion ?? 0) + 1,
          updatedAt: input.now,
        })
        .where(
          and(
            eq(inventoryLots.id, row.sourceId),
            eq(inventoryLots.tenantId, sync.tenantId),
            eq(inventoryLots.siteId, input.siteId),
            eq(inventoryLots.productId, input.productId),
            eq(inventoryLots.custodyVersion, row.expectedCustodyVersion)
          )
        )
        .run();
      if (changed.changes !== 1) changedIdentities();
      fneMovements.push({
        lotId: row.sourceId,
        lotNumber: current.lotNumber,
        movementType: 'count_adjustment',
        quantityDelta: roundQuantity(row.countedQuantity - current.onHand, 12),
        notes: input.sessionId,
      });
      if (status === 'quarantined' && status !== current.status)
        writeInventoryLotEvent(db, sync, {
          tenantId: sync.tenantId,
          siteId: input.siteId,
          productId: input.productId,
          lotId: row.sourceId,
          eventType: 'quarantine',
          previousStatus: current.status,
          nextStatus: status,
          quantitySnapshot: row.countedQuantity,
          reason: 'Rediscovered depleted stock requires inspection after a physical count',
          referenceType: 'inventory_count',
          referenceId: input.sessionId,
          actorId: input.actorId,
          occurredAt: input.now,
        });
      const next = db
        .select()
        .from(inventoryLots)
        .where(and(eq(inventoryLots.id, row.sourceId), eq(inventoryLots.tenantId, sync.tenantId)))
        .get()!;
      enqueueSyncInTransaction(sync, {
        entityType: 'inventory_lots',
        entityId: row.sourceId,
        operation: 'update',
        data: next,
      });
    } else {
      const current = db
        .select()
        .from(productSerials)
        .where(
          and(
            eq(productSerials.id, row.sourceId),
            eq(productSerials.tenantId, sync.tenantId),
            eq(productSerials.currentSiteId, input.siteId),
            eq(productSerials.productId, input.productId)
          )
        )
        .get();
      if (!current) changedIdentities();
      valueBefore = inventoryValueGuard(() =>
        legacyInventoryValue(row.expectedQuantity, current.unitCost)
      );
      valueDelta = countedValueDelta(
        valueBefore,
        row.expectedQuantity,
        row.countedQuantity,
        row.unitCost
      );
      const recoveredStatus = current.stockStatusBeforeMissing;
      if (row.countedQuantity === 1 && (current.status !== 'missing' || !recoveredStatus))
        changedIdentities();
      if (
        row.countedQuantity === 0 &&
        current.status !== 'in_stock' &&
        current.status !== 'returned'
      )
        changedIdentities();
      const changed = db
        .update(productSerials)
        .set({
          status: row.countedQuantity === 0 ? 'missing' : recoveredStatus!,
          stockStatusBeforeMissing:
            row.countedQuantity === 0 ? (current.status as 'in_stock' | 'returned') : null,
          syncStatus: 'pending',
          syncVersion: (current.syncVersion ?? 0) + 1,
          updatedAt: input.now,
        })
        .where(
          and(
            eq(productSerials.id, row.sourceId),
            eq(productSerials.tenantId, sync.tenantId),
            eq(productSerials.currentSiteId, input.siteId),
            eq(productSerials.productId, input.productId),
            eq(productSerials.custodyVersion, row.expectedCustodyVersion)
          )
        )
        .run();
      if (changed.changes !== 1) changedIdentities();
      const next = db
        .select()
        .from(productSerials)
        .where(and(eq(productSerials.id, row.sourceId), eq(productSerials.tenantId, sync.tenantId)))
        .get()!;
      enqueueSyncInTransaction(sync, {
        entityType: 'product_serials',
        entityId: row.sourceId,
        operation: 'update',
        data: next,
      });
    }
    totalValueDelta = inventoryValueGuard(() => addInventoryValues(totalValueDelta, valueDelta));
    const snapshot = {
      ...row,
      appliedValueBeforeCents: toInventoryCents(valueBefore),
      appliedValueDeltaCents: toInventoryCents(valueDelta),
      syncStatus: 'pending' as const,
      syncVersion: (row.syncVersion ?? 0) + 1,
      updatedAt: input.now,
    };
    db.update(inventoryCountIdentities)
      .set({
        appliedValueBeforeCents: snapshot.appliedValueBeforeCents,
        appliedValueDeltaCents: snapshot.appliedValueDeltaCents,
        syncStatus: snapshot.syncStatus,
        syncVersion: snapshot.syncVersion,
        updatedAt: input.now,
      })
      .where(
        and(
          eq(inventoryCountIdentities.tenantId, sync.tenantId),
          eq(inventoryCountIdentities.lineId, input.lineId),
          eq(inventoryCountIdentities.id, row.id)
        )
      )
      .run();
    enqueueSyncInTransaction(sync, {
      entityType: 'inventory_count_identities',
      entityId: row.id,
      operation: 'update',
      data: snapshot,
    });
  }
  recordControlledStockMovementsInFneLedger(
    db,
    {
      tenantId: sync.tenantId,
      siteId: input.siteId,
      productId: input.productId,
      businessDate: input.businessDate,
      actorId: input.actorId,
      occurredAt: input.now,
    },
    fneMovements.filter(movement => movement.quantityDelta !== 0)
  );
  return { inventoryValue: totalValueDelta, cogsValue: totalValueDelta };
}
