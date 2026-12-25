import { and, desc, eq, gt, inArray, isNull, lte, ne, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import {
  managerApprovalActionEnum,
  requiredApprovalRole,
} from '@puntovivo/shared/manager-approval';
import type { UserRole } from '@puntovivo/shared/roles';
import {
  checkoutApprovalActionEnum,
  type CheckoutApprovalContext,
} from '@puntovivo/shared/checkout-approval';
import {
  customers,
  managerApprovalRequests,
  sales,
  sites,
  users,
  type ManagerApprovalAction,
  type ManagerApprovalDecisionContext,
  type ManagerApprovalRequest,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { resolveTenantCurrency } from '../../lib/currency.js';
import {
  checkStaffPin,
  registerStaffPinFailure,
  registerStaffPinSuccess,
} from '../../security/loginRateLimit.js';
import { getDummyStaffPinHash, verifyStaffPin } from '../../security/staffPins.js';
import {
  canRoleApproveAction,
  effectiveManagerApprovalStatus,
  MANAGER_APPROVAL_GRANT_TTL_MS,
  MANAGER_APPROVAL_REQUEST_TTL_MS,
  checkoutApprovalResourceId,
  managerApprovalCount,
  publicManagerApprovalRequest,
  requiredApproverLabel,
} from '../../services/manager-approvals.js';
import { requiredLossPreventionApprovalCount } from '../../services/loss-prevention/settings.js';
import { buildCheckoutApprovalDecisionContext } from '../../services/manager-approval-context.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { assertCanViewSaleDraft } from '../../application/sales/draft-ownership.js';
import { resolveDraftSiteEvidence } from '../../application/sales/draft-site.js';
import { roundMoney } from '../../lib/money.js';
import { enqueueSync } from '../../services/sync/enqueue.js';
import { router } from '../init.js';
import { asCriticalCommandContext } from '../middleware/commandEnvelope.js';
import { tryBroadcastCompanionInvalidation } from '../../services/companion/invalidation.js';
import { dispatchOwnerPush } from '../../services/push/notify.js';
import { criticalCommandCashierManagerOrAdminProcedure } from '../middleware/criticalCommand.js';
import { cashierManagerOrAdminProcedure, managerOrAdminProcedure } from '../middleware/roles.js';
import { ensureTenantSite } from '../middleware/tenantSite.js';
import {
  availableManagerApproversInput,
  cancelManagerApprovalInput,
  decideManagerApprovalWithPinInput,
  listManagerApprovalQueueInput,
  listOwnManagerApprovalsInput,
  requestManagerApprovalInput,
} from '../schemas/managerApprovals.js';

const MANAGER_ACTIONS: readonly ManagerApprovalAction[] = managerApprovalActionEnum.filter(
  action => requiredApprovalRole(action) === 'manager'
);

function resolveCheckoutApprovalCurrency(
  db: Parameters<typeof resolveTenantCurrency>[0],
  tenantId: string,
  context: CheckoutApprovalContext
): string {
  if (context.mode === 'fresh') {
    return resolveTenantCurrency(db, tenantId);
  }
  if (!context.saleId) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'MANAGER_APPROVAL_MISMATCH',
      message: 'A resumed checkout approval requires a draft sale ID',
    });
  }

  const draft = db
    .select({ currencyCode: sales.currencyCode })
    .from(sales)
    .where(and(eq(sales.id, context.saleId), eq(sales.tenantId, tenantId)))
    .get();
  if (!draft) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'MANAGER_APPROVAL_MISMATCH',
      message: 'The checkout draft does not exist for this tenant',
    });
  }
  return draft.currencyCode;
}

// Only the approver queue reads the decision context; requester polls stay small.
function presentRequest(request: ManagerApprovalRequest, now: string) {
  const { decisionContext, ...publicRequest } = publicManagerApprovalRequest(request);
  void decisionContext;
  return {
    ...publicRequest,
    status: effectiveManagerApprovalStatus(request, now),
    requiredApproverRole: requiredApproverLabel(request.action),
    approvalsCollected: managerApprovalCount(request),
  };
}

function withCustomerName(
  context: ManagerApprovalDecisionContext | null,
  names: ReadonlyMap<string, string>
) {
  if (!context) return null;
  const name = context.customer ? names.get(context.customer.id) : undefined;
  return {
    ...context,
    customer: context.customer && name !== undefined ? { ...context.customer, name } : null,
  };
}

function throwDraftNotDiscardable(): never {
  throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'MANAGER_APPROVAL_MISMATCH',
    message: 'The target draft is not eligible for this approval',
  });
}

function throwApprovalNotFound(): never {
  throwServerError({
    trpcCode: 'NOT_FOUND',
    errorCode: 'MANAGER_APPROVAL_NOT_FOUND',
    message: 'Manager approval request not found',
  });
}

function throwApprovalNotPending(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'MANAGER_APPROVAL_NOT_PENDING',
    message: 'Manager approval request is no longer pending',
  });
}

function throwApprovalExpired(): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'MANAGER_APPROVAL_EXPIRED',
    message: 'Manager approval request has expired',
  });
}

function throwApprovalPinInvalid(): never {
  throwServerError({
    trpcCode: 'UNAUTHORIZED',
    errorCode: 'MANAGER_APPROVAL_PIN_INVALID',
    message: 'Approver or PIN is invalid',
  });
}

function expireRequestIfNeeded(request: ManagerApprovalRequest, now: string): boolean {
  if (request.status !== 'pending' || request.expiresAt > now) return false;
  request.status = 'expired';
  request.updatedAt = now;
  return true;
}

export const managerApprovalsRouter = router({
  /** Eligible identities are listed, but credential state is only a boolean. */
  availableApprovers: cashierManagerOrAdminProcedure
    .input(availableManagerApproversInput)
    .query(async ({ ctx, input }) => {
      const request = input.requestId
        ? await ctx.db
            .select({
              requesterId: managerApprovalRequests.requesterId,
              action: managerApprovalRequests.action,
              approvalEvidence: managerApprovalRequests.approvalEvidence,
            })
            .from(managerApprovalRequests)
            .where(
              and(
                eq(managerApprovalRequests.id, input.requestId),
                eq(managerApprovalRequests.tenantId, ctx.tenantId),
                eq(managerApprovalRequests.requesterId, ctx.user!.id)
              )
            )
            .get()
        : null;
      if (input.requestId && (!request || request.action !== input.action)) {
        throwApprovalNotFound();
      }
      const previousApproverIds = new Set(
        request?.approvalEvidence.map(evidence => evidence.approverId) ?? []
      );
      const allowedRoles =
        requiredApproverLabel(input.action) === 'admin'
          ? (['admin'] as const)
          : (['admin', 'manager'] as const);
      const rows = await ctx.db
        .select({
          id: users.id,
          name: users.name,
          role: users.role,
          staffPinHash: users.staffPinHash,
        })
        .from(users)
        .where(
          and(
            eq(users.tenantId, ctx.tenantId),
            eq(users.isActive, true),
            ne(users.id, ctx.user!.id),
            inArray(users.role, allowedRoles)
          )
        )
        .orderBy(users.name)
        .all();

      return rows
        .filter(approver => !previousApproverIds.has(approver.id))
        .map(({ staffPinHash, ...approver }) => ({
          ...approver,
          hasPin: staffPinHash !== null,
        }));
    }),

  mine: cashierManagerOrAdminProcedure
    .input(listOwnManagerApprovalsInput)
    .query(async ({ ctx, input }) => {
      const now = new Date().toISOString();
      const rows = await ctx.db
        .select({ request: managerApprovalRequests, siteName: sites.name })
        .from(managerApprovalRequests)
        .innerJoin(
          sites,
          and(eq(managerApprovalRequests.siteId, sites.id), eq(sites.tenantId, ctx.tenantId))
        )
        .where(
          and(
            eq(managerApprovalRequests.tenantId, ctx.tenantId),
            eq(managerApprovalRequests.requesterId, ctx.user!.id)
          )
        )
        .orderBy(desc(managerApprovalRequests.requestedAt))
        .limit(input.limit)
        .all();

      return rows.map(row => ({
        ...presentRequest(row.request, now),
        siteName: row.siteName,
      }));
    }),

  queue: managerOrAdminProcedure
    .input(listManagerApprovalQueueInput)
    .query(async ({ ctx, input }) => {
      const now = new Date().toISOString();
      const conditions = [
        eq(managerApprovalRequests.tenantId, ctx.tenantId),
        eq(managerApprovalRequests.status, 'pending'),
        gt(managerApprovalRequests.expiresAt, now),
        ne(managerApprovalRequests.requesterId, ctx.user!.id),
        sql<boolean>`not exists (
          select 1 from json_each(${managerApprovalRequests.approvalEvidence}) as evidence
          where json_extract(evidence.value, '$.approverId') = ${ctx.user!.id}
        )`,
      ];
      if (input.siteId) {
        await ensureTenantSite(ctx.db, ctx.tenantId, input.siteId);
        conditions.push(eq(managerApprovalRequests.siteId, input.siteId));
      }
      if (ctx.user!.role === 'manager') {
        conditions.push(inArray(managerApprovalRequests.action, MANAGER_ACTIONS));
      }

      const [approver, rows] = await Promise.all([
        ctx.db
          .select({ id: users.id, staffPinHash: users.staffPinHash })
          .from(users)
          .where(and(eq(users.id, ctx.user!.id), eq(users.tenantId, ctx.tenantId)))
          .get(),
        ctx.db
          .select({
            request: managerApprovalRequests,
            requesterName: users.name,
            siteName: sites.name,
          })
          .from(managerApprovalRequests)
          .innerJoin(
            users,
            and(eq(managerApprovalRequests.requesterId, users.id), eq(users.tenantId, ctx.tenantId))
          )
          .innerJoin(
            sites,
            and(eq(managerApprovalRequests.siteId, sites.id), eq(sites.tenantId, ctx.tenantId))
          )
          .where(and(...conditions))
          .orderBy(managerApprovalRequests.requestedAt)
          .limit(input.limit)
          .all(),
      ]);

      const customerIds = [
        ...new Set(rows.flatMap(row => row.request.decisionContext?.customer?.id ?? [])),
      ];
      const customerNames = new Map(
        customerIds.length === 0
          ? []
          : ctx.db
              .select({ id: customers.id, name: customers.name })
              .from(customers)
              .where(and(eq(customers.tenantId, ctx.tenantId), inArray(customers.id, customerIds)))
              .all()
              .map(customer => [customer.id, customer.name])
      );

      return {
        approver: {
          id: ctx.user!.id,
          hasPin: approver?.staffPinHash !== null && approver !== undefined,
        },
        items: rows.map(row => ({
          ...presentRequest(row.request, now),
          decisionContext: withCustomerName(row.request.decisionContext, customerNames),
          requesterName: row.requesterName,
          siteName: row.siteName,
        })),
      };
    }),

  request: criticalCommandCashierManagerOrAdminProcedure
    .input(requestManagerApprovalInput)
    .mutation(async ({ ctx, input }) => {
      const criticalCtx = asCriticalCommandContext(ctx);
      const siteId = criticalCtx.siteId;
      if (!siteId) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'MANAGER_APPROVAL_SITE_REQUIRED',
          message: 'Manager approval requires an active site',
        });
      }
      const site = await ensureTenantSite(criticalCtx.db, criticalCtx.tenantId, siteId);
      if (!site.isActive) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'MANAGER_APPROVAL_SITE_REQUIRED',
          message: 'Manager approval requires an active site',
        });
      }

      const nowMs = Date.now();
      const now = new Date(nowMs).toISOString();
      const expiresAt = new Date(nowMs + MANAGER_APPROVAL_REQUEST_TTL_MS).toISOString();
      const checkoutContext = input.checkoutContext
        ? {
            ...input.checkoutContext,
            // Fresh currency is tenant-owned current state; resumed drafts
            // preserve the currency frozen on the sale row. Never let a stale
            // or forged renderer locale define the authoritative grant.
            currencyCode: resolveCheckoutApprovalCurrency(
              criticalCtx.db,
              criticalCtx.tenantId,
              input.checkoutContext
            ),
          }
        : undefined;
      if (
        checkoutContext &&
        !checkoutApprovalActionEnum.includes(
          input.action as (typeof checkoutApprovalActionEnum)[number]
        )
      ) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'MANAGER_APPROVAL_MISMATCH',
          message: 'This action is not valid for checkout approval',
        });
      }
      let resourceType = input.resourceType;
      let resourceId = checkoutContext
        ? checkoutApprovalResourceId(checkoutContext)
        : input.resourceId;
      let summary = checkoutContext
        ? {
            label: 'checkout',
            amount:
              input.action === 'sale_discount'
                ? checkoutContext.discountAmount
                : input.action === 'sale_after_hours' || input.action === 'sale_price_override'
                  ? checkoutContext.total
                  : checkoutContext.creditAmount,
            currencyCode: checkoutContext.currencyCode,
          }
        : input.summary;

      if (input.action === 'sale_void' || input.action === 'sale_refund') {
        const targetSale = resourceId
          ? await criticalCtx.db
              .select({
                id: sales.id,
                saleNumber: sales.saleNumber,
                total: sales.total,
                currencyCode: sales.currencyCode,
                status: sales.status,
                paymentStatus: sales.paymentStatus,
                returnState: sales.returnState,
              })
              .from(sales)
              .where(and(eq(sales.id, resourceId), eq(sales.tenantId, criticalCtx.tenantId)))
              .get()
          : null;
        if (
          !targetSale ||
          targetSale.status !== 'completed' ||
          targetSale.returnState === 'refunded' ||
          (input.action === 'sale_void' && targetSale.returnState === 'partially_refunded')
        ) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'MANAGER_APPROVAL_MISMATCH',
            message: 'The target sale is not eligible for this approval',
          });
        }
        resourceType = 'sale';
        resourceId = targetSale.id;
        summary = {
          label: targetSale.saleNumber,
          amount: targetSale.total,
          currencyCode: targetSale.currencyCode,
        };
      } else if (input.action === 'sale_discard') {
        const draft = resourceId
          ? criticalCtx.db
              .select()
              .from(sales)
              .where(and(eq(sales.id, resourceId), eq(sales.tenantId, criticalCtx.tenantId)))
              .get()
          : null;
        if (!draft || draft.status !== 'draft') throwDraftNotDiscardable();
        // The queue shows the number and total, so the requester must be able to see them.
        assertCanViewSaleDraft(
          criticalCtx.db,
          {
            tenantId: criticalCtx.tenantId,
            siteId: site.id,
            userId: criticalCtx.user.id,
            role: criticalCtx.user.role,
          },
          draft
        );
        const draftSiteId = resolveDraftSiteEvidence(criticalCtx.db, criticalCtx.tenantId, {
          saleId: draft.id,
          cashSessionId: draft.cashSessionId,
          tableId: draft.tableId,
        }).siteId;
        if (draftSiteId && draftSiteId !== site.id) throwDraftNotDiscardable();
        resourceType = 'sale';
        resourceId = draft.id;
        summary = {
          label: draft.saleNumber,
          amount: draft.total,
          currencyCode: draft.currencyCode,
        };
      } else if (input.action === 'cash_drawer_open') {
        if (resourceId !== site.id) {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'MANAGER_APPROVAL_MISMATCH',
            message: 'The drawer approval must target the active site',
          });
        }
        resourceType = 'site';
        resourceId = site.id;
        summary = { label: site.name };
      }
      const resourceIdCondition = resourceId
        ? eq(managerApprovalRequests.resourceId, resourceId)
        : isNull(managerApprovalRequests.resourceId);
      const samePendingRequest = and(
        eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
        eq(managerApprovalRequests.siteId, site.id),
        eq(managerApprovalRequests.requesterId, criticalCtx.user.id),
        eq(managerApprovalRequests.action, input.action),
        eq(managerApprovalRequests.resourceType, resourceType),
        resourceIdCondition,
        eq(managerApprovalRequests.status, 'pending'),
        gt(managerApprovalRequests.expiresAt, now)
      );
      const existing = await criticalCtx.db
        .select()
        .from(managerApprovalRequests)
        .where(samePendingRequest)
        .orderBy(desc(managerApprovalRequests.requestedAt))
        .get();
      // A draft can grow while its request waits; a grant for the old total would be useless.
      const isOutdated =
        input.action === 'sale_discard' &&
        existing !== undefined &&
        roundMoney(existing.summary.amount ?? 0) !== roundMoney(summary.amount ?? 0);
      if (existing && !isOutdated) return presentRequest(existing, now);

      const id = nanoid();
      const decisionContext = checkoutContext
        ? await buildCheckoutApprovalDecisionContext({
            db: criticalCtx.db,
            tenantId: criticalCtx.tenantId,
            requesterRole: criticalCtx.user.role,
            checkout: checkoutContext,
            nowMs,
          })
        : null;
      const requiredApprovals = requiredLossPreventionApprovalCount({
        db: criticalCtx.db,
        tenantId: criticalCtx.tenantId,
        role: criticalCtx.user.role,
        action: input.action,
        amount: summary.amount,
      });
      const row = {
        id,
        tenantId: criticalCtx.tenantId,
        siteId: site.id,
        requesterId: criticalCtx.user.id,
        action: input.action,
        status: 'pending' as const,
        reason: input.reason,
        resourceType,
        resourceId: resourceId ?? null,
        summary,
        decisionContext,
        requiredApprovals,
        approvalEvidence: [],
        requestedAt: now,
        expiresAt,
        createdAt: now,
        updatedAt: now,
      };
      const superseded = criticalCtx.db.transaction(
        tx => {
          const outdated = isOutdated
            ? tx
                .update(managerApprovalRequests)
                .set({ status: 'cancelled', updatedAt: now })
                .where(samePendingRequest)
                .returning()
                .all()
            : [];
          for (const request of outdated) {
            writeAuditLog({
              tx,
              tenantId: criticalCtx.tenantId,
              actorId: criticalCtx.user.id,
              action: 'manager_approval.cancel',
              resourceType: 'manager_approval',
              resourceId: request.id,
              before: { status: 'pending', action: request.action },
              after: { status: 'cancelled' },
              metadata: { supersededBy: id },
            });
          }
          tx.insert(managerApprovalRequests).values(row).run();
          writeAuditLog({
            tx,
            tenantId: criticalCtx.tenantId,
            actorId: criticalCtx.user.id,
            action: 'manager_approval.request',
            resourceType: 'manager_approval',
            resourceId: id,
            before: null,
            after: {
              action: input.action,
              status: 'pending',
              requesterId: criticalCtx.user.id,
              siteId: site.id,
              expiresAt,
              requiredApprovals,
            },
            metadata: {
              reason: input.reason,
              resourceType,
              resourceId: resourceId ?? null,
              summary,
              requiredApproverRole: requiredApproverLabel(input.action),
              requiredApprovals,
            },
          });
          return outdated;
        },
        { behavior: 'immediate' }
      );
      for (const request of superseded) {
        await enqueueSync(criticalCtx, {
          entityType: 'manager_approval_requests',
          entityId: request.id,
          operation: 'update',
          data: publicManagerApprovalRequest(request),
          priority: 10,
        });
      }
      await enqueueSync(criticalCtx, {
        entityType: 'manager_approval_requests',
        entityId: id,
        operation: 'create',
        data: row,
        priority: 10,
      });
      const inserted = await criticalCtx.db
        .select()
        .from(managerApprovalRequests)
        .where(
          and(
            eq(managerApprovalRequests.id, id),
            eq(managerApprovalRequests.tenantId, criticalCtx.tenantId)
          )
        )
        .get();
      if (!inserted) throwApprovalNotFound();
      dispatchOwnerPush(criticalCtx.db, {
        kind: 'approval_waiting',
        tenantId: criticalCtx.tenantId,
        actorId: criticalCtx.user.id,
        requestId: id,
      });
      tryBroadcastCompanionInvalidation({
        sse: criticalCtx.req?.server?.sse,
        tenantId: criticalCtx.tenantId,
        scope: 'operations',
        log: criticalCtx.req?.server?.log,
      });
      return presentRequest(inserted, now);
    }),

  decideWithPin: criticalCommandCashierManagerOrAdminProcedure
    .input(decideManagerApprovalWithPinInput)
    .mutation(async ({ ctx, input }) => {
      const criticalCtx = asCriticalCommandContext(ctx);
      const request = await criticalCtx.db
        .select()
        .from(managerApprovalRequests)
        .where(
          and(
            eq(managerApprovalRequests.id, input.requestId),
            eq(managerApprovalRequests.tenantId, criticalCtx.tenantId)
          )
        )
        .get();
      if (!request) throwApprovalNotFound();
      const checkedAt = new Date().toISOString();
      if (request.status !== 'pending') throwApprovalNotPending();
      if (request.expiresAt <= checkedAt) {
        criticalCtx.db
          .update(managerApprovalRequests)
          .set({ status: 'expired', updatedAt: checkedAt })
          .where(
            and(
              eq(managerApprovalRequests.id, request.id),
              eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
              eq(managerApprovalRequests.status, 'pending'),
              lte(managerApprovalRequests.expiresAt, checkedAt)
            )
          )
          .run();
        throwApprovalExpired();
      }

      const rateIdentity = {
        tenantId: criticalCtx.tenantId,
        actorUserId: criticalCtx.user.id,
        targetUserId: input.approverId,
      };
      checkStaffPin(criticalCtx.db, rateIdentity);
      const approver = await criticalCtx.db
        .select({
          id: users.id,
          name: users.name,
          role: users.role,
          staffPinHash: users.staffPinHash,
        })
        .from(users)
        .where(
          and(
            eq(users.id, input.approverId),
            eq(users.tenantId, criticalCtx.tenantId),
            eq(users.isActive, true)
          )
        )
        .get();
      const approverRole = approver?.role as UserRole | undefined;
      const actorCanPresentDecision =
        criticalCtx.user.id === request.requesterId || criticalCtx.user.id === input.approverId;
      const eligible =
        actorCanPresentDecision &&
        approverRole !== undefined &&
        approver?.id !== request.requesterId &&
        !request.approvalEvidence.some(evidence => evidence.approverId === approver?.id) &&
        canRoleApproveAction(approverRole, request.action);
      const dummyPinHash = await getDummyStaffPinHash();
      const verificationHash =
        eligible && approver?.staffPinHash ? approver.staffPinHash : dummyPinHash;
      const pinMatches = await verifyStaffPin(verificationHash, input.pin);
      if (!eligible || !approver?.staffPinHash || !pinMatches) {
        registerStaffPinFailure(criticalCtx.db, rateIdentity);
        throwApprovalPinInvalid();
      }

      const outcome = criticalCtx.db.transaction(
        tx => {
          // PIN verification suspends. Base the distinct-approver
          // update on a fresh row inside one synchronous SQLite transaction.
          // Reserve the writer before reading: a deferred WAL snapshot cannot
          // be promoted if another connection commits during this decision.
          // Both Argon2 and acquiring the writer may outlast the request TTL.
          // Freeze decision time only after both waits have completed.
          const decidedNowMs = Date.now();
          const decidedAt = new Date(decidedNowMs).toISOString();
          const current = tx
            .select()
            .from(managerApprovalRequests)
            .where(
              and(
                eq(managerApprovalRequests.id, request.id),
                eq(managerApprovalRequests.tenantId, criticalCtx.tenantId)
              )
            )
            .get();
          if (!current || current.status !== 'pending') return 'not_pending' as const;
          if (current.expiresAt <= decidedAt) {
            tx.update(managerApprovalRequests)
              .set({ status: 'expired', updatedAt: decidedAt })
              .where(
                and(
                  eq(managerApprovalRequests.id, current.id),
                  eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
                  eq(managerApprovalRequests.status, 'pending')
                )
              )
              .run();
            return 'expired' as const;
          }
          if (current.approvalEvidence.some(evidence => evidence.approverId === approver.id)) {
            return 'duplicate_approver' as const;
          }

          const approvalEvidence =
            input.decision === 'approved'
              ? [
                  ...current.approvalEvidence,
                  {
                    approverId: approver.id,
                    approverRole: approverRole as 'admin' | 'manager',
                    approvedAt: decidedAt,
                  },
                ]
              : current.approvalEvidence;
          const approvalsCollected = approvalEvidence.length;
          const approvalComplete =
            input.decision === 'approved' && approvalsCollected >= current.requiredApprovals;
          const nextStatus =
            input.decision === 'rejected' ? 'rejected' : approvalComplete ? 'approved' : 'pending';
          const grantExpiresAt = approvalComplete
            ? new Date(decidedNowMs + MANAGER_APPROVAL_GRANT_TTL_MS).toISOString()
            : null;
          const result = tx
            .update(managerApprovalRequests)
            .set({
              status: nextStatus,
              approvalEvidence,
              decidedAt: nextStatus === 'pending' ? null : decidedAt,
              decidedBy: nextStatus === 'pending' ? null : approver.id,
              decisionReason: input.decision === 'rejected' ? (input.reason ?? null) : null,
              grantExpiresAt,
              updatedAt: decidedAt,
            })
            .where(
              and(
                eq(managerApprovalRequests.id, request.id),
                eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
                eq(managerApprovalRequests.status, 'pending'),
                gt(managerApprovalRequests.expiresAt, decidedAt)
              )
            )
            .run();
          if (result.changes !== 1) return 'not_pending' as const;

          writeAuditLog({
            tx,
            tenantId: criticalCtx.tenantId,
            actorId: approver.id,
            action:
              input.decision === 'approved'
                ? 'manager_approval.approve'
                : 'manager_approval.reject',
            resourceType: 'manager_approval',
            resourceId: request.id,
            before: {
              status: 'pending',
              requesterId: current.requesterId,
              action: current.action,
              approvalsCollected: current.approvalEvidence.length,
            },
            after: {
              status: nextStatus,
              decidedBy: approver.id,
              decidedAt,
              grantExpiresAt,
              approvalsCollected,
              requiredApprovals: current.requiredApprovals,
            },
            metadata: {
              decisionReason: input.reason ?? null,
              sessionActorId: criticalCtx.user.id,
              authMethod: 'staff_pin',
              pinFreshnessPolicy: 'per_decision',
              approvalSequence:
                input.decision === 'approved'
                  ? approvalsCollected
                  : current.approvalEvidence.length,
              requiredApprovals: current.requiredApprovals,
            },
          });
          return 'decided' as const;
        },
        { behavior: 'immediate' }
      );
      if (outcome === 'expired') throwApprovalExpired();
      if (outcome === 'duplicate_approver') throwApprovalPinInvalid();
      if (outcome === 'not_pending') throwApprovalNotPending();
      // A valid PIN clears only this approver's target bucket, and only
      // after the decision + audit transaction commits.
      registerStaffPinSuccess(criticalCtx.db, rateIdentity);

      const updated = await criticalCtx.db
        .select()
        .from(managerApprovalRequests)
        .where(
          and(
            eq(managerApprovalRequests.id, request.id),
            eq(managerApprovalRequests.tenantId, criticalCtx.tenantId)
          )
        )
        .get();
      if (!updated) throwApprovalNotFound();
      await enqueueSync(criticalCtx, {
        entityType: 'manager_approval_requests',
        entityId: updated.id,
        operation: 'update',
        data: publicManagerApprovalRequest(updated),
        priority: 10,
      });
      tryBroadcastCompanionInvalidation({
        sse: criticalCtx.req?.server?.sse,
        tenantId: criticalCtx.tenantId,
        scope: 'operations',
        log: criticalCtx.req?.server?.log,
      });
      return {
        ...presentRequest(updated, new Date().toISOString()),
        approverName: approver.name,
      };
    }),

  cancel: criticalCommandCashierManagerOrAdminProcedure
    .input(cancelManagerApprovalInput)
    .mutation(async ({ ctx, input }) => {
      const criticalCtx = asCriticalCommandContext(ctx);
      const request = await criticalCtx.db
        .select()
        .from(managerApprovalRequests)
        .where(
          and(
            eq(managerApprovalRequests.id, input.requestId),
            eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
            eq(managerApprovalRequests.requesterId, criticalCtx.user.id)
          )
        )
        .get();
      if (!request) throwApprovalNotFound();
      const now = new Date().toISOString();
      if (expireRequestIfNeeded(request, now)) {
        criticalCtx.db
          .update(managerApprovalRequests)
          .set({ status: 'expired', updatedAt: now })
          .where(
            and(
              eq(managerApprovalRequests.id, request.id),
              eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
              eq(managerApprovalRequests.status, 'pending')
            )
          )
          .run();
        throwApprovalExpired();
      }
      if (request.status !== 'pending') throwApprovalNotPending();

      const cancelled = criticalCtx.db.transaction(tx => {
        const result = tx
          .update(managerApprovalRequests)
          .set({ status: 'cancelled', updatedAt: now })
          .where(
            and(
              eq(managerApprovalRequests.id, request.id),
              eq(managerApprovalRequests.tenantId, criticalCtx.tenantId),
              eq(managerApprovalRequests.requesterId, criticalCtx.user.id),
              eq(managerApprovalRequests.status, 'pending')
            )
          )
          .run();
        if (result.changes !== 1) return false;
        writeAuditLog({
          tx,
          tenantId: criticalCtx.tenantId,
          actorId: criticalCtx.user.id,
          action: 'manager_approval.cancel',
          resourceType: 'manager_approval',
          resourceId: request.id,
          before: { status: 'pending', action: request.action },
          after: { status: 'cancelled' },
        });
        return true;
      });
      if (!cancelled) throwApprovalNotPending();
      const updated = await criticalCtx.db
        .select()
        .from(managerApprovalRequests)
        .where(
          and(
            eq(managerApprovalRequests.id, request.id),
            eq(managerApprovalRequests.tenantId, criticalCtx.tenantId)
          )
        )
        .get();
      if (!updated) throwApprovalNotFound();
      await enqueueSync(criticalCtx, {
        entityType: 'manager_approval_requests',
        entityId: updated.id,
        operation: 'update',
        data: publicManagerApprovalRequest(updated),
        priority: 10,
      });
      tryBroadcastCompanionInvalidation({
        sse: criticalCtx.req?.server?.sse,
        tenantId: criticalCtx.tenantId,
        scope: 'operations',
        log: criticalCtx.req?.server?.log,
      });
      return presentRequest(updated, now);
    }),
});
