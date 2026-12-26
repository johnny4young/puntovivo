import { useCallback, useMemo } from 'react';
import { useTranslation } from 'react-i18next';
import type { ManagerApprovalAction } from '@puntovivo/shared/manager-approval';
import { useToast } from '@/components/feedback/ToastProvider';
import { onErrorToast } from '@/lib/mutationHelpers';
import { trpc } from '@/lib/trpc';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import type { ApprovalRequestView } from '@/features/sales/useCheckoutApprovals';

export interface UseManagerApprovalInput<Action extends ManagerApprovalAction> {
  action: Action;
  resourceType: string;
  resourceId: string | null;
  summary: { label: string; amount?: number | undefined; currencyCode?: string | undefined };
  enabled: boolean;
  /** Ignore requests for another amount: a draft can change after it was approved. */
  matchAmount?: boolean | undefined;
  onRequested?: (() => void) | undefined;
}

type OwnApprovalRow = {
  action: string;
  resourceType: string;
  resourceId: string | null;
  summary: { amount?: number | undefined };
};

/** one exact non-checkout resource approval for the current actor. */
export function useManagerApproval<Action extends ManagerApprovalAction>(
  input: UseManagerApprovalInput<Action>
) {
  const { t } = useTranslation(['sales', 'errors', 'common']);
  const toast = useToast();
  const utils = trpc.useUtils();
  const enabled = input.enabled && input.resourceId !== null;
  const { action, resourceType, resourceId, matchAmount } = input;
  const { amount } = input.summary;
  const isOwnRequest = useCallback(
    (row: OwnApprovalRow) =>
      row.action === action &&
      row.resourceType === resourceType &&
      row.resourceId === resourceId &&
      (!matchAmount || row.summary.amount === amount),
    [action, resourceType, resourceId, matchAmount, amount]
  );
  const ownQuery = trpc.managerApprovals.mine.useQuery(
    { limit: 20 },
    {
      enabled,
      // A pending request can be decided and an approved grant can expire on their own;
      // asking refetches through invalidation.
      refetchInterval: query =>
        enabled &&
        (query.state.data ?? []).some(
          row => isOwnRequest(row) && (row.status === 'pending' || row.status === 'approved')
        )
          ? 2_000
          : false,
    }
  );
  const requestMutation = useCriticalMutation('managerApprovals.request', {
    onSuccess: async () => {
      input.onRequested?.();
      await utils.managerApprovals.mine.invalidate();
      toast.success({ title: t('sales:approval.requested') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'sales:approval.requestError' }),
  });

  const view = useMemo<ApprovalRequestView<Action>>(() => {
    const request = resourceId ? (ownQuery.data ?? []).find(isOwnRequest) : undefined;
    return {
      action,
      requestId: request?.id ?? null,
      status: request?.status ?? 'not_requested',
      decisionReason: request?.decisionReason ?? null,
      approvalsCollected: request?.approvalsCollected ?? 0,
      requiredApprovals: request?.requiredApprovals ?? 1,
    };
  }, [action, resourceId, isOwnRequest, ownQuery.data]);

  const requestApproval = (requested: Action, reason: string) => {
    if (!input.resourceId || requested !== input.action || requestMutation.isPending) return;
    requestMutation.mutate({
      action: requested,
      reason: reason.trim(),
      resourceType: input.resourceType,
      resourceId: input.resourceId,
      summary: input.summary,
    });
  };

  return {
    views: [view],
    approvalRequestId: view.status === 'approved' ? view.requestId : null,
    allApproved: !input.enabled || (view.status === 'approved' && view.requestId !== null),
    isLoading: enabled && ownQuery.isLoading,
    error: ownQuery.error,
    isRequesting: requestMutation.isPending,
    requestApproval,
    refetch: ownQuery.refetch,
  };
}
