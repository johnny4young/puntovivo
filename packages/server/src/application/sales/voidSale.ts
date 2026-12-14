import { cancelExternalSale } from '../external-orders/sale-binding.js';
/**
 * `voidSale` use-case service.
 *
 * Voids a completed sale (direct for admins; manager/cashier with an exact
 * admin grant): validates state, restores stock to the site that originally
 * sold it, flips `status` to `voided`, records a `refund` cash movement when
 * cash was collected (against the original session while open, or the actor's
 * active open session at the sale's site once closed), writes a `sale.void`
 * audit row, and post-commit emits a DIAN credit note (NC).
 *
 * @module application/sales/voidSale
 */

import { reconcileKitchenSaleInTransaction } from '../kds/sale-lifecycle.js';
import { tickDefaultHardwareWorker } from '../../services/peripherals/hardware-worker.js';
import { and, eq, inArray, isNull } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  cashSessions,
  customerLedgerEntries,
  inventoryLots,
  loyaltyAccounts,
  loyaltyMovements,
  operationEvents,
  saleItemLots,
  saleItems,
  salePayments,
  sales,
  storeCreditAccounts,
  storeCreditMovements,
} from '../../db/schema.js';
import { getProductStockTotals } from '../../services/inventory-balances.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { floorPayable, roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import {
  assertCashSessionStillOpen,
  getPersistedSaleCashContribution,
  insertCashMovement,
  resolveRefundCashSession,
} from '../../services/cash-session.js';
import {
  insertFiscalIntentInTransaction,
  prepareSaleFiscalIntent,
} from '../../services/fiscal/orchestrator.js';
import { resolveFiscalDocumentSnapshot } from '../../services/fiscal/orchestrator/snapshots.js';
import { createModuleLogger } from '../../logging/logger.js';
import { buildVoidedSaleNotes, getPersistedCashContribution } from './policies.js';
import { reverseSaleItemsStock } from './inventory-policy.js';
import { recordControlledStockMovementsInFneLedger } from '../pharmacy/fne.js';
import { reverseBundleComponentsInTransaction } from '../../services/product-bundles.js';
import { reverseModifierBomInTransaction } from '../../services/restaurant/modifier-bom.js';
import { broadcastSaleRetracted, materializeCommittedFiscalIntent } from './fiscalPostHook.js';
import { restorePointsForVoid, revertPointsForSale } from '../../services/loyalty.js';
import { readCustomerBalance } from '../../services/credit-limit.js';
import { issueStoreCreditForVoid, restoreStoreCreditForVoid } from '../../services/store-credit.js';
import { enqueueSyncInTransaction } from '../../services/sync/enqueue.js';
import {
  enqueueInventoryLotUpdatesForSaleInTransaction,
  restoreLotsForSale,
} from '../../services/inventory-lots/index.js';
import { getOriginalSaleDocumentCufe } from './fiscal-policy.js';
import { transitionSaleSerials } from '../../services/product-serials.js';
import { emitCompleteSaleEffects, type JournalEffectInput } from './journal-effects.js';
import type { CompleteSaleContext, CompleteSaleResult } from './types.js';
import {
  consumeManagerApprovalGrant,
  enqueueConsumedManagerApprovalBestEffort,
  releaseManagerApprovalClaim,
} from '../../services/manager-approvals.js';
import {
  claimShiftLossPreventionApproval,
  evaluateShiftLossPrevention,
  recordShiftLossPreventionTrigger,
} from '../../services/loss-prevention/index.js';
import {
  assertTenantBusinessClockCurrent,
  resolveTenantBusinessClock,
} from '../../services/pharmacy/business-clock.js';
import { createSaleResourceCommandResultRef } from '../../services/idempotency/commandResultRef.js';

const fallbackLog = createModuleLogger('application/sales/voidSale');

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

export interface VoidSaleInput {
  id: string;
  // explicit `| undefined` on Zod-optional field.
  reason?: string | null | undefined;
  correctionConceptCode?: '2' | undefined;
  approvalRequestId?: string | undefined;
}

export type VoidedSaleRecord = typeof sales.$inferSelect;

export async function voidSale(
  ctx: CompleteSaleContext,
  input: VoidSaleInput
): Promise<CompleteSaleResult<VoidedSaleRecord>> {
  const log = ctx.log ?? fallbackLog;
  const businessClock = await resolveTenantBusinessClock(ctx.db, ctx.tenantId);

  const existing = await ctx.db
    .select()
    .from(sales)
    .where(and(eq(sales.id, input.id), eq(sales.tenantId, ctx.tenantId)))
    .get();

  if (!existing) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'SALE_NOT_FOUND',
      message: 'Sale not found',
    });
  }

  if (existing.status === 'voided') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_VOID_ALREADY_VOIDED',
      message: 'Sale is already voided',
    });
  }

  if (existing.returnState !== null) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_VOID_REFUNDED_FORBIDDEN',
      message: 'Refunded sales cannot be voided',
    });
  }

  if (existing.status !== 'completed') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_VOID_NOT_COMPLETED',
      message: 'Only completed sales can be voided',
    });
  }

  const saleLineItemRows = await ctx.db
    .select({
      id: saleItems.id,
      productId: saleItems.productId,
      quantity: saleItems.quantity,
      unitEquivalence: saleItems.unitEquivalence,
      // read the sale-time snapshot, never the live product flag:
      // the reversal must credit exactly what the sale debited even if
      // the product was converted between service and physical since.
      // Null for rows written before services shipped, which were
      // always stock-tracked.
      tracksStock: saleItems.tracksStockSnapshot,
      inventoryCostCents: saleItems.inventoryCostCents,
      cogsCostCents: saleItems.cogsCostCents,
    })
    .from(saleItems)
    .where(eq(saleItems.saleId, input.id))
    .all();
  const saleLineItems = saleLineItemRows.map(row => ({
    ...row,
    tracksStock: row.tracksStock ?? true,
  }));

  if (saleLineItems.length === 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_WITHOUT_ITEMS',
      message: 'Cannot void a sale without line items',
    });
  }

  const productIds = [...new Set(saleLineItems.map(item => item.productId))];
  const productStockState = getProductStockTotals(ctx.db, ctx.tenantId, productIds);

  const voidTargetSession = existing.cashSessionId
    ? await ctx.db
        .select({
          id: cashSessions.id,
          status: cashSessions.status,
          siteId: cashSessions.siteId,
        })
        .from(cashSessions)
        .where(
          and(eq(cashSessions.id, existing.cashSessionId), eq(cashSessions.tenantId, ctx.tenantId))
        )
        .get()
    : null;
  const refundCashAmount = await getPersistedSaleCashContribution(ctx.db, {
    tenantId: ctx.tenantId,
    saleId: input.id,
    fallbackAmount: getPersistedCashContribution(existing),
  });
  // credit the site that originally sold the stock.
  // The reversal happens regardless of whether the cash session is still
  // open — voided stock always goes back on the shelf.
  const originalSaleSiteId = voidTargetSession?.siteId ?? null;
  if (
    roundMoney(refundCashAmount) > 0 &&
    (!voidTargetSession || voidTargetSession.status !== 'open') &&
    originalSaleSiteId &&
    ctx.siteId &&
    originalSaleSiteId !== ctx.siteId
  ) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'SALE_VOID_SITE_MISMATCH',
      message: 'Cash voids for closed shifts must be processed at the original sale site',
    });
  }
  const refundCashSession = await resolveRefundCashSession({
    db: ctx.db,
    tenantId: ctx.tenantId,
    siteId: ctx.siteId || null,
    userId: ctx.user.id,
    originalSession: voidTargetSession ?? null,
    cashAmount: refundCashAmount,
  });
  const fiscalSnapshot = originalSaleSiteId
    ? await resolveFiscalDocumentSnapshot(ctx.db, {
        tenantId: ctx.tenantId,
        source: 'void',
        sourceId: input.id,
        saleId: input.id,
        sale: {
          subtotal: existing.subtotal,
          taxAmount: existing.taxAmount,
          discountAmount: existing.discountAmount,
          tipAmount: existing.tipAmount,
          serviceChargeAmount: existing.serviceChargeAmount,
          // The void document mirrors the 2-decimal gross the sale was invoiced at.
          total: roundMoney(existing.total - existing.roundingAdjustment),
        },
      })
    : null;
  const cleanReason = input.reason?.trim() || undefined;
  const preparedFiscalIntent =
    originalSaleSiteId && fiscalSnapshot
      ? await prepareSaleFiscalIntent({
          db: ctx.db,
          tenantId: ctx.tenantId,
          userId: ctx.user.id,
          saleId: input.id,
          siteId: originalSaleSiteId,
          customerId: existing.customerId,
          paymentMethod: existing.paymentMethod,
          amounts: fiscalSnapshot.amounts,
          lines: fiscalSnapshot.lines,
          completedAt: businessClock.nowIso,
          log,
          source: 'void',
          sourceId: input.id,
          kind: 'NC',
          originalCufe: await getOriginalSaleDocumentCufe(ctx.db, ctx.tenantId, input.id),
          correctionConceptCode: '2',
          correctionDescription: cleanReason,
          reasonCode: cleanReason,
        })
      : null;

  const nextSyncVersion = (existing.syncVersion ?? 0) + 1;
  const expectedSyncVersion =
    existing.syncVersion === null
      ? isNull(sales.syncVersion)
      : eq(sales.syncVersion, existing.syncVersion);
  const now = businessClock.nowIso;

  let inventoryMovementIds: string[] = [];
  let cashMovementId: string | null = null;
  let auditLogId: string | null = null;
  let restoredLotIds: string[] = [];
  let fiscalIntentId: string | null = null;
  const customerLedgerEntryIds: string[] = [];
  let storeCreditMovementIds: string[] = [];
  const syncOutboxIds: string[] = [];

  const lossPreventionEvaluation = evaluateShiftLossPrevention({
    db: ctx.db,
    tenantId: ctx.tenantId,
    siteId: ctx.siteId,
    actorId: ctx.user.id,
    role: ctx.user.role,
    action: 'sale_void',
    amount: existing.total,
  });
  recordShiftLossPreventionTrigger({
    db: ctx.db,
    tenantId: ctx.tenantId,
    actorId: ctx.user.id,
    siteId: ctx.siteId,
    resourceType: 'sale',
    resourceId: input.id,
    evaluation: lossPreventionEvaluation,
    approvalRequestId: input.approvalRequestId,
    operationId: ctx.envelope?.operationId,
  });
  const approvalClaim = claimShiftLossPreventionApproval({
    db: ctx.db,
    tenantId: ctx.tenantId,
    siteId: ctx.siteId,
    requesterId: ctx.user.id,
    requesterRole: ctx.user.role,
    action: 'sale_void',
    resourceType: 'sale',
    resourceId: input.id,
    requestId: input.approvalRequestId,
    evaluation: lossPreventionEvaluation,
  });

  try {
    ctx.db.transaction(
      tx => {
        assertTenantBusinessClockCurrent(tx, ctx.tenantId, businessClock);
        if (roundMoney(refundCashAmount) > 0) {
          if (!refundCashSession) {
            throwServerError({
              trpcCode: 'BAD_REQUEST',
              errorCode: 'CASH_SESSION_REQUIRED',
              message: 'An open cash session is required for a cash refund',
            });
          }
          assertCashSessionStillOpen(tx, ctx.tenantId, refundCashSession.id);
          const targetDrawer = tx
            .select({ expectedBalance: cashSessions.expectedBalance })
            .from(cashSessions)
            .where(
              and(
                eq(cashSessions.id, refundCashSession.id),
                eq(cashSessions.tenantId, ctx.tenantId)
              )
            )
            .get();
          if (
            targetDrawer &&
            roundMoney(targetDrawer.expectedBalance - roundMoney(refundCashAmount)) < 0
          ) {
            throwServerError({
              trpcCode: 'BAD_REQUEST',
              errorCode: 'CASH_SESSION_INSUFFICIENT_BALANCE',
              message: 'Active cash session does not have enough cash balance for this refund',
            });
          }
        }
        const voided = tx
          .update(sales)
          .set({
            status: 'voided',
            notes: buildVoidedSaleNotes(existing.notes, input.reason),
            updatedAt: now,
            syncStatus: 'pending',
            syncVersion: nextSyncVersion,
          })
          .where(
            and(
              eq(sales.id, input.id),
              eq(sales.tenantId, ctx.tenantId),
              eq(sales.status, 'completed'),
              // Return state moved to its own column; a NULL here means the
              // ticket was never returned. `ne` on a nullable column would
              // match no rows at all.
              isNull(sales.returnState),
              expectedSyncVersion,
              eq(sales.updatedAt, existing.updatedAt)
            )
          )
          .run();
        if (voided.changes !== 1) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'SALE_VOID_NOT_COMPLETED',
            message: 'The sale changed while it was being voided',
          });
        }

        inventoryMovementIds = reverseSaleItemsStock({
          tx,
          tenantId: ctx.tenantId,
          siteId: originalSaleSiteId,
          userId: ctx.user.id,
          saleId: input.id,
          saleNumber: existing.saleNumber,
          reversalKind: 'void',
          items: saleLineItems,
          productStockState,
          now,
        });
        inventoryMovementIds.push(
          ...reverseBundleComponentsInTransaction({
            tx,
            tenantId: ctx.tenantId,
            siteId: originalSaleSiteId,
            saleId: input.id,
            saleNumber: existing.saleNumber,
            reversalKind: 'void',
            userId: ctx.user.id,
            now,
            itemFractions: saleLineItems.map(item => ({ saleItemId: item.id, fraction: 1 })),
            productStockState,
          }),
          ...reverseModifierBomInTransaction({
            tx,
            tenantId: ctx.tenantId,
            siteId: originalSaleSiteId,
            saleId: input.id,
            saleNumber: existing.saleNumber,
            reversalKind: 'void',
            userId: ctx.user.id,
            now,
            itemFractions: saleLineItems.map(item => ({ saleItemId: item.id, fraction: 1 })),
            productStockState,
          })
        );

        // Auditoría 2026-07 — restore consumed lots on void.
        restoredLotIds = restoreLotsForSale(tx, {
          tenantId: ctx.tenantId,
          saleId: input.id,
          now,
          businessDate: businessClock.businessDate,
          // A void reverses stock but not history: recalls must still identify
          // the exact lot that left custody on the completed sale.
          preserveProvenance: true,
        }).lotIds;

        const voidedLotRows = tx
          .select({
            productId: saleItems.productId,
            lotId: saleItemLots.lotId,
            lotNumber: inventoryLots.lotNumber,
            quantity: saleItemLots.quantity,
            siteId: inventoryLots.siteId,
          })
          .from(saleItemLots)
          .innerJoin(saleItems, eq(saleItemLots.saleItemId, saleItems.id))
          .innerJoin(
            inventoryLots,
            and(eq(inventoryLots.id, saleItemLots.lotId), eq(inventoryLots.tenantId, ctx.tenantId))
          )
          .where(and(eq(saleItemLots.tenantId, ctx.tenantId), eq(saleItems.saleId, input.id)))
          .all();
        const voidedByProduct = new Map<string, typeof voidedLotRows>();
        for (const row of voidedLotRows) {
          const key = `${row.siteId}:${row.productId}`;
          voidedByProduct.set(key, [...(voidedByProduct.get(key) ?? []), row]);
        }
        for (const rows of voidedByProduct.values()) {
          recordControlledStockMovementsInFneLedger(
            tx,
            {
              tenantId: ctx.tenantId,
              siteId: rows[0]!.siteId,
              productId: rows[0]!.productId,
              businessDate: businessClock.businessDate,
              actorId: ctx.user.id,
              occurredAt: now,
            },
            rows.map(row => ({
              lotId: row.lotId,
              lotNumber: row.lotNumber,
              movementType: 'return' as const,
              quantityDelta: row.quantity,
              saleId: input.id,
              notes: input.reason ?? `Void sale ${existing.saleNumber}`,
            }))
          );
        }
        transitionSaleSerials(tx as unknown as typeof ctx.db, {
          tenantId: ctx.tenantId,
          saleItemIds: saleLineItems.map(item => item.id),
          from: 'sold',
          to: 'in_stock',
          clearSaleItem: true,
          now,
          syncContext: { ...ctx, db: tx as unknown as typeof ctx.db },
        });

        const internalPayments = tx
          .select({ id: salePayments.id, method: salePayments.method })
          .from(salePayments)
          .where(and(eq(salePayments.tenantId, ctx.tenantId), eq(salePayments.saleId, input.id)))
          .all();
        for (const payment of internalPayments) {
          if (payment.method === 'loyalty') {
            restorePointsForVoid(tx, {
              tenantId: ctx.tenantId,
              saleId: input.id,
              salePaymentId: payment.id,
              createdBy: ctx.user.id,
              nowIso: now,
            });
          } else if (payment.method === 'store_credit') {
            restoreStoreCreditForVoid(tx, {
              tenantId: ctx.tenantId,
              saleId: input.id,
              salePaymentId: payment.id,
              createdBy: ctx.user.id,
              now,
            });
          }
        }
        revertPointsForSale(tx, { tenantId: ctx.tenantId, saleId: input.id, nowIso: now });

        // Reverse credit-sale receivables so voiding never leaves phantom debt.
        const creditLedgerRows = tx
          .select({
            customerId: customerLedgerEntries.customerId,
            amount: customerLedgerEntries.amount,
          })
          .from(customerLedgerEntries)
          .where(
            and(
              eq(customerLedgerEntries.tenantId, ctx.tenantId),
              eq(customerLedgerEntries.referenceSaleId, input.id),
              eq(customerLedgerEntries.kind, 'sale')
            )
          )
          .all();
        const creditByCustomer = new Map<string, number>();
        for (const row of creditLedgerRows) {
          if (row.amount > 0) {
            creditByCustomer.set(
              row.customerId,
              roundMoney((creditByCustomer.get(row.customerId) ?? 0) + row.amount)
            );
          }
        }
        const createdStoreCreditAccountIds = new Set<string>();
        for (const [customerId, creditAmount] of creditByCustomer) {
          if (creditAmount <= 0) continue;
          // Cap receivable cancellation at the account's remaining debt (account-level
          // by policy, not per sale); already-paid portions become store credit rather
          // than negative debt or unauthorized drawer cash.
          const currentOwed = floorPayable(
            Math.max(0, readCustomerBalance(tx, ctx.tenantId, customerId)),
            existing.currencyCode
          );
          const receivableReversal = roundMoney(Math.min(creditAmount, currentOwed));
          const paidCreditExcess = roundMoney(creditAmount - receivableReversal);
          if (receivableReversal > 0) {
            const ledgerEntryId = nanoid();
            tx.insert(customerLedgerEntries)
              .values({
                id: ledgerEntryId,
                tenantId: ctx.tenantId,
                customerId,
                kind: 'adjustment',
                amount: -receivableReversal,
                referenceSaleId: input.id,
                note: `Voided sale ${existing.saleNumber}`,
                createdBy: ctx.user.id,
                createdAt: now,
              })
              .run();
            customerLedgerEntryIds.push(ledgerEntryId);
          }
          if (paidCreditExcess > 0) {
            const issued = issueStoreCreditForVoid(tx, {
              tenantId: ctx.tenantId,
              customerId,
              saleId: input.id,
              amount: paidCreditExcess,
              currencyCode: existing.currencyCode,
              createdBy: ctx.user.id,
              note: input.reason ?? `Voided sale ${existing.saleNumber}`,
              now,
            });
            if (issued.accountCreated) {
              createdStoreCreditAccountIds.add(issued.accountId);
            }
          }
        }

        const syncCtx = {
          db: tx as unknown as typeof ctx.db,
          tenantId: ctx.tenantId,
          envelope: ctx.envelope ?? null,
          deviceId: ctx.deviceId ?? null,
        };
        syncOutboxIds.push(
          enqueueSyncInTransaction(syncCtx, {
            entityType: 'sales',
            entityId: input.id,
            operation: 'update',
            data: { id: input.id, status: 'voided', reason: input.reason ?? null },
          }).id
        );
        syncOutboxIds.push(
          ...enqueueInventoryLotUpdatesForSaleInTransaction(syncCtx, restoredLotIds, input.id)
        );
        const loyaltyRows = tx
          .select()
          .from(loyaltyMovements)
          .where(
            and(
              eq(loyaltyMovements.tenantId, ctx.tenantId),
              eq(loyaltyMovements.saleId, input.id),
              inArray(loyaltyMovements.kind, ['revert', 'restore'])
            )
          )
          .all();
        const loyaltyAccountIds = [...new Set(loyaltyRows.map(row => row.accountId))];
        if (loyaltyAccountIds.length > 0) {
          const rows = tx
            .select()
            .from(loyaltyAccounts)
            .where(
              and(
                eq(loyaltyAccounts.tenantId, ctx.tenantId),
                inArray(loyaltyAccounts.id, loyaltyAccountIds)
              )
            )
            .all();
          for (const row of rows) {
            syncOutboxIds.push(
              enqueueSyncInTransaction(syncCtx, {
                entityType: 'loyalty_accounts',
                entityId: row.id,
                operation: 'update',
                data: row,
              }).id
            );
          }
          for (const row of loyaltyRows) {
            syncOutboxIds.push(
              enqueueSyncInTransaction(syncCtx, {
                entityType: 'loyalty_movements',
                entityId: row.id,
                operation: 'create',
                data: row,
              }).id
            );
          }
        }
        const creditRows = tx
          .select()
          .from(storeCreditMovements)
          .where(
            and(
              eq(storeCreditMovements.tenantId, ctx.tenantId),
              eq(storeCreditMovements.saleId, input.id),
              isNull(storeCreditMovements.saleReturnId),
              inArray(storeCreditMovements.kind, ['revert', 'issue'])
            )
          )
          .all();
        storeCreditMovementIds = creditRows.map(row => row.id);
        const creditAccountIds = [...new Set(creditRows.map(row => row.accountId))];
        if (creditAccountIds.length > 0) {
          const rows = tx
            .select()
            .from(storeCreditAccounts)
            .where(
              and(
                eq(storeCreditAccounts.tenantId, ctx.tenantId),
                inArray(storeCreditAccounts.id, creditAccountIds)
              )
            )
            .all();
          for (const row of rows) {
            syncOutboxIds.push(
              enqueueSyncInTransaction(syncCtx, {
                entityType: 'store_credit_accounts',
                entityId: row.id,
                operation: createdStoreCreditAccountIds.has(row.id) ? 'create' : 'update',
                data: row,
              }).id
            );
          }
          for (const row of creditRows) {
            syncOutboxIds.push(
              enqueueSyncInTransaction(syncCtx, {
                entityType: 'store_credit_movements',
                entityId: row.id,
                operation: 'create',
                data: row,
              }).id
            );
          }
        }

        if (refundCashSession && roundMoney(refundCashAmount) > 0) {
          cashMovementId = insertCashMovement({
            tx,
            tenantId: ctx.tenantId,
            sessionId: refundCashSession.id,
            type: 'refund',
            amount: refundCashAmount,
            referenceId: input.id,
            note: `Voided sale ${existing.saleNumber}`,
            createdBy: ctx.user.id,
            createdAt: now,
          });
        }

        // record the sensitive action in the same
        // transaction as the void so an audit row exists iff the void
        // landed.
        auditLogId = writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user.id,
          action: 'sale.void',
          resourceType: 'sale',
          resourceId: input.id,
          before: {
            status: existing.status,
            paymentStatus: existing.paymentStatus,
            total: existing.total,
            saleNumber: existing.saleNumber,
          },
          after: {
            status: 'voided',
          },
          metadata: {
            ...(input.reason ? { reason: input.reason } : {}),
            lossPreventionCashSessionId: lossPreventionEvaluation.cashSessionId,
            ...(refundCashSession ? { reversedCashSessionId: refundCashSession.id } : {}),
            ...(approvalClaim
              ? { approvalRequestId: approvalClaim.requestId, approvedBy: approvalClaim.approverId }
              : {}),
          },
        });
        if (approvalClaim) {
          consumeManagerApprovalGrant({
            tx,
            tenantId: ctx.tenantId,
            requesterId: ctx.user.id,
            claim: approvalClaim,
            consumedResourceType: 'sale',
            consumedResourceId: input.id,
            metadata: { saleNumber: existing.saleNumber },
          });
        }
        fiscalIntentId = insertFiscalIntentInTransaction(
          tx as unknown as typeof ctx.db,
          preparedFiscalIntent
        );
        reconcileKitchenSaleInTransaction(
          tx as unknown as typeof ctx.db,
          { tenantId: ctx.tenantId, siteId: originalSaleSiteId ?? '', actorId: ctx.user.id },
          input.id,
          'void'
        );
        cancelExternalSale(tx as unknown as typeof ctx.db, ctx, input.id);
        ctx.completeInTransaction?.(
          tx as unknown as typeof ctx.db,
          createSaleResourceCommandResultRef(input.id)
        );
      },
      { behavior: 'immediate' }
    );
  } catch (error) {
    if (approvalClaim) releaseManagerApprovalClaim(ctx.db, ctx.tenantId, approvalClaim);
    throw error;
  }

  if (approvalClaim) {
    await enqueueConsumedManagerApprovalBestEffort(ctx, approvalClaim);
  }

  // The void transaction already owns the durable obligation. This hook only
  // accelerates local materialization/provider delivery; restart recovery does
  // not depend on reaching it.
  const fiscalResult = fiscalIntentId
    ? await materializeCommittedFiscalIntent({
        db: ctx.db,
        tenantId: ctx.tenantId,
        intentId: fiscalIntentId,
        log,
      })
    : null;
  const fiscalEmitId = fiscalResult?.id ?? null;

  const updated = await ctx.db
    .select()
    .from(sales)
    .where(and(eq(sales.id, input.id), eq(sales.tenantId, ctx.tenantId)))
    .get();

  const journalEventId = await lookupJournalEventId(
    ctx.db,
    ctx.tenantId,
    ctx.envelope?.operationId
  );
  if (journalEventId) {
    const effects: JournalEffectInput[] = [];
    effects.push({
      kind: 'sale_row',
      resourceType: 'sales',
      resourceId: input.id,
      effectData: {
        saleNumber: existing.saleNumber,
        status: 'voided',
        reversedCashSessionId: refundCashSession?.id ?? null,
      },
    });
    for (const movementId of inventoryMovementIds) {
      effects.push({
        kind: 'inventory_movement',
        resourceType: 'inventory_movements',
        resourceId: movementId,
      });
    }
    if (cashMovementId) {
      effects.push({
        kind: 'cash_movement',
        resourceType: 'cash_movements',
        resourceId: cashMovementId,
        effectData: {
          sessionId: refundCashSession?.id ?? null,
          amount: refundCashAmount,
        },
      });
    }
    for (const ledgerEntryId of customerLedgerEntryIds) {
      effects.push({
        kind: 'customer_ledger_entry',
        resourceType: 'customer_ledger_entries',
        resourceId: ledgerEntryId,
      });
    }
    for (const resourceId of storeCreditMovementIds) {
      effects.push({
        kind: 'store_credit_movement',
        resourceType: 'store_credit_movements',
        resourceId,
      });
    }
    if (auditLogId) {
      effects.push({
        kind: 'audit_log',
        resourceType: 'audit_logs',
        resourceId: auditLogId,
        effectData: { action: 'sale.void' },
      });
    }
    if (fiscalEmitId) {
      effects.push({
        kind: 'fiscal_emit',
        resourceType: 'fiscal_documents',
        resourceId: fiscalEmitId,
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

  // Retract the sale from the companion ticker; post-commit and
  // best-effort like every other hook here.
  broadcastSaleRetracted(ctx, { id: input.id, saleNumber: updated?.saleNumber ?? '' }, 'voided');
  void tickDefaultHardwareWorker(ctx.tenantId).catch(() => {});

  return {
    sale: updated as VoidedSaleRecord,
    change: 0,
    journalEventId,
  };
}
