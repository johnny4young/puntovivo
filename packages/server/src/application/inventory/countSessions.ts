/** Blind physical-count lifecycle with per-line snapshot, partial approval, and cancellation. */

import { roundQuantity } from '@puntovivo/shared/unit-math';
import { TRPCError } from '@trpc/server';
import { and, eq, inArray } from 'drizzle-orm';
import { nanoid } from 'nanoid';

import type { DatabaseInstance } from '../../db/index.js';
import {
  initialInventory,
  inventoryBalances,
  inventoryCountLines,
  inventoryCountSessions,
  inventoryMovements,
  products,
  sites,
  unitXProduct,
  units,
  type InventoryCountLineStatus,
  type InventoryCountStatus,
} from '../../db/schema.js';
import { ServerErrorWithCode, throwServerError } from '../../lib/errorCodes.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import {
  readCountApprovalValuation,
  snapshotCountValue,
  type CountValueSnapshot,
} from './countValues.js';
import { toInventoryCents } from '../../services/inventory-valuation.js';
import type {
  InventoryValueDelta,
  ProductValuationState,
} from '../../services/product-valuation.js';
import { applyInventoryBalanceDelta } from '../../services/inventory-balances.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import type {
  ApproveInventoryCountInput,
  CancelInventoryCountInput,
  CreateInventoryCountInput,
  RejectInventoryCountInput,
  SaveInventoryCountInput,
  SubmitInventoryCountInput,
} from '../../trpc/schemas/inventory.js';
import type { TransactionalInventoryContext } from './types.js';
import {
  applyCountIdentities,
  checkCountIdentitiesUnchanged,
  countTrackingMode,
  emitRevealedCountIdentities,
  readCountIdentities,
  readCountIdentityObservationsForAudit,
  refreshCountIdentitiesForSave,
  resnapshotCountIdentitiesForRecount,
  saveCountIdentities,
  snapshotCountIdentities,
  type CountTrackingMode,
} from './countIdentities.js';

const RECOUNTABLE_APPLY_ERROR_CODES = new Set<string>([
  'INVENTORY_VALUE_CHANGED',
  'INVENTORY_VALUE_INVALID',
  'INVENTORY_QUANTITY_OUT_OF_RANGE',
  'INVENTORY_COUNT_VALUE_CHANGED',
  'INVENTORY_COUNT_BALANCE_CHANGED',
  'INVENTORY_COUNT_IDENTITY_CHANGED',
  'INVENTORY_COUNT_CATALOG_CHANGED',
]);

function normalizeRecountErrorCode(errorCode: string): string {
  if (
    errorCode === 'INVENTORY_VALUE_CHANGED' ||
    errorCode === 'INVENTORY_VALUE_INVALID' ||
    errorCode === 'INVENTORY_QUANTITY_OUT_OF_RANGE'
  ) {
    return 'INVENTORY_COUNT_VALUE_CHANGED';
  }
  return errorCode;
}

function shouldRevealLineExpected(
  sessionStatus: InventoryCountStatus,
  lineStatus: InventoryCountLineStatus
): boolean {
  return (
    lineStatus === 'approved' ||
    (lineStatus !== 'cancelled' &&
      lineStatus !== 'recount_required' &&
      sessionStatus !== 'counting' &&
      sessionStatus !== 'cancelled')
  );
}

function throwCountStatus(status: string, expected: string): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'INVENTORY_COUNT_INVALID_STATUS',
    message: `Inventory count is ${status}; expected ${expected}`,
    details: { status, expected },
  });
}

function throwCountVersion(entity: 'session' | 'line', id: string): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'INVENTORY_COUNT_STALE_VERSION',
    message: 'Inventory count changed after it was loaded',
    details: { entity, id },
  });
}

function quantityDifference(left: number, right: number): number {
  const difference = left - right;
  return Object.is(difference, -0) ? 0 : difference;
}

const NULL_COUNT_VALUE_SNAPSHOT: CountValueSnapshot = {
  expectedValuationVersion: null,
  expectedValuationQuantity: null,
  expectedInventoryValueCents: null,
  expectedCogsValueCents: null,
  cogsUnitCostSnapshot: null,
};

function trySnapshotCountValue(
  db: DatabaseInstance,
  tenantId: string,
  productId: string
): CountValueSnapshot {
  try {
    return snapshotCountValue(db, tenantId, productId);
  } catch (error) {
    if (error instanceof TRPCError && error.cause instanceof ServerErrorWithCode) {
      return NULL_COUNT_VALUE_SNAPSHOT;
    }
    throw error;
  }
}

function getSessionRow(db: DatabaseInstance, tenantId: string, id: string) {
  const session = db
    .select({
      id: inventoryCountSessions.id,
      tenantId: inventoryCountSessions.tenantId,
      siteId: inventoryCountSessions.siteId,
      siteName: sites.name,
      status: inventoryCountSessions.status,
      isBlind: inventoryCountSessions.isBlind,
      notes: inventoryCountSessions.notes,
      rejectionReason: inventoryCountSessions.rejectionReason,
      cancellationReason: inventoryCountSessions.cancellationReason,
      createdBy: inventoryCountSessions.createdBy,
      submittedBy: inventoryCountSessions.submittedBy,
      approvedBy: inventoryCountSessions.approvedBy,
      rejectedBy: inventoryCountSessions.rejectedBy,
      cancelledBy: inventoryCountSessions.cancelledBy,
      submittedAt: inventoryCountSessions.submittedAt,
      approvedAt: inventoryCountSessions.approvedAt,
      rejectedAt: inventoryCountSessions.rejectedAt,
      cancelledAt: inventoryCountSessions.cancelledAt,
      version: inventoryCountSessions.version,
      syncStatus: inventoryCountSessions.syncStatus,
      syncVersion: inventoryCountSessions.syncVersion,
      createdAt: inventoryCountSessions.createdAt,
      updatedAt: inventoryCountSessions.updatedAt,
    })
    .from(inventoryCountSessions)
    .innerJoin(
      sites,
      and(eq(inventoryCountSessions.siteId, sites.id), eq(sites.tenantId, tenantId))
    )
    .where(and(eq(inventoryCountSessions.id, id), eq(inventoryCountSessions.tenantId, tenantId)))
    .get();

  if (!session) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Inventory count not found' });
  }

  return session;
}

export function getInventoryCountRecord(db: DatabaseInstance, tenantId: string, id: string) {
  const session = getSessionRow(db, tenantId, id);
  const lines = db
    .select({
      id: inventoryCountLines.id,
      tenantId: inventoryCountLines.tenantId,
      sessionId: inventoryCountLines.sessionId,
      productId: inventoryCountLines.productId,
      productName: products.name,
      productSku: products.sku,
      unitId: inventoryCountLines.unitId,
      unitName: units.name,
      unitAbbreviation: units.abbreviation,
      trackingMode: inventoryCountLines.trackingMode,
      status: inventoryCountLines.status,
      recountReasonCode: inventoryCountLines.recountReasonCode,
      recountReason: inventoryCountLines.recountReason,
      approvedBy: inventoryCountLines.approvedBy,
      approvedAt: inventoryCountLines.approvedAt,
      expectedQuantity: inventoryCountLines.expectedQuantity,
      countedQuantity: inventoryCountLines.countedQuantity,
      discrepancy: inventoryCountLines.discrepancy,
      unitCostSnapshot: inventoryCountLines.unitCostSnapshot,
      countedBy: inventoryCountLines.countedBy,
      countedAt: inventoryCountLines.countedAt,
      version: inventoryCountLines.version,
      createdAt: inventoryCountLines.createdAt,
      updatedAt: inventoryCountLines.updatedAt,
    })
    .from(inventoryCountLines)
    .innerJoin(
      products,
      and(eq(inventoryCountLines.productId, products.id), eq(products.tenantId, tenantId))
    )
    .innerJoin(units, and(eq(inventoryCountLines.unitId, units.id), eq(units.tenantId, tenantId)))
    .where(and(eq(inventoryCountLines.tenantId, tenantId), eq(inventoryCountLines.sessionId, id)))
    .orderBy(products.name)
    .all();

  const revealByLine = new Map(
    lines.map(line => [line.id, shouldRevealLineExpected(session.status, line.status)])
  );
  const identityByLine = readCountIdentities(
    db,
    tenantId,
    lines.map(line => line.id),
    revealByLine
  );
  const countedLineCount = lines.filter(line => line.countedQuantity !== null).length;
  const approvedLineCount = lines.filter(line => line.status === 'approved').length;
  const recountLineCount = lines.filter(line => line.status === 'recount_required').length;
  const cancelledLineCount = lines.filter(line => line.status === 'cancelled').length;
  const anyLineRevealed = lines.some(line => revealByLine.get(line.id));
  const discrepancyLineCount = anyLineRevealed
    ? lines.filter(
        line =>
          revealByLine.get(line.id) &&
          line.status !== 'cancelled' &&
          ((line.discrepancy ?? 0) !== 0 ||
            (identityByLine.get(line.id) ?? []).some(
              identity => identity.countedQuantity !== identity.expectedQuantity
            ))
      ).length
    : null;

  return {
    ...session,
    lineCount: lines.length,
    countedLineCount,
    approvedLineCount,
    recountLineCount,
    cancelledLineCount,
    discrepancyLineCount,
    lines: lines.map(line => {
      const revealLine = revealByLine.get(line.id) ?? false;
      return {
        ...line,
        identities: identityByLine.get(line.id) ?? [],
        expectedQuantity: revealLine ? line.expectedQuantity : null,
        discrepancy: revealLine ? line.discrepancy : null,
        unitCostSnapshot: revealLine ? line.unitCostSnapshot : null,
      };
    }),
  };
}

export function createInventoryCount(
  ctx: TransactionalInventoryContext,
  input: CreateInventoryCountInput
) {
  const now = new Date().toISOString();
  const sessionId = nanoid();

  return ctx.db.transaction(
    tx => {
      const site = tx
        .select({ id: sites.id, isActive: sites.isActive })
        .from(sites)
        .where(and(eq(sites.id, input.siteId), eq(sites.tenantId, ctx.tenantId)))
        .get();
      if (!site || site.isActive === false) {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Selected inventory site was not found or is inactive',
        });
      }

      const productRows = tx
        .select({
          id: products.id,
          name: products.name,
          isActive: products.isActive,
          tracksStock: products.tracksStock,
          tracksLots: products.tracksLots,
          tracksSerials: products.tracksSerials,
          catalogType: products.catalogType,
          initialCost: products.initialCost,
          unitId: unitXProduct.unitId,
          unitIsActive: units.isActive,
          onHand: inventoryBalances.onHand,
          balanceVersion: inventoryBalances.version,
        })
        .from(products)
        .innerJoin(
          unitXProduct,
          and(eq(unitXProduct.productId, products.id), eq(unitXProduct.isBase, true))
        )
        .innerJoin(units, and(eq(unitXProduct.unitId, units.id), eq(units.tenantId, ctx.tenantId)))
        .leftJoin(
          inventoryBalances,
          and(
            eq(inventoryBalances.tenantId, ctx.tenantId),
            eq(inventoryBalances.siteId, input.siteId),
            eq(inventoryBalances.productId, products.id)
          )
        )
        .where(and(eq(products.tenantId, ctx.tenantId), inArray(products.id, input.productIds)))
        .all();

      const rowByProduct = new Map(productRows.map(row => [row.id, row]));
      if (
        rowByProduct.size !== input.productIds.length ||
        productRows.length !== input.productIds.length
      ) {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Every counted product must have exactly one active base unit',
        });
      }

      for (const productId of input.productIds) {
        const product = rowByProduct.get(productId)!;
        if (
          product.isActive === false ||
          product.tracksStock === false ||
          product.unitIsActive === false
        ) {
          throw new TRPCError({
            code: 'BAD_REQUEST',
            message: `Product ${product.name} is not active stock`,
          });
        }
        if (
          (product.tracksLots && product.tracksSerials) ||
          product.catalogType === 'variant_parent'
        ) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED',
            message: 'Blind aggregate counts cannot change lot, serial, or matrix identity',
            details: { productId, productName: product.name },
          });
        }
      }

      // Already-approved or cancelled lines release their products immediately.
      const existingOpenLines = tx
        .select({ productId: inventoryCountLines.productId })
        .from(inventoryCountLines)
        .innerJoin(
          inventoryCountSessions,
          and(
            eq(inventoryCountLines.sessionId, inventoryCountSessions.id),
            eq(inventoryCountSessions.tenantId, ctx.tenantId)
          )
        )
        .where(
          and(
            eq(inventoryCountLines.tenantId, ctx.tenantId),
            eq(inventoryCountSessions.siteId, input.siteId),
            inArray(inventoryCountSessions.status, ['counting', 'submitted']),
            inArray(inventoryCountLines.status, ['pending', 'recount_required']),
            inArray(inventoryCountLines.productId, input.productIds)
          )
        )
        .all();
      if (existingOpenLines.length > 0) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'INVENTORY_COUNT_ALREADY_OPEN',
          message: 'A product already belongs to an unfinished count at this site',
          details: { productIds: existingOpenLines.map(line => line.productId) },
        });
      }

      tx.insert(inventoryCountSessions)
        .values({
          id: sessionId,
          tenantId: ctx.tenantId,
          siteId: input.siteId,
          status: 'counting',
          isBlind: true,
          notes: input.notes,
          createdBy: ctx.user.id,
          version: 0,
          syncStatus: 'pending',
          syncVersion: 1,
          createdAt: now,
          updatedAt: now,
        })
        .run();

      const syncContext = { ...ctx, db: tx as unknown as DatabaseInstance };
      let remainingIdentities = 10_000;
      for (const productId of input.productIds) {
        const product = rowByProduct.get(productId)!;
        const lineId = nanoid();
        const expectedQuantity = product.onHand ?? 0;
        const valueSnapshot = snapshotCountValue(
          tx as unknown as DatabaseInstance,
          ctx.tenantId,
          productId
        );
        tx.insert(inventoryCountLines)
          .values({
            id: lineId,
            tenantId: ctx.tenantId,
            sessionId,
            productId,
            unitId: product.unitId,
            trackingMode: countTrackingMode(product),
            status: 'pending',
            expectedQuantity,
            expectedBalanceVersion: product.balanceVersion ?? 0,
            countedQuantity: null,
            discrepancy: null,
            unitCostSnapshot: product.initialCost,
            ...valueSnapshot,
            version: 0,
            syncStatus: 'pending',
            syncVersion: 1,
            createdAt: now,
            updatedAt: now,
          })
          .run();
        remainingIdentities -= snapshotCountIdentities(
          tx as unknown as DatabaseInstance,
          syncContext,
          {
            remainingIdentities,
            lineId,
            productId,
            siteId: input.siteId,
            mode: countTrackingMode(product),
            expectedQuantity,
            now,
          }
        );
        enqueueSyncInTransaction(syncContext, {
          entityType: 'inventory_count_lines',
          entityId: lineId,
          operation: 'create',
          // expectedQuantity is deliberately ABSENT while the line is blind.
          data: {
            id: lineId,
            tenantId: ctx.tenantId,
            sessionId,
            productId,
            unitId: product.unitId,
            trackingMode: countTrackingMode(product),
            status: 'pending',
            expectedBalanceVersion: product.balanceVersion ?? 0,
            version: 0,
          },
        });
      }

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'inventory.count.create',
        resourceType: 'inventory_count_session',
        resourceId: sessionId,
        before: null,
        after: { status: 'counting', isBlind: true },
        metadata: { siteId: input.siteId, lineCount: input.productIds.length },
        operationId: ctx.envelope.operationId,
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_count_sessions',
        entityId: sessionId,
        operation: 'create',
        data: {
          id: sessionId,
          tenantId: ctx.tenantId,
          siteId: input.siteId,
          status: 'counting',
          isBlind: true,
          version: 0,
        },
      });

      const result = getInventoryCountRecord(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        sessionId
      );
      ctx.completeInTransaction(tx as unknown as DatabaseInstance, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}

export function saveInventoryCount(
  ctx: TransactionalInventoryContext,
  input: SaveInventoryCountInput
) {
  const now = new Date().toISOString();

  return ctx.db.transaction(
    tx => {
      const session = getSessionRow(tx as unknown as DatabaseInstance, ctx.tenantId, input.id);
      if (session.status !== 'counting') throwCountStatus(session.status, 'counting');
      if (session.version !== input.version) throwCountVersion('session', session.id);

      const requestedIds = input.lines.map(line => line.lineId);
      const storedLines = tx
        .select({
          id: inventoryCountLines.id,
          productId: inventoryCountLines.productId,
          status: inventoryCountLines.status,
          version: inventoryCountLines.version,
          syncVersion: inventoryCountLines.syncVersion,
          countedQuantity: inventoryCountLines.countedQuantity,
          expectedQuantity: inventoryCountLines.expectedQuantity,
          expectedBalanceVersion: inventoryCountLines.expectedBalanceVersion,
          trackingMode: inventoryCountLines.trackingMode,
          unitCostSnapshot: inventoryCountLines.unitCostSnapshot,
        })
        .from(inventoryCountLines)
        .where(
          and(
            eq(inventoryCountLines.tenantId, ctx.tenantId),
            eq(inventoryCountLines.sessionId, input.id),
            inArray(inventoryCountLines.id, requestedIds)
          )
        )
        .all();
      if (storedLines.length !== input.lines.length) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Inventory count line not found' });
      }
      const storedById = new Map(storedLines.map(line => [line.id, line]));
      const syncContext = { ...ctx, db: tx as unknown as DatabaseInstance };

      for (const line of input.lines) {
        const stored = storedById.get(line.lineId)!;
        if (stored.status === 'approved' || stored.status === 'cancelled') {
          throwCountStatus(stored.status, 'pending');
        }
        if (stored.version !== line.version) throwCountVersion('line', line.lineId);
        const countedQuantity = roundQuantity(line.countedQuantity);
        if (!Number.isFinite(countedQuantity)) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'INVENTORY_QUANTITY_OUT_OF_RANGE',
            message: 'Counted quantity exceeds supported precision',
          });
        }

        // Capture/refresh the live site balance only on first save or recount.
        // Never overwrite an already-saved pending line's expected snapshot.
        const shouldCaptureSnapshot =
          stored.countedQuantity === null || stored.status === 'recount_required';
        let nextExpectedQuantity = stored.expectedQuantity;
        let nextExpectedBalanceVersion = stored.expectedBalanceVersion;
        let nextUnitCostSnapshot = stored.unitCostSnapshot;
        let nextValueSnapshot: CountValueSnapshot | null = null;
        let newlyInsertedIds: Set<string> | undefined;

        if (shouldCaptureSnapshot) {
          const liveBalance = tx
            .select({
              onHand: inventoryBalances.onHand,
              version: inventoryBalances.version,
            })
            .from(inventoryBalances)
            .where(
              and(
                eq(inventoryBalances.tenantId, ctx.tenantId),
                eq(inventoryBalances.siteId, session.siteId),
                eq(inventoryBalances.productId, stored.productId)
              )
            )
            .get();
          const liveOnHand = liveBalance?.onHand ?? 0;
          const liveBalanceVersion = liveBalance?.version ?? 0;
          const identityRefresh = refreshCountIdentitiesForSave(
            tx as unknown as DatabaseInstance,
            syncContext,
            {
              sessionId: input.id,
              lineId: line.lineId,
              productId: stored.productId,
              siteId: session.siteId,
              mode: stored.trackingMode,
              expectedQuantity: liveOnHand,
              now,
            }
          );
          newlyInsertedIds = identityRefresh.newlyInsertedIds;

          // Keep an identity line's header snapshot aligned with its stored rows
          // whenever refresh declines; approval will flag and resnapshot it.
          if (stored.trackingMode === 'aggregate' || identityRefresh.refreshed) {
            nextExpectedQuantity = liveOnHand;
            nextExpectedBalanceVersion = liveBalanceVersion;
            const liveProduct = tx
              .select({ initialCost: products.initialCost })
              .from(products)
              .where(and(eq(products.id, stored.productId), eq(products.tenantId, ctx.tenantId)))
              .get();
            if (liveProduct) {
              nextUnitCostSnapshot = liveProduct.initialCost;
            }
            if (stored.trackingMode === 'aggregate') {
              nextValueSnapshot = trySnapshotCountValue(
                tx as unknown as DatabaseInstance,
                ctx.tenantId,
                stored.productId
              );
            }
          }
        }

        saveCountIdentities(tx as unknown as DatabaseInstance, syncContext, {
          lineId: line.lineId,
          mode: stored.trackingMode,
          countedQuantity,
          identities: line.identities,
          now,
          newlyInsertedIds,
        });

        const updated = tx
          .update(inventoryCountLines)
          .set({
            status: 'pending',
            recountReasonCode: null,
            recountReason: null,
            discrepancy: null,
            expectedQuantity: nextExpectedQuantity,
            expectedBalanceVersion: nextExpectedBalanceVersion,
            unitCostSnapshot: nextUnitCostSnapshot,
            ...(nextValueSnapshot ?? {}),
            countedQuantity,
            countedBy: ctx.user.id,
            countedAt: now,
            version: stored.version + 1,
            syncStatus: 'pending',
            syncVersion: (stored.syncVersion ?? 0) + 1,
            updatedAt: now,
          })
          .where(
            and(
              eq(inventoryCountLines.id, line.lineId),
              eq(inventoryCountLines.tenantId, ctx.tenantId),
              eq(inventoryCountLines.sessionId, input.id),
              eq(inventoryCountLines.version, line.version)
            )
          )
          .run();
        if (updated.changes !== 1) throwCountVersion('line', line.lineId);

        enqueueSyncInTransaction(syncContext, {
          entityType: 'inventory_count_lines',
          entityId: line.lineId,
          operation: 'update',
          data: {
            id: line.lineId,
            sessionId: input.id,
            status: 'pending',
            expectedBalanceVersion: nextExpectedBalanceVersion,
            countedQuantity,
            countedBy: ctx.user.id,
            countedAt: now,
            version: stored.version + 1,
          },
        });
      }

      const sessionUpdate = tx
        .update(inventoryCountSessions)
        .set({
          version: session.version + 1,
          syncStatus: 'pending',
          syncVersion: (session.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(
          and(
            eq(inventoryCountSessions.id, input.id),
            eq(inventoryCountSessions.tenantId, ctx.tenantId),
            eq(inventoryCountSessions.status, 'counting'),
            eq(inventoryCountSessions.version, input.version)
          )
        )
        .run();
      if (sessionUpdate.changes !== 1) throwCountVersion('session', input.id);

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'inventory.count.save',
        resourceType: 'inventory_count_session',
        resourceId: input.id,
        before: { version: session.version },
        after: { version: session.version + 1 },
        metadata: { siteId: session.siteId, savedLineCount: input.lines.length },
        operationId: ctx.envelope.operationId,
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_count_sessions',
        entityId: input.id,
        operation: 'update',
        data: { id: input.id, status: 'counting', version: session.version + 1 },
      });

      const result = getInventoryCountRecord(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        input.id
      );
      ctx.completeInTransaction(tx as unknown as DatabaseInstance, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}

export function submitInventoryCount(
  ctx: TransactionalInventoryContext,
  input: SubmitInventoryCountInput
) {
  const now = new Date().toISOString();

  return ctx.db.transaction(
    tx => {
      const session = getSessionRow(tx as unknown as DatabaseInstance, ctx.tenantId, input.id);
      if (session.status !== 'counting') throwCountStatus(session.status, 'counting');
      if (session.version !== input.version) throwCountVersion('session', session.id);

      const lines = tx
        .select()
        .from(inventoryCountLines)
        .where(
          and(
            eq(inventoryCountLines.tenantId, ctx.tenantId),
            eq(inventoryCountLines.sessionId, input.id)
          )
        )
        .all();

      const activeLines = lines.filter(
        line => line.status === 'pending' || line.status === 'recount_required'
      );
      if (
        activeLines.length === 0 ||
        activeLines.some(line => line.status !== 'pending' || line.countedQuantity === null)
      ) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'INVENTORY_COUNT_INCOMPLETE',
          message: 'Every count line needs a quantity before submission',
          details: {
            lineCount: activeLines.length,
            countedLineCount: activeLines.filter(
              line => line.status === 'pending' && line.countedQuantity !== null
            ).length,
          },
        });
      }

      const syncContext = { ...ctx, db: tx as unknown as DatabaseInstance };
      const identitiesByLine = readCountIdentities(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        activeLines.map(line => line.id),
        true
      );
      let discrepancyLineCount = 0;
      let absoluteVariance = 0;
      for (const line of activeLines) {
        const discrepancy = quantityDifference(line.countedQuantity!, line.expectedQuantity);
        if (
          discrepancy !== 0 ||
          (identitiesByLine.get(line.id) ?? []).some(
            identity => identity.countedQuantity !== identity.expectedQuantity
          )
        ) {
          discrepancyLineCount += 1;
        }
        absoluteVariance += Math.abs(discrepancy);
        const lineUpdate = tx
          .update(inventoryCountLines)
          .set({
            discrepancy,
            version: line.version + 1,
            syncStatus: 'pending',
            syncVersion: (line.syncVersion ?? 0) + 1,
            updatedAt: now,
          })
          .where(
            and(
              eq(inventoryCountLines.id, line.id),
              eq(inventoryCountLines.tenantId, ctx.tenantId),
              eq(inventoryCountLines.version, line.version)
            )
          )
          .run();
        if (lineUpdate.changes !== 1) throwCountVersion('line', line.id);
        emitRevealedCountIdentities(tx as unknown as DatabaseInstance, syncContext, line.id, now);
        enqueueSyncInTransaction(syncContext, {
          entityType: 'inventory_count_lines',
          entityId: line.id,
          operation: 'update',
          data: {
            id: line.id,
            sessionId: input.id,
            status: line.status,
            expectedQuantity: line.expectedQuantity,
            expectedBalanceVersion: line.expectedBalanceVersion,
            countedQuantity: line.countedQuantity,
            discrepancy,
            version: line.version + 1,
          },
        });
      }

      const updated = tx
        .update(inventoryCountSessions)
        .set({
          status: 'submitted',
          submittedBy: ctx.user.id,
          submittedAt: now,
          version: session.version + 1,
          syncStatus: 'pending',
          syncVersion: (session.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(
          and(
            eq(inventoryCountSessions.id, input.id),
            eq(inventoryCountSessions.tenantId, ctx.tenantId),
            eq(inventoryCountSessions.status, 'counting'),
            eq(inventoryCountSessions.version, input.version)
          )
        )
        .run();
      if (updated.changes !== 1) throwCountVersion('session', input.id);

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'inventory.count.submit',
        resourceType: 'inventory_count_session',
        resourceId: input.id,
        before: { status: 'counting' },
        after: { status: 'submitted' },
        metadata: { siteId: session.siteId, discrepancyLineCount, absoluteVariance },
        operationId: ctx.envelope.operationId,
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_count_sessions',
        entityId: input.id,
        operation: 'update',
        data: {
          id: input.id,
          status: 'submitted',
          submittedBy: ctx.user.id,
          submittedAt: now,
          version: session.version + 1,
        },
      });

      const result = getInventoryCountRecord(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        input.id
      );
      ctx.completeInTransaction(tx as unknown as DatabaseInstance, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}

export async function approveInventoryCount(
  ctx: TransactionalInventoryContext,
  input: ApproveInventoryCountInput
) {
  const businessClock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const now = businessClock.nowIso;

  return ctx.db.transaction(
    tx => {
      assertTenantBusinessClockCurrent(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        businessClock
      );
      const session = getSessionRow(tx as unknown as DatabaseInstance, ctx.tenantId, input.id);
      if (session.status !== 'submitted') throwCountStatus(session.status, 'submitted');
      if (session.version !== input.version) throwCountVersion('session', session.id);

      const lines = tx
        .select({
          id: inventoryCountLines.id,
          productId: inventoryCountLines.productId,
          unitId: inventoryCountLines.unitId,
          trackingMode: inventoryCountLines.trackingMode,
          status: inventoryCountLines.status,
          expectedQuantity: inventoryCountLines.expectedQuantity,
          expectedBalanceVersion: inventoryCountLines.expectedBalanceVersion,
          countedQuantity: inventoryCountLines.countedQuantity,
          discrepancy: inventoryCountLines.discrepancy,
          unitCostSnapshot: inventoryCountLines.unitCostSnapshot,
          expectedValuationVersion: inventoryCountLines.expectedValuationVersion,
          expectedValuationQuantity: inventoryCountLines.expectedValuationQuantity,
          expectedInventoryValueCents: inventoryCountLines.expectedInventoryValueCents,
          expectedCogsValueCents: inventoryCountLines.expectedCogsValueCents,
          cogsUnitCostSnapshot: inventoryCountLines.cogsUnitCostSnapshot,
          countedBy: inventoryCountLines.countedBy,
          countedAt: inventoryCountLines.countedAt,
          version: inventoryCountLines.version,
          syncVersion: inventoryCountLines.syncVersion,
          productName: products.name,
          productIsActive: products.isActive,
          productInitialCost: products.initialCost,
          tracksLots: products.tracksLots,
          tracksSerials: products.tracksSerials,
          catalogType: products.catalogType,
          tracksStock: products.tracksStock,
        })
        .from(inventoryCountLines)
        .innerJoin(
          products,
          and(eq(inventoryCountLines.productId, products.id), eq(products.tenantId, ctx.tenantId))
        )
        .where(
          and(
            eq(inventoryCountLines.tenantId, ctx.tenantId),
            eq(inventoryCountLines.sessionId, input.id)
          )
        )
        .all();

      const alreadyApprovedLines = lines.filter(line => line.status === 'approved');
      const pendingLines = lines.filter(line => line.status === 'pending');
      const recountLinesInSubmitted = lines.filter(line => line.status === 'recount_required');

      if (
        pendingLines.length === 0 ||
        recountLinesInSubmitted.length > 0 ||
        pendingLines.some(line => line.countedQuantity === null)
      ) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'INVENTORY_COUNT_INCOMPLETE',
          message: 'Submitted count is missing a counted quantity',
        });
      }

      const productIds = pendingLines.map(line => line.productId);
      const balanceRows = tx
        .select({
          productId: inventoryBalances.productId,
          onHand: inventoryBalances.onHand,
          version: inventoryBalances.version,
        })
        .from(inventoryBalances)
        .where(
          and(
            eq(inventoryBalances.tenantId, ctx.tenantId),
            eq(inventoryBalances.siteId, session.siteId),
            inArray(inventoryBalances.productId, productIds)
          )
        )
        .all();
      const balanceByProduct = new Map(
        balanceRows.map(row => [row.productId, { onHand: row.onHand, version: row.version ?? 0 }])
      );

      const baseUnitRows = tx
        .select({
          productId: unitXProduct.productId,
          unitId: unitXProduct.unitId,
          equivalence: unitXProduct.equivalence,
          unitIsActive: units.isActive,
        })
        .from(unitXProduct)
        .innerJoin(units, and(eq(unitXProduct.unitId, units.id), eq(units.tenantId, ctx.tenantId)))
        .where(and(inArray(unitXProduct.productId, productIds), eq(unitXProduct.isBase, true)))
        .all();
      const baseUnitByProduct = new Map<
        string,
        { unitId: string; equivalence: number; unitIsActive: boolean | null }
      >();
      const ambiguousBaseUnits = new Set<string>();
      for (const row of baseUnitRows) {
        if (baseUnitByProduct.has(row.productId)) ambiguousBaseUnits.add(row.productId);
        else baseUnitByProduct.set(row.productId, row);
      }

      type PendingLine = (typeof pendingLines)[number];
      interface ValidPendingLine {
        line: PendingLine;
        valuation: ProductValuationState | null;
        catalogValid: boolean;
        currentTrackingMode: CountTrackingMode | null;
      }
      interface AffectedPendingLine {
        line: PendingLine;
        errorCode: string;
        message: string;
        catalogValid: boolean;
        currentTrackingMode: CountTrackingMode | null;
      }

      const validLines: ValidPendingLine[] = [];
      const affectedLines: AffectedPendingLine[] = [];

      for (const line of pendingLines) {
        const currentTrackingMode: CountTrackingMode | null =
          line.tracksLots && line.tracksSerials ? null : countTrackingMode(line);
        const currentBaseUnit = baseUnitByProduct.get(line.productId);
        const catalogValid =
          line.productIsActive !== false &&
          line.tracksStock !== false &&
          line.catalogType !== 'variant_parent' &&
          currentBaseUnit !== undefined &&
          !ambiguousBaseUnits.has(line.productId) &&
          currentBaseUnit.unitId === line.unitId &&
          currentBaseUnit.equivalence === 1 &&
          currentBaseUnit.unitIsActive !== false;

        if (
          currentTrackingMode === null ||
          currentTrackingMode !== line.trackingMode ||
          line.catalogType === 'variant_parent' ||
          line.tracksStock === false
        ) {
          affectedLines.push({
            line,
            errorCode: 'INVENTORY_COUNT_IDENTITY_TRACKING_REQUIRED',
            message: 'Product tracking policy changed after this count started',
            catalogValid,
            currentTrackingMode,
          });
          continue;
        }

        if (!catalogValid) {
          affectedLines.push({
            line,
            errorCode: 'INVENTORY_COUNT_CATALOG_CHANGED',
            message: 'Product or base-unit policy changed after this count started',
            catalogValid,
            currentTrackingMode,
          });
          continue;
        }

        const identityFailure = checkCountIdentitiesUnchanged(
          tx as unknown as DatabaseInstance,
          ctx.tenantId,
          {
            lineId: line.id,
            mode: line.trackingMode,
            siteId: session.siteId,
            productId: line.productId,
            countedQuantity: line.countedQuantity!,
          }
        );
        if (identityFailure) {
          affectedLines.push({
            line,
            errorCode: identityFailure.errorCode,
            message: identityFailure.message,
            catalogValid,
            currentTrackingMode,
          });
          continue;
        }

        const currentBalance = balanceByProduct.get(line.productId);
        const currentQuantity = currentBalance?.onHand ?? 0;
        const currentBalanceVersion = currentBalance?.version ?? 0;
        if (
          currentQuantity !== line.expectedQuantity ||
          currentBalanceVersion !== line.expectedBalanceVersion
        ) {
          affectedLines.push({
            line,
            errorCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
            message: 'Site stock changed after the count snapshot was captured',
            catalogValid,
            currentTrackingMode,
          });
          continue;
        }

        const valuationCheck = readCountApprovalValuation(
          tx as unknown as DatabaseInstance,
          ctx.tenantId,
          line
        );
        if (!valuationCheck.ok) {
          affectedLines.push({
            line,
            errorCode: valuationCheck.errorCode,
            message: valuationCheck.message,
            catalogValid,
            currentTrackingMode,
          });
          continue;
        }

        validLines.push({
          line,
          valuation: valuationCheck.valuation,
          catalogValid,
          currentTrackingMode,
        });
      }

      const syncContext = { ...ctx, db: tx as unknown as DatabaseInstance };
      let appliedValidCount = 0;
      let adjustedLineCount = 0;
      let signedVariance = 0;

      for (const candidate of validLines) {
        const { line, valuation } = candidate;
        try {
          const outcome = tx.transaction(lineTx => {
            const lineDb = lineTx as unknown as DatabaseInstance;
            const lineSyncContext = { ...ctx, db: lineDb };
            const countedQuantity = roundQuantity(line.countedQuantity!);
            const discrepancy = quantityDifference(countedQuantity, line.expectedQuantity);

            // 1. Apply identity custody updates before zero-delta early return so
            // opposite lot variances (net 0 quantity, non-zero value) always apply.
            let valueDelta: InventoryValueDelta | null = applyCountIdentities(
              lineDb,
              lineSyncContext,
              {
                lineId: line.id,
                mode: line.trackingMode,
                siteId: session.siteId,
                productId: line.productId,
                sessionId: input.id,
                actorId: ctx.user.id,
                now,
                businessDate: businessClock.businessDate,
              }
            );

            // 2. Record physical count entry using live initial cost for aggregate lines.
            const liveInitialCost = valuation ? valuation.initialCost : line.unitCostSnapshot;
            const entryId = nanoid();
            lineTx
              .insert(initialInventory)
              .values({
                id: entryId,
                tenantId: ctx.tenantId,
                productId: line.productId,
                unitId: line.unitId,
                siteId: session.siteId,
                mode: 'physical',
                quantity: countedQuantity,
                unitEquivalence: 1,
                normalizedQuantity: countedQuantity,
                cost: liveInitialCost,
                previousStock: line.expectedQuantity,
                newStock: countedQuantity,
                notes: session.notes,
                createdBy: ctx.user.id,
                syncStatus: 'pending',
                syncVersion: 1,
                createdAt: now,
              })
              .run();
            enqueueSyncInTransaction(lineSyncContext, {
              entityType: 'initial_inventory',
              entityId: entryId,
              operation: 'create',
              data: {
                id: entryId,
                productId: line.productId,
                siteId: session.siteId,
                mode: 'physical',
                quantity: countedQuantity,
                previousStock: line.expectedQuantity,
                newStock: countedQuantity,
                countSessionId: input.id,
              },
            });

            // 3. Mark line approved and persist live valuation basis observed at approval.
            const lineUpdate = lineTx
              .update(inventoryCountLines)
              .set({
                status: 'approved',
                approvedBy: ctx.user.id,
                approvedAt: now,
                recountReasonCode: null,
                recountReason: null,
                discrepancy,
                ...(valuation
                  ? {
                      unitCostSnapshot: valuation.initialCost,
                      expectedValuationVersion: valuation.version,
                      expectedValuationQuantity: valuation.quantity,
                      expectedInventoryValueCents: toInventoryCents(valuation.inventoryValue),
                      expectedCogsValueCents: toInventoryCents(valuation.cogsValue),
                      cogsUnitCostSnapshot: valuation.cost,
                    }
                  : {}),
                version: line.version + 1,
                syncStatus: 'pending',
                syncVersion: (line.syncVersion ?? 0) + 1,
                updatedAt: now,
              })
              .where(
                and(
                  eq(inventoryCountLines.id, line.id),
                  eq(inventoryCountLines.tenantId, ctx.tenantId),
                  eq(inventoryCountLines.version, line.version)
                )
              )
              .run();
            if (lineUpdate.changes !== 1) throwCountVersion('line', line.id);

            enqueueSyncInTransaction(lineSyncContext, {
              entityType: 'inventory_count_lines',
              entityId: line.id,
              operation: 'update',
              data: {
                id: line.id,
                sessionId: input.id,
                status: 'approved',
                approvedBy: ctx.user.id,
                approvedAt: now,
                expectedQuantity: line.expectedQuantity,
                expectedBalanceVersion: line.expectedBalanceVersion,
                countedQuantity,
                discrepancy,
                version: line.version + 1,
              },
            });

            // 4. Zero-delta early return.
            if (
              discrepancy === 0 &&
              (valueDelta === null ||
                (valueDelta.inventoryValue === 0 && valueDelta.cogsValue === 0))
            ) {
              return { adjusted: false, discrepancy };
            }

            // 5. Apply site balance delta and record adjustment movement.
            applyInventoryBalanceDelta(lineDb, {
              tenantId: ctx.tenantId,
              siteId: session.siteId,
              productId: line.productId,
              delta: discrepancy,
              initialOnHandIfMissing: line.expectedQuantity,
              serialAware: line.trackingMode === 'serials',
              onValueDelta: values => {
                if (values) valueDelta = values;
              },
              now,
            });
            const movementId = nanoid();
            lineTx
              .insert(inventoryMovements)
              .values({
                id: movementId,
                tenantId: ctx.tenantId,
                productId: line.productId,
                siteId: session.siteId,
                type: 'adjustment',
                quantity: Math.abs(discrepancy),
                previousStock: line.expectedQuantity,
                newStock: countedQuantity,
                reference: `inventory-count:${input.id}`,
                inventoryValueDeltaCents: valueDelta
                  ? toInventoryCents(valueDelta.inventoryValue)
                  : null,
                cogsValueDeltaCents: valueDelta ? toInventoryCents(valueDelta.cogsValue) : null,
                notes: session.notes,
                createdBy: ctx.user.id,
                syncStatus: 'pending',
                syncVersion: 1,
                createdAt: now,
              })
              .run();
            enqueueSyncInTransaction(lineSyncContext, {
              entityType: 'inventory_movements',
              entityId: movementId,
              operation: 'create',
              data: {
                id: movementId,
                productId: line.productId,
                siteId: session.siteId,
                type: 'adjustment',
                quantity: Math.abs(discrepancy),
                previousStock: line.expectedQuantity,
                newStock: countedQuantity,
                countSessionId: input.id,
                inventoryValueDeltaCents: valueDelta
                  ? toInventoryCents(valueDelta.inventoryValue)
                  : null,
                cogsValueDeltaCents: valueDelta ? toInventoryCents(valueDelta.cogsValue) : null,
              },
            });

            return { adjusted: true, discrepancy };
          });

          appliedValidCount += 1;
          signedVariance += outcome.discrepancy;
          if (outcome.adjusted) adjustedLineCount += 1;
        } catch (error) {
          if (
            error instanceof TRPCError &&
            error.cause instanceof ServerErrorWithCode &&
            RECOUNTABLE_APPLY_ERROR_CODES.has(error.cause.errorCode)
          ) {
            affectedLines.push({
              line,
              errorCode: normalizeRecountErrorCode(error.cause.errorCode),
              message: error.cause.message,
              catalogValid: candidate.catalogValid,
              currentTrackingMode: candidate.currentTrackingMode,
            });
            continue;
          }
          throw error;
        }
      }

      if (affectedLines.length === 0) {
        const updated = tx
          .update(inventoryCountSessions)
          .set({
            status: 'approved',
            approvedBy: ctx.user.id,
            approvedAt: now,
            version: session.version + 1,
            syncStatus: 'pending',
            syncVersion: (session.syncVersion ?? 0) + 1,
            updatedAt: now,
          })
          .where(
            and(
              eq(inventoryCountSessions.id, input.id),
              eq(inventoryCountSessions.tenantId, ctx.tenantId),
              eq(inventoryCountSessions.status, 'submitted'),
              eq(inventoryCountSessions.version, input.version)
            )
          )
          .run();
        if (updated.changes !== 1) throwCountVersion('session', input.id);

        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user.id,
          action: 'inventory.count.approve',
          resourceType: 'inventory_count_session',
          resourceId: input.id,
          before: { status: 'submitted' },
          after: { status: 'approved' },
          metadata: {
            siteId: session.siteId,
            lineCount: lines.length,
            approvedLineCount: appliedValidCount,
            totalApprovedLineCount: alreadyApprovedLines.length + appliedValidCount,
            adjustedLineCount,
            signedVariance,
          },
          operationId: ctx.envelope.operationId,
        });
        enqueueSyncInTransaction(syncContext, {
          entityType: 'inventory_count_sessions',
          entityId: input.id,
          operation: 'update',
          data: {
            id: input.id,
            status: 'approved',
            approvedBy: ctx.user.id,
            approvedAt: now,
            version: session.version + 1,
          },
        });
      } else {
        const recountLinesAudit: Array<Record<string, unknown>> = [];
        for (const affected of affectedLines) {
          const { line } = affected;
          const identityAudit =
            line.trackingMode === 'aggregate'
              ? null
              : readCountIdentityObservationsForAudit(
                  tx as unknown as DatabaseInstance,
                  ctx.tenantId,
                  line.id
                );
          recountLinesAudit.push({
            lineId: line.id,
            productId: line.productId,
            productName: line.productName,
            reasonCode: affected.errorCode,
            countedBy: line.countedBy,
            countedAt: line.countedAt,
            previousExpectedQuantity: line.expectedQuantity,
            previousCountedQuantity: line.countedQuantity,
            ...(identityAudit ?? {}),
          });

          const liveBalance = tx
            .select({
              onHand: inventoryBalances.onHand,
              version: inventoryBalances.version,
            })
            .from(inventoryBalances)
            .where(
              and(
                eq(inventoryBalances.tenantId, ctx.tenantId),
                eq(inventoryBalances.siteId, session.siteId),
                eq(inventoryBalances.productId, line.productId)
              )
            )
            .get();
          const liveOnHand = liveBalance?.onHand ?? 0;
          const liveBalanceVersion = liveBalance?.version ?? 0;

          let shouldRefreshLineSnapshot = false;
          let refreshedValueSnapshot: CountValueSnapshot | null = null;
          if (line.trackingMode === 'aggregate') {
            if (affected.catalogValid) {
              shouldRefreshLineSnapshot = true;
              refreshedValueSnapshot = trySnapshotCountValue(
                tx as unknown as DatabaseInstance,
                ctx.tenantId,
                line.productId
              );
            }
          } else {
            const resnap = resnapshotCountIdentitiesForRecount(
              tx as unknown as DatabaseInstance,
              syncContext,
              {
                sessionId: input.id,
                lineId: line.id,
                productId: line.productId,
                siteId: session.siteId,
                mode: line.trackingMode,
                currentTrackingMode: affected.currentTrackingMode,
                catalogValid: affected.catalogValid,
                liveExpectedQuantity: liveOnHand,
                now,
              }
            );
            shouldRefreshLineSnapshot = resnap.resnapshotted;
          }

          const nextExpectedBalanceVersion = shouldRefreshLineSnapshot
            ? liveBalanceVersion
            : line.expectedBalanceVersion;
          const lineUpdate = tx
            .update(inventoryCountLines)
            .set({
              status: 'recount_required',
              recountReasonCode: affected.errorCode,
              recountReason: affected.message,
              countedQuantity: null,
              discrepancy: null,
              ...(shouldRefreshLineSnapshot
                ? {
                    expectedQuantity: liveOnHand,
                    expectedBalanceVersion: liveBalanceVersion,
                    unitCostSnapshot: line.productInitialCost,
                    ...(refreshedValueSnapshot ?? {}),
                  }
                : {}),
              version: line.version + 1,
              syncStatus: 'pending',
              syncVersion: (line.syncVersion ?? 0) + 1,
              updatedAt: now,
            })
            .where(
              and(
                eq(inventoryCountLines.id, line.id),
                eq(inventoryCountLines.tenantId, ctx.tenantId),
                eq(inventoryCountLines.version, line.version)
              )
            )
            .run();
          if (lineUpdate.changes !== 1) throwCountVersion('line', line.id);

          // Redacted sync payload: omit expectedQuantity and discrepancy while recounting.
          enqueueSyncInTransaction(syncContext, {
            entityType: 'inventory_count_lines',
            entityId: line.id,
            operation: 'update',
            data: {
              id: line.id,
              sessionId: input.id,
              status: 'recount_required',
              recountReasonCode: affected.errorCode,
              recountReason: affected.message,
              expectedBalanceVersion: nextExpectedBalanceVersion,
              countedQuantity: null,
              version: line.version + 1,
            },
          });
        }

        const updated = tx
          .update(inventoryCountSessions)
          .set({
            status: 'counting',
            version: session.version + 1,
            syncStatus: 'pending',
            syncVersion: (session.syncVersion ?? 0) + 1,
            updatedAt: now,
          })
          .where(
            and(
              eq(inventoryCountSessions.id, input.id),
              eq(inventoryCountSessions.tenantId, ctx.tenantId),
              eq(inventoryCountSessions.status, 'submitted'),
              eq(inventoryCountSessions.version, input.version)
            )
          )
          .run();
        if (updated.changes !== 1) throwCountVersion('session', input.id);

        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user.id,
          action: 'inventory.count.approve',
          resourceType: 'inventory_count_session',
          resourceId: input.id,
          before: { status: 'submitted' },
          after: { status: 'counting' },
          metadata: {
            siteId: session.siteId,
            partial: appliedValidCount > 0 || alreadyApprovedLines.length > 0,
            approvedLineCount: appliedValidCount,
            totalApprovedLineCount: alreadyApprovedLines.length + appliedValidCount,
            recountLineCount: affectedLines.length,
            adjustedLineCount,
            signedVariance,
            recountLines: recountLinesAudit,
          },
          operationId: ctx.envelope.operationId,
        });
        enqueueSyncInTransaction(syncContext, {
          entityType: 'inventory_count_sessions',
          entityId: input.id,
          operation: 'update',
          data: {
            id: input.id,
            status: 'counting',
            version: session.version + 1,
          },
        });
      }

      const result = getInventoryCountRecord(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        input.id
      );
      ctx.completeInTransaction(tx as unknown as DatabaseInstance, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}

export function rejectInventoryCount(
  ctx: TransactionalInventoryContext,
  input: RejectInventoryCountInput
) {
  const now = new Date().toISOString();

  return ctx.db.transaction(
    tx => {
      const session = getSessionRow(tx as unknown as DatabaseInstance, ctx.tenantId, input.id);
      if (session.status !== 'submitted') throwCountStatus(session.status, 'submitted');
      if (session.version !== input.version) throwCountVersion('session', session.id);

      const approvedLine = tx
        .select({ id: inventoryCountLines.id })
        .from(inventoryCountLines)
        .where(
          and(
            eq(inventoryCountLines.tenantId, ctx.tenantId),
            eq(inventoryCountLines.sessionId, input.id),
            eq(inventoryCountLines.status, 'approved')
          )
        )
        .get();
      if (approvedLine) {
        throwCountStatus('partially_approved', 'unapproved_submitted');
      }

      const updated = tx
        .update(inventoryCountSessions)
        .set({
          status: 'rejected',
          rejectionReason: input.reason,
          rejectedBy: ctx.user.id,
          rejectedAt: now,
          version: session.version + 1,
          syncStatus: 'pending',
          syncVersion: (session.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(
          and(
            eq(inventoryCountSessions.id, input.id),
            eq(inventoryCountSessions.tenantId, ctx.tenantId),
            eq(inventoryCountSessions.status, 'submitted'),
            eq(inventoryCountSessions.version, input.version)
          )
        )
        .run();
      if (updated.changes !== 1) throwCountVersion('session', input.id);

      const syncContext = { ...ctx, db: tx as unknown as DatabaseInstance };
      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'inventory.count.reject',
        resourceType: 'inventory_count_session',
        resourceId: input.id,
        before: { status: 'submitted' },
        after: { status: 'rejected' },
        metadata: { siteId: session.siteId, reason: input.reason },
        operationId: ctx.envelope.operationId,
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_count_sessions',
        entityId: input.id,
        operation: 'update',
        data: {
          id: input.id,
          status: 'rejected',
          rejectionReason: input.reason,
          rejectedBy: ctx.user.id,
          rejectedAt: now,
          version: session.version + 1,
        },
      });

      const result = getInventoryCountRecord(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        input.id
      );
      ctx.completeInTransaction(tx as unknown as DatabaseInstance, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}

export function cancelInventoryCount(
  ctx: TransactionalInventoryContext,
  input: CancelInventoryCountInput
) {
  const now = new Date().toISOString();

  return ctx.db.transaction(
    tx => {
      const session = getSessionRow(tx as unknown as DatabaseInstance, ctx.tenantId, input.id);
      if (session.version !== input.version) throwCountVersion('session', session.id);

      const lines = tx
        .select({
          id: inventoryCountLines.id,
          status: inventoryCountLines.status,
          version: inventoryCountLines.version,
          syncVersion: inventoryCountLines.syncVersion,
        })
        .from(inventoryCountLines)
        .where(
          and(
            eq(inventoryCountLines.tenantId, ctx.tenantId),
            eq(inventoryCountLines.sessionId, input.id)
          )
        )
        .all();

      const alreadyApprovedCount = lines.filter(line => line.status === 'approved').length;
      const canCancel =
        session.status === 'counting' ||
        (session.status === 'submitted' && alreadyApprovedCount > 0);
      if (!canCancel) {
        throwCountStatus(session.status, 'counting');
      }

      const syncContext = { ...ctx, db: tx as unknown as DatabaseInstance };
      const linesToCancel = lines.filter(
        line => line.status === 'pending' || line.status === 'recount_required'
      );
      for (const line of linesToCancel) {
        const lineUpdate = tx
          .update(inventoryCountLines)
          .set({
            status: 'cancelled',
            discrepancy: null,
            recountReasonCode: null,
            recountReason: null,
            version: line.version + 1,
            syncStatus: 'pending',
            syncVersion: (line.syncVersion ?? 0) + 1,
            updatedAt: now,
          })
          .where(
            and(
              eq(inventoryCountLines.id, line.id),
              eq(inventoryCountLines.tenantId, ctx.tenantId),
              eq(inventoryCountLines.version, line.version)
            )
          )
          .run();
        if (lineUpdate.changes !== 1) throwCountVersion('line', line.id);

        enqueueSyncInTransaction(syncContext, {
          entityType: 'inventory_count_lines',
          entityId: line.id,
          operation: 'update',
          data: {
            id: line.id,
            sessionId: input.id,
            status: 'cancelled',
            version: line.version + 1,
          },
        });
      }

      const nextStatus: InventoryCountStatus = alreadyApprovedCount > 0 ? 'approved' : 'cancelled';
      const nextApprovedBy =
        alreadyApprovedCount > 0 ? (session.approvedBy ?? ctx.user.id) : session.approvedBy;
      const nextApprovedAt =
        alreadyApprovedCount > 0 ? (session.approvedAt ?? now) : session.approvedAt;

      const updated = tx
        .update(inventoryCountSessions)
        .set({
          status: nextStatus,
          approvedBy: nextApprovedBy,
          approvedAt: nextApprovedAt,
          cancellationReason: input.reason,
          cancelledBy: ctx.user.id,
          cancelledAt: now,
          version: session.version + 1,
          syncStatus: 'pending',
          syncVersion: (session.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(
          and(
            eq(inventoryCountSessions.id, input.id),
            eq(inventoryCountSessions.tenantId, ctx.tenantId),
            eq(inventoryCountSessions.status, session.status),
            eq(inventoryCountSessions.version, input.version)
          )
        )
        .run();
      if (updated.changes !== 1) throwCountVersion('session', input.id);

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'inventory.count.cancel',
        resourceType: 'inventory_count_session',
        resourceId: input.id,
        before: { status: session.status },
        after: { status: nextStatus },
        metadata: {
          siteId: session.siteId,
          reason: input.reason,
          approvedLineCount: alreadyApprovedCount,
          cancelledLineCount: linesToCancel.length,
        },
        operationId: ctx.envelope.operationId,
      });
      enqueueSyncInTransaction(syncContext, {
        entityType: 'inventory_count_sessions',
        entityId: input.id,
        operation: 'update',
        data: {
          id: input.id,
          status: nextStatus,
          ...(alreadyApprovedCount > 0
            ? { approvedBy: nextApprovedBy, approvedAt: nextApprovedAt }
            : {}),
          cancellationReason: input.reason,
          cancelledBy: ctx.user.id,
          cancelledAt: now,
          version: session.version + 1,
        },
      });

      const result = getInventoryCountRecord(
        tx as unknown as DatabaseInstance,
        ctx.tenantId,
        input.id
      );
      ctx.completeInTransaction(tx as unknown as DatabaseInstance, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}
