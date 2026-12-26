/**
 * Who may discard a prepared or prechecked draft, shared by the preview and
 * the write so the dialog never promises something the commit rejects.
 *
 * @module application/sales/discard-policy
 */
import type { UserRole } from '@puntovivo/shared/roles';
import { canRolePerformApprovalActionDirectly } from '@puntovivo/shared/manager-approval';
import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { products, saleItems, sales } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import {
  evaluateShiftLossPrevention,
  summarizeShiftApproval,
  type ShiftApprovalSummary,
  type ShiftLossPreventionEvaluation,
} from '../../services/loss-prevention/index.js';
import { readDiscardEvidence } from './discard-evidence.js';
import { assertCanDiscardDraft } from './draft-ownership.js';
import { resolveDraftSiteEvidence } from './draft-site.js';

export interface DiscardActor {
  tenantId: string;
  siteId: string | null;
  userId: string;
  role: UserRole;
}

export interface DiscardPolicy {
  siteId: string;
  evaluation: ShiftLossPreventionEvaluation;
  needsGrant: boolean;
}

/** Limits and grants belong to the site that holds the draft, not to the active one. */
export function evaluateDiscardPolicy(
  db: DatabaseInstance,
  actor: DiscardActor,
  draft: { siteId: string | null; total: number }
): DiscardPolicy {
  const siteId = draft.siteId || actor.siteId || '';
  if (!siteId && actor.role !== 'admin') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CASH_SESSION_SITE_REQUIRED',
      message: 'Select an active site before discarding a prepared draft',
    });
  }
  const evaluation = evaluateShiftLossPrevention({
    db,
    tenantId: actor.tenantId,
    siteId,
    actorId: actor.userId,
    role: actor.role,
    action: 'sale_discard',
    amount: draft.total,
  });
  return {
    siteId,
    evaluation,
    needsGrant:
      evaluation.requiresApproval ||
      !canRolePerformApprovalActionDirectly(actor.role, 'sale_discard'),
  };
}

/** A request is filed under the active site, so a grant only fits a draft of that site. */
export function assertDiscardApprovalSite(
  policy: DiscardPolicy,
  activeSiteId: string | null
): void {
  if (!policy.needsGrant || policy.siteId === activeSiteId) return;
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'SALE_DISCARD_SITE_MISMATCH',
    message: 'Switch to the site of the draft to discard it',
  });
}

export interface DiscardPreview {
  controlled: boolean;
  preparedLines: Array<{ name: string; quantity: number }>;
  precheckPrinted: boolean;
  amount: number;
  currencyCode: string;
  approval: ShiftApprovalSummary;
}

/** What discarding this draft will demand, read without adopting tickets or claiming a grant. */
export function previewDraftDiscard(
  db: DatabaseInstance,
  actor: DiscardActor & { deviceId: string | null | undefined },
  saleId: string
): DiscardPreview {
  const sale = db
    .select()
    .from(sales)
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, actor.tenantId)))
    .get();
  if (!sale) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'SALE_NOT_FOUND',
      message: 'Sale not found',
    });
  }
  if (sale.status !== 'draft') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'SALE_DRAFT_REQUIRED',
      message: 'Only draft sales can be discarded',
      details: { operation: 'discard', actualStatus: sale.status },
    });
  }
  assertCanDiscardDraft(actor, sale);

  const items = db
    .select({
      id: saleItems.id,
      productId: saleItems.productId,
      quantity: saleItems.quantity,
      frozenName: saleItems.productNameSnapshot,
      catalogName: products.name,
    })
    .from(saleItems)
    .leftJoin(
      products,
      and(eq(products.id, saleItems.productId), eq(products.tenantId, actor.tenantId))
    )
    .where(eq(saleItems.saleId, sale.id))
    .all();
  const evidence = readDiscardEvidence(db, { tenantId: actor.tenantId, saleId: sale.id, items });
  const controlled = evidence.preparedSaleItemIds.size > 0 || evidence.precheckPrinted;
  let approval: ShiftApprovalSummary = { required: false, reason: null, limitAmount: null };
  if (controlled) {
    const policy = evaluateDiscardPolicy(db, actor, {
      siteId: resolveDraftSiteEvidence(db, actor.tenantId, {
        saleId: sale.id,
        cashSessionId: sale.cashSessionId,
        tableId: sale.tableId,
      }).siteId,
      total: sale.total,
    });
    assertDiscardApprovalSite(policy, actor.siteId);
    approval = summarizeShiftApproval(policy.evaluation);
  }
  return {
    controlled,
    preparedLines: items
      .filter(item => evidence.preparedSaleItemIds.has(item.id))
      .map(item => ({
        name: item.frozenName ?? item.catalogName ?? item.productId,
        quantity: item.quantity,
      })),
    precheckPrinted: evidence.precheckPrinted,
    amount: sale.total,
    currencyCode: sale.currencyCode,
    approval,
  };
}
