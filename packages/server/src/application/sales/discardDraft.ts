import { cancelExternalSale } from '../external-orders/sale-binding.js';
/**
 * Cancels a parked or claimed draft. Drafts debit stock at creation, so the
 * same quantities go back to `inventory_balances`; prepared lines are then
 * written off as waste. No fiscal document or cash movement is involved.
 *
 * @module application/sales/discardDraft
 */

import { adoptLegacyKitchenSale } from '../kds/legacy.js';
import { reconcileKitchenSaleInTransaction } from '../kds/sale-lifecycle.js';
import { tickDefaultHardwareWorker } from '../../services/peripherals/hardware-worker.js';
import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { operationEvents, products, saleItems, sales } from '../../db/schema.js';
import { getProductStockTotals } from '../../services/inventory-balances.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { createModuleLogger } from '../../logging/logger.js';
import {
  claimShiftLossPreventionApproval,
  recordShiftLossPreventionTrigger,
} from '../../services/loss-prevention/index.js';
import {
  consumeManagerApprovalGrant,
  enqueueConsumedManagerApprovalBestEffort,
  type ManagerApprovalClaim,
} from '../../services/manager-approvals.js';
import { reverseSaleItemsStock, writeOffReversedMovements } from './inventory-policy.js';
import { readDiscardEvidence } from './discard-evidence.js';
import {
  assertDiscardApprovalSite,
  evaluateDiscardPolicy,
  type DiscardPolicy,
} from './discard-policy.js';
import { reverseBundleComponentsInTransaction } from '../../services/product-bundles.js';
import { reverseModifierBomInTransaction } from '../../services/restaurant/modifier-bom.js';
import {
  enqueueInventoryLotUpdatesForSaleInTransaction,
  restoreLotsForSale,
} from '../../services/inventory-lots/index.js';
import { emitCompleteSaleEffects, type JournalEffectInput } from './journal-effects.js';
import { transitionSaleSerials } from '../../services/product-serials.js';
import type { CompleteSaleContext } from './types.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';
import { closeRestaurantCheckForSale } from '../restaurant/service-lifecycle.js';
import { resolveDraftSiteEvidence } from './draft-site.js';
import { ownsActiveDraftClaim, ownsParkedDraft } from './draft-ownership.js';

const fallbackLog = createModuleLogger('application/sales/discardDraft');

async function lookupJournalEventId(
  db: DatabaseInstance,
  tenantId: string,
  operationId: string | undefined
): Promise<string | null> {
  if (!operationId) {
    return null;
  }
  const row = await db
    .select({ id: operationEvents.id })
    .from(operationEvents)
    .where(
      and(eq(operationEvents.tenantId, tenantId), eq(operationEvents.operationId, operationId))
    )
    .get();
  return row?.id ?? null;
}

const MIN_REASON_LENGTH = 3;

export interface DiscardDraftInput {
  saleId: string;
  /** Required when the draft is controlled without a grant; a grant brings the approved one. */
  reason?: string | undefined;
  approvalRequestId?: string | undefined;
}

export interface DiscardDraftResult {
  id: string;
  status: 'cancelled';
  /**
   * Journal `operation_events` row id when the call carried an
   * envelope; null otherwise.
   */
  journalEventId: string | null;
}

/** What the writer decided, kept outside it so a rollback does not lose the trigger. */
interface DiscardApprovalState {
  policy: DiscardPolicy | null;
  claim: ManagerApprovalClaim | null;
}

function recordDiscardTrigger(
  ctx: CompleteSaleContext,
  input: DiscardDraftInput,
  db: DatabaseInstance,
  policy: DiscardPolicy
): void {
  recordShiftLossPreventionTrigger({
    db,
    tenantId: ctx.tenantId,
    actorId: ctx.user.id,
    siteId: policy.siteId,
    resourceType: 'sale',
    resourceId: input.saleId,
    evaluation: policy.evaluation,
    approvalRequestId: input.approvalRequestId,
    operationId: ctx.envelope?.operationId,
  });
}

export async function discardDraft(
  ctx: CompleteSaleContext,
  input: DiscardDraftInput
): Promise<DiscardDraftResult> {
  const approval: DiscardApprovalState = { policy: null, claim: null };
  try {
    return await runDiscardDraft(ctx, input, approval);
  } catch (error) {
    // The rollback also removed the trigger; a denied attempt must still leave it.
    if (approval.policy) {
      try {
        recordDiscardTrigger(ctx, input, ctx.db, approval.policy);
      } catch (triggerError) {
        (ctx.log ?? fallbackLog).warn(
          { err: triggerError, saleId: input.saleId },
          'loss prevention trigger could not be recorded after a rejected discard'
        );
      }
    }
    throw error;
  }
}

async function runDiscardDraft(
  ctx: CompleteSaleContext,
  input: DiscardDraftInput,
  approval: DiscardApprovalState
): Promise<DiscardDraftResult> {
  const log = ctx.log ?? fallbackLog;
  const businessClock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);
  const journalEventId = await lookupJournalEventId(
    ctx.db,
    ctx.tenantId,
    ctx.envelope?.operationId
  );

  const existing = await ctx.db
    .select()
    .from(sales)
    .where(and(eq(sales.id, input.saleId), eq(sales.tenantId, ctx.tenantId)))
    .get();

  if (!existing) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'SALE_NOT_FOUND',
      message: 'Sale not found',
    });
  }

  if (existing.status !== 'draft') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_DRAFT_REQUIRED',
      message: 'Only draft sales can be discarded',
      details: { operation: 'discard', actualStatus: existing.status },
    });
  }

  const actorRole = ctx.user.role;
  const canOverride = actorRole === 'manager' || actorRole === 'admin';
  const ownsActiveClaim = ownsActiveDraftClaim(existing, ctx.user.id, ctx.deviceId);
  if (!ownsActiveClaim && !ownsParkedDraft(existing, ctx.user.id) && !canOverride) {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'SALE_SUSPEND_OWNERSHIP_REQUIRED',
      message: 'Only the cashier who owns this draft can discard it',
      details: { operation: 'discard' },
    });
  }

  const now = businessClock.nowIso;

  let inventoryMovementIds: string[] = [];
  let auditLogId: string | null = null;
  let restoredLotIds: string[] = [];
  let syncOutboxIds: string[] = [];
  let discardedSaleNumber = existing.saleNumber;

  ctx.db.transaction(
    tx => {
      // Own the aggregate before reading its lines or current stock. Without
      // this in-transaction revalidation, a concurrent checkout could commit
      // while this command still reversed the stale draft snapshot.
      const current = tx
        .select()
        .from(sales)
        .where(and(eq(sales.id, input.saleId), eq(sales.tenantId, ctx.tenantId)))
        .get();
      if (!current) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'SALE_NOT_FOUND',
          message: 'Sale not found',
        });
      }
      if (current.status !== 'draft') {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'SALE_DRAFT_REQUIRED',
          message: 'Only draft sales can be discarded',
          details: { operation: 'discard', actualStatus: current.status },
        });
      }
      const currentOwnsActiveClaim = ownsActiveDraftClaim(current, ctx.user.id, ctx.deviceId);
      if (!currentOwnsActiveClaim && !ownsParkedDraft(current, ctx.user.id) && !canOverride) {
        throwServerError({
          trpcCode: 'FORBIDDEN',
          errorCode: 'SALE_SUSPEND_OWNERSHIP_REQUIRED',
          message: 'Only the cashier who owns this draft can discard it',
          details: { operation: 'discard' },
        });
      }

      // Re-derive provenance from the aggregate owned by this writer. Neither
      // the operator's selected site nor a future destination can prove where
      // draft inventory was reserved.
      const draftSite = resolveDraftSiteEvidence(tx as unknown as typeof ctx.db, ctx.tenantId, {
        saleId: current.id,
        cashSessionId: current.cashSessionId,
        tableId: current.tableId,
      });
      const authoritativeSaleSiteId = draftSite.siteId;

      const saleLineItems = tx
        .select({
          id: saleItems.id,
          productId: saleItems.productId,
          frozenName: saleItems.productNameSnapshot,
          catalogName: products.name,
          quantity: saleItems.quantity,
          unitEquivalence: saleItems.unitEquivalence,
          // Read the sale-time snapshot, never the live product flag: the
          // reversal must credit exactly what the sale debited even if the
          // product later changed between service and physical inventory.
          tracksStock: saleItems.tracksStockSnapshot,
          inventoryCostCents: saleItems.inventoryCostCents,
          cogsCostCents: saleItems.cogsCostCents,
        })
        .from(saleItems)
        .leftJoin(
          products,
          and(eq(products.id, saleItems.productId), eq(products.tenantId, ctx.tenantId))
        )
        .where(eq(saleItems.saleId, input.saleId))
        .all()
        .map(row => ({ ...row, tracksStock: row.tracksStock ?? true }));
      discardedSaleNumber = current.saleNumber;
      if (!authoritativeSaleSiteId && saleLineItems.some(item => item.tracksStock)) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'SALE_DRAFT_SITE_UNKNOWN',
          message: 'Stock cannot be restored without verifiable draft site provenance',
          details: { saleId: input.saleId },
        });
      }

      // Everything below voids the kitchen lines, so the evidence is read first.
      if (authoritativeSaleSiteId) {
        adoptLegacyKitchenSale(
          tx,
          { tenantId: ctx.tenantId, siteId: authoritativeSaleSiteId, actorId: ctx.user.id },
          input.saleId
        );
      }
      const evidence = readDiscardEvidence(tx, {
        tenantId: ctx.tenantId,
        saleId: input.saleId,
        items: saleLineItems,
      });
      const controlled = evidence.preparedSaleItemIds.size > 0 || evidence.precheckPrinted;
      let reason = input.reason?.trim() || null;
      if (controlled) {
        const policy = evaluateDiscardPolicy(
          tx,
          {
            tenantId: ctx.tenantId,
            siteId: ctx.siteId || null,
            userId: ctx.user.id,
            role: ctx.user.role,
          },
          { siteId: authoritativeSaleSiteId, total: current.total }
        );
        approval.policy = policy;
        assertDiscardApprovalSite(policy, ctx.siteId || null);
        // Claimed on this writer: a rollback releases the grant by itself.
        const claim = claimShiftLossPreventionApproval({
          db: tx,
          tenantId: ctx.tenantId,
          siteId: policy.siteId,
          requesterId: ctx.user.id,
          requesterRole: ctx.user.role,
          action: 'sale_discard',
          resourceType: 'sale',
          resourceId: input.saleId,
          requestId: input.approvalRequestId,
          evaluation: policy.evaluation,
        });
        // Unlike a completed sale, a draft can grow after the manager approved it.
        if (
          claim &&
          (claim.approvedAmount === undefined ||
            roundMoney(claim.approvedAmount) !== roundMoney(current.total))
        ) {
          throwServerError({
            trpcCode: 'FORBIDDEN',
            errorCode: 'MANAGER_APPROVAL_MISMATCH',
            message: 'The draft total changed after it was approved',
          });
        }
        // The approver agreed to that reason; the requester cannot swap it afterwards.
        if (claim) reason = claim.reason;
        if (!reason || reason.length < MIN_REASON_LENGTH) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'SALE_DISCARD_REASON_REQUIRED',
            message: 'A reason is required to discard a prepared draft',
          });
        }
        if (claim) {
          consumeManagerApprovalGrant({
            tx,
            tenantId: ctx.tenantId,
            requesterId: ctx.user.id,
            claim,
            consumedResourceType: 'sale',
            consumedResourceId: input.saleId,
          });
          approval.claim = claim;
        }
      }
      const isPrepared = (item: { id: string }) => evidence.preparedSaleItemIds.has(item.id);
      const restorable = saleLineItems.filter(item => !isPrepared(item));
      const prepared = saleLineItems.filter(isPrepared);

      const productStockState =
        saleLineItems.length === 0
          ? new Map<string, number>()
          : getProductStockTotals(tx, ctx.tenantId, [
              ...new Set(saleLineItems.map(item => item.productId)),
            ]);

      assertTenantBusinessClockCurrent(tx, ctx.tenantId, businessClock);
      if (saleLineItems.length > 0) {
        const reverseLines = (items: typeof saleLineItems): string[] => {
          const reversal = {
            tx,
            tenantId: ctx.tenantId,
            siteId: authoritativeSaleSiteId,
            userId: ctx.user.id,
            saleId: input.saleId,
            saleNumber: current.saleNumber,
            reversalKind: 'discard' as const,
            productStockState,
            now,
          };
          const itemFractions = items.map(item => ({ saleItemId: item.id, fraction: 1 }));
          return [
            ...reverseSaleItemsStock({ ...reversal, items }),
            ...reverseBundleComponentsInTransaction({ ...reversal, itemFractions }),
            ...reverseModifierBomInTransaction({ ...reversal, itemFractions }),
          ];
        };
        const restoredMovementIds = reverseLines(restorable);
        const wastedMovementIds = reverseLines(prepared);
        const writeOffMovementIds = writeOffReversedMovements({
          tx,
          tenantId: ctx.tenantId,
          movementIds: wastedMovementIds,
          reference: `sale-discard:${input.saleId}`,
          notes: `Discarded prepared order ${current.saleNumber}: ${reason}`,
          userId: ctx.user.id,
          now,
          productStockState,
        });
        inventoryMovementIds = [
          ...restoredMovementIds,
          ...wastedMovementIds,
          ...writeOffMovementIds,
        ];
        // Auditoría 2026-07 — restore consumed lots on draft discard.
        restoredLotIds = restoreLotsForSale(tx, {
          tenantId: ctx.tenantId,
          saleId: input.saleId,
          now,
          businessDate: businessClock.businessDate,
          saleItemIds: restorable.map(item => item.id),
        }).lotIds;
        transitionSaleSerials(tx as unknown as typeof ctx.db, {
          tenantId: ctx.tenantId,
          saleItemIds: saleLineItems.map(item => item.id),
          from: 'reserved',
          to: 'in_stock',
          clearSaleItem: true,
          now,
          syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
        });
      }

      const cancelled = tx
        .update(sales)
        .set({
          status: 'cancelled',
          suspendedAt: null,
          suspendedBy: null,
          resumedBy: null,
          resumedDeviceId: null,
          suspendedLabel: null,
          syncStatus: 'pending',
          syncVersion: (current.syncVersion ?? 0) + 1,
          updatedAt: now,
        })
        .where(
          and(
            eq(sales.id, input.saleId),
            eq(sales.tenantId, ctx.tenantId),
            eq(sales.status, 'draft')
          )
        )
        .run();
      if (cancelled.changes !== 1) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'SALE_DRAFT_REQUIRED',
          message: 'The draft changed while it was being discarded',
          details: { operation: 'discard', actualStatus: 'stale_snapshot' },
        });
      }

      closeRestaurantCheckForSale(
        tx as unknown as typeof ctx.db,
        {
          tenantId: ctx.tenantId,
          siteId: draftSite.restaurant?.siteId ?? authoritativeSaleSiteId ?? ctx.siteId,
          actorId: ctx.user.id,
          now,
        },
        input.saleId,
        'cancelled'
      );

      auditLogId = writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'sale.discard',
        resourceType: 'sale',
        resourceId: input.saleId,
        before: {
          saleNumber: current.saleNumber,
          total: current.total,
          status: current.status,
          suspendedAt: current.suspendedAt,
          suspendedBy: current.suspendedBy,
          resumedBy: current.resumedBy,
          resumedDeviceId: current.resumedDeviceId,
        },
        after: {
          status: 'cancelled',
          suspendedAt: null,
          suspendedBy: null,
          resumedBy: null,
          resumedDeviceId: null,
        },
        metadata: {
          controlled,
          reason,
          precheckPrinted: evidence.precheckPrinted,
          reversedItems: restorable.length,
          writtenOffItems: prepared.length,
          ...(controlled
            ? {
                kitchen: saleLineItems.map(item => ({
                  saleItemId: item.id,
                  productName: item.frozenName ?? item.catalogName,
                  quantity: item.quantity,
                  prepared: isPrepared(item),
                })),
                approverId: approval.claim?.approverId ?? null,
                approvalRequestId: approval.claim?.requestId ?? null,
                lossPreventionCashSessionId: approval.policy?.evaluation.cashSessionId ?? null,
              }
            : {}),
        },
      });

      const syncContext = {
        db: tx as unknown as typeof ctx.db,
        tenantId: ctx.tenantId,
        envelope: ctx.envelope ?? null,
        deviceId: ctx.deviceId ?? null,
      };
      syncOutboxIds = [
        enqueueSyncInTransaction(syncContext, {
          entityType: 'sales',
          entityId: input.saleId,
          operation: 'update',
          data: {
            id: input.saleId,
            status: 'cancelled',
            discarded: true,
            syncVersion: (current.syncVersion ?? 0) + 1,
          },
        }).id,
        ...enqueueInventoryLotUpdatesForSaleInTransaction(
          syncContext,
          restoredLotIds,
          input.saleId
        ),
      ];
      reconcileKitchenSaleInTransaction(
        tx as unknown as typeof ctx.db,
        { tenantId: ctx.tenantId, siteId: authoritativeSaleSiteId ?? '', actorId: ctx.user.id },
        input.saleId,
        'discard'
      );
      cancelExternalSale(tx as unknown as typeof ctx.db, ctx, input.saleId);
      if (approval.policy) {
        recordDiscardTrigger(ctx, input, tx, approval.policy);
      }
      ctx.completeInTransaction?.(tx as unknown as typeof ctx.db, {
        id: input.saleId,
        status: 'cancelled',
      });
    },
    { behavior: 'immediate' }
  );
  const { claim } = approval;
  // Committed: the trigger is already stored with the discard.
  approval.policy = null;
  if (claim) {
    await enqueueConsumedManagerApprovalBestEffort(ctx, claim);
  }
  if (journalEventId) {
    const effects: JournalEffectInput[] = [];
    effects.push({
      kind: 'sale_row',
      resourceType: 'sales',
      resourceId: input.saleId,
      effectData: {
        saleNumber: discardedSaleNumber,
        status: 'cancelled',
        discarded: true,
      },
    });
    for (const movementId of inventoryMovementIds) {
      effects.push({
        kind: 'inventory_movement',
        resourceType: 'inventory_movements',
        resourceId: movementId,
      });
    }
    if (auditLogId) {
      effects.push({
        kind: 'audit_log',
        resourceType: 'audit_logs',
        resourceId: auditLogId,
        effectData: { action: 'sale.discard' },
      });
    }
    for (const outboxId of syncOutboxIds) {
      effects.push({
        kind: 'outbox_enqueue:sync',
        resourceType: 'sync_outbox',
        resourceId: outboxId,
      });
    }
    await emitCompleteSaleEffects(ctx.db, log, journalEventId, effects);
  }

  void tickDefaultHardwareWorker(ctx.tenantId).catch(() => {});

  return {
    id: input.saleId,
    status: 'cancelled',
    journalEventId,
  };
}
