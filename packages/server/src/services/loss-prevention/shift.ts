import type { UserRole } from '@puntovivo/shared/roles';
import {
  canRolePerformApprovalActionDirectly,
  type ManagerApprovalAction,
} from '@puntovivo/shared/manager-approval';
import { and, eq, gte, inArray } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { auditLogs, type AuditLogAction } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../audit-logs.js';
import { getActiveCashSessionForCashier } from '../cash-session.js';
import {
  claimActionApproval,
  claimManagerApprovalGrant,
  type ManagerApprovalClaim,
} from '../manager-approvals.js';
import {
  configuredLossPreventionAlertChannels,
  resolveLossPreventionSettings,
  type LossPreventionAlertChannel,
  type LossPreventionNoSalePolicy,
  type LossPreventionRole,
  type LossPreventionShiftValuePolicy,
} from './settings.js';

export type ShiftLossPreventionAction = Extract<
  ManagerApprovalAction,
  'sale_refund' | 'sale_void' | 'sale_discard' | 'cash_drawer_open'
>;

type ShiftLimitPolicy =
  | { kind: 'value'; value: LossPreventionShiftValuePolicy }
  | { kind: 'count'; value: LossPreventionNoSalePolicy };

type ShiftLimitViolation = {
  kind: 'shift_refund_limit' | 'shift_void_limit' | 'no_sale_limit';
  action: ShiftLossPreventionAction;
  reason: 'limit_exceeded' | 'shift_unavailable';
  exceeded: Array<'count' | 'amount' | 'shift'>;
  currentCount: number;
  prospectiveCount: number;
  maxCount: number;
  currentAmount: number;
  prospectiveAmount: number;
  maxAmount: number | null;
};

type ShiftDualApprovalViolation = {
  kind: 'dual_approval_threshold';
  action: Extract<ShiftLossPreventionAction, 'sale_refund' | 'sale_void' | 'sale_discard'>;
  reason: 'dual_approval_threshold';
  observedAmount: number;
  thresholdAmount: number;
};

export type ShiftLossPreventionViolation = ShiftLimitViolation | ShiftDualApprovalViolation;

export interface ShiftLossPreventionEvaluation {
  role: UserRole;
  action: ShiftLossPreventionAction;
  cashSessionId: string | null;
  policyEnabled: boolean;
  requiresApproval: boolean;
  violations: ShiftLossPreventionViolation[];
  violation: ShiftLossPreventionViolation | null;
  alertChannels: LossPreventionAlertChannel[];
}

function policyRole(role: UserRole): LossPreventionRole | null {
  return role === 'cashier' || role === 'manager' ? role : null;
}

function policyForAction(
  role: LossPreventionRole,
  action: ShiftLossPreventionAction,
  settings: ReturnType<typeof resolveLossPreventionSettings>
): ShiftLimitPolicy {
  const shift = settings.roles[role].shift;
  if (action === 'sale_refund') return { kind: 'value', value: shift.refunds };
  if (action === 'sale_void' || action === 'sale_discard') {
    return { kind: 'value', value: shift.voids };
  }
  return { kind: 'count', value: shift.noSale };
}

/** Voids and controlled discards spend the same shift limit. */
function completedAuditActions(action: ShiftLossPreventionAction): AuditLogAction[] {
  if (action === 'sale_refund') return ['sale.return'];
  if (action === 'cash_drawer_open') return ['cash_drawer.open'];
  return ['sale.void', 'sale.discard'];
}

function completedAmount(
  action: ShiftLossPreventionAction,
  row: { before: Record<string, unknown> | null; after: Record<string, unknown> | null }
): number {
  const raw =
    action === 'sale_refund'
      ? row.after?.refundAmount
      : action === 'sale_void' || action === 'sale_discard'
        ? row.before?.total
        : 0;
  return typeof raw === 'number' && Number.isFinite(raw) ? Math.max(0, raw) : 0;
}

function violationKind(action: ShiftLossPreventionAction): ShiftLimitViolation['kind'] {
  if (action === 'sale_refund') return 'shift_refund_limit';
  if (action === 'sale_void' || action === 'sale_discard') return 'shift_void_limit';
  return 'no_sale_limit';
}

/** evaluate one sensitive action against the actor's open cash shift. */
export function evaluateShiftLossPrevention(args: {
  db: DatabaseInstance;
  tenantId: string;
  siteId: string;
  actorId: string;
  role: UserRole;
  action: ShiftLossPreventionAction;
  amount?: number | undefined;
}): ShiftLossPreventionEvaluation {
  const role = policyRole(args.role);
  if (!role) {
    return {
      role: args.role,
      action: args.action,
      cashSessionId: null,
      policyEnabled: false,
      requiresApproval: false,
      violations: [],
      violation: null,
      alertChannels: ['in_app'],
    };
  }

  const settings = resolveLossPreventionSettings(args.db, args.tenantId);
  const alertChannels = configuredLossPreventionAlertChannels(settings);
  const configured = policyForAction(role, args.action, settings);
  const actionAmount = roundMoney(Math.max(0, args.amount ?? 0));
  const dualPolicy = settings.roles[role].dualApproval;
  const dualViolation: ShiftDualApprovalViolation | null =
    args.action !== 'cash_drawer_open' &&
    dualPolicy.enabled &&
    actionAmount > dualPolicy.thresholdAmount
      ? {
          kind: 'dual_approval_threshold',
          action: args.action,
          reason: 'dual_approval_threshold',
          observedAmount: actionAmount,
          thresholdAmount: dualPolicy.thresholdAmount,
        }
      : null;
  const policyEnabled = configured.value.enabled || dualPolicy.enabled;
  if (!configured.value.enabled) {
    const violations = dualViolation ? [dualViolation] : [];
    return {
      role: args.role,
      action: args.action,
      cashSessionId: null,
      policyEnabled: args.action === 'cash_drawer_open' ? false : policyEnabled,
      requiresApproval: violations.length > 0,
      violations,
      violation: violations[0] ?? null,
      alertChannels,
    };
  }

  const activeSession = getActiveCashSessionForCashier(
    args.db,
    args.tenantId,
    args.siteId,
    args.actorId
  );
  const maxCount = configured.value.maxCount;
  const maxAmount = configured.kind === 'value' ? configured.value.maxAmount : null;

  if (!activeSession) {
    const violation: ShiftLimitViolation = {
      kind: violationKind(args.action),
      action: args.action,
      reason: 'shift_unavailable',
      exceeded: ['shift'],
      currentCount: 0,
      prospectiveCount: 1,
      maxCount,
      currentAmount: 0,
      prospectiveAmount: actionAmount,
      maxAmount,
    };
    const violations: ShiftLossPreventionViolation[] = [
      violation,
      ...(dualViolation ? [dualViolation] : []),
    ];
    return {
      role: args.role,
      action: args.action,
      cashSessionId: null,
      policyEnabled,
      requiresApproval: true,
      violations,
      violation,
      alertChannels,
    };
  }

  const completed = args.db
    .select({
      action: auditLogs.action,
      resourceId: auditLogs.resourceId,
      before: auditLogs.before,
      after: auditLogs.after,
      metadata: auditLogs.metadata,
    })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, args.tenantId),
        eq(auditLogs.actorId, args.actorId),
        inArray(auditLogs.action, completedAuditActions(args.action)),
        gte(auditLogs.createdAt, activeSession.openedAt)
      )
    )
    .all()
    .filter(row => {
      if (args.action === 'cash_drawer_open') return row.resourceId === args.siteId;
      // Dropping an unprepared cart is routine and never spends the void limit.
      if (row.action === 'sale.discard' && row.metadata?.controlled !== true) return false;
      const recordedSessionId = row.metadata?.lossPreventionCashSessionId;
      return typeof recordedSessionId !== 'string' || recordedSessionId === activeSession.id;
    });
  const currentCount = completed.length;
  const currentAmount = roundMoney(
    completed.reduce((sum, row) => roundMoney(sum + completedAmount(args.action, row)), 0)
  );
  const prospectiveCount = currentCount + 1;
  const prospectiveAmount = roundMoney(currentAmount + actionAmount);
  const exceeded: ShiftLimitViolation['exceeded'] = [];
  if (prospectiveCount > maxCount) exceeded.push('count');
  if (maxAmount !== null && prospectiveAmount > maxAmount) exceeded.push('amount');
  const limitViolation: ShiftLimitViolation | null =
    exceeded.length > 0
      ? {
          kind: violationKind(args.action),
          action: args.action,
          reason: 'limit_exceeded',
          exceeded,
          currentCount,
          prospectiveCount,
          maxCount,
          currentAmount,
          prospectiveAmount,
          maxAmount,
        }
      : null;
  const violations: ShiftLossPreventionViolation[] = [
    ...(limitViolation ? [limitViolation] : []),
    ...(dualViolation ? [dualViolation] : []),
  ];

  return {
    role: args.role,
    action: args.action,
    cashSessionId: activeSession.id,
    policyEnabled,
    requiresApproval: violations.length > 0,
    violations,
    violation: violations[0] ?? null,
    alertChannels,
  };
}

export type ShiftApprovalReason = 'dual' | 'shift_amount' | 'shift_count' | 'no_shift' | 'role';

export interface ShiftApprovalSummary {
  required: boolean;
  /** The strongest cause, so the register can say why it stops. */
  reason: ShiftApprovalReason | null;
  /** The configured amount the action crosses, when a value rule is the cause. */
  limitAmount: number | null;
}

/** What the claim at commit time will demand for this evaluation, without claiming. */
export function summarizeShiftApproval(
  evaluation: ShiftLossPreventionEvaluation
): ShiftApprovalSummary {
  const cause = shiftApprovalCause(evaluation);
  return { required: cause.reason !== null, ...cause };
}

function shiftApprovalCause(
  evaluation: ShiftLossPreventionEvaluation
): Omit<ShiftApprovalSummary, 'required'> {
  const dual = evaluation.violations.find(v => v.kind === 'dual_approval_threshold');
  if (dual) return { reason: 'dual', limitAmount: dual.thresholdAmount };
  const limit = evaluation.violations.find(
    (v): v is ShiftLimitViolation => v.kind !== 'dual_approval_threshold'
  );
  if (limit?.reason === 'shift_unavailable') return { reason: 'no_shift', limitAmount: null };
  if (limit?.exceeded.includes('amount')) {
    return { reason: 'shift_amount', limitAmount: limit.maxAmount };
  }
  if (limit) return { reason: 'shift_count', limitAmount: null };
  if (!canRolePerformApprovalActionDirectly(evaluation.role, evaluation.action)) {
    return { reason: 'role', limitAmount: null };
  }
  return { reason: null, limitAmount: null };
}

/** A denied or approved cap crossing leaves one privacy-safe trigger row. */
export function recordShiftLossPreventionTrigger(args: {
  db: DatabaseInstance;
  tenantId: string;
  actorId: string;
  siteId: string;
  resourceType: 'sale' | 'site';
  resourceId: string;
  evaluation: ShiftLossPreventionEvaluation;
  approvalRequestId?: string | null | undefined;
  operationId?: string | null | undefined;
}): void {
  if (args.evaluation.violations.length === 0) return;
  args.db.transaction(tx => {
    for (const violation of args.evaluation.violations) {
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'loss_prevention.triggered',
        resourceType: 'loss_prevention_rule',
        resourceId: violation.kind,
        after: {
          requiredAction: violation.action,
          approvalProvided: Boolean(args.approvalRequestId),
          alertChannels: args.evaluation.alertChannels,
        },
        metadata: {
          siteId: args.siteId,
          actionResourceType: args.resourceType,
          actionResourceId: args.resourceId,
          role: args.evaluation.role,
          cashSessionId: args.evaluation.cashSessionId,
          ...violation,
        },
        operationId: args.operationId,
      });
    }
  });
}

/** Policy violations override normal direct authority and require an exact grant. */
export function claimShiftLossPreventionApproval(args: {
  db: DatabaseInstance;
  tenantId: string;
  siteId: string;
  requesterId: string;
  requesterRole: UserRole;
  action: ShiftLossPreventionAction;
  resourceType: 'sale' | 'site';
  resourceId: string;
  requestId?: string | undefined;
  evaluation: ShiftLossPreventionEvaluation;
}): ManagerApprovalClaim | null {
  if (!args.evaluation.requiresApproval) {
    return claimActionApproval(args);
  }
  if (!args.requestId) {
    throwServerError({
      trpcCode: 'FORBIDDEN',
      errorCode: 'MANAGER_APPROVAL_REQUIRED',
      message: 'An approved manager request is required for this action',
    });
  }
  return claimManagerApprovalGrant({
    db: args.db,
    tenantId: args.tenantId,
    siteId: args.siteId,
    requesterId: args.requesterId,
    requestId: args.requestId,
    action: args.action,
    resourceType: args.resourceType,
    resourceId: args.resourceId,
  });
}
