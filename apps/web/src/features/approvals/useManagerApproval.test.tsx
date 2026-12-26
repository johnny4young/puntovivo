import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const { invalidate, mutation, query, queryOptions } = vi.hoisted(() => ({
  invalidate: vi.fn(),
  mutation: { mutate: vi.fn(), isPending: false },
  queryOptions: {
    current: null as null | {
      refetchInterval: (query: { state: { data: unknown } }) => number | false;
    },
  },
  query: {
    data: [] as Array<{
      id: string;
      action: 'sale_refund' | 'sale_void';
      resourceType: string;
      resourceId: string | null;
      status: 'pending' | 'approved';
      decisionReason: string | null;
      approvalsCollected: number;
      requiredApprovals: number;
      summary?: { amount: number };
    }>,
    isLoading: false,
    error: null as Error | null,
    refetch: vi.fn(),
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ managerApprovals: { mine: { invalidate } } }),
    managerApprovals: {
      mine: {
        useQuery: (_input: unknown, options: typeof queryOptions.current) => {
          queryOptions.current = options;
          return query;
        },
      },
    },
  },
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: () => mutation,
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn() }),
}));

import { useManagerApproval } from './useManagerApproval';

describe('useManagerApproval', () => {
  beforeEach(() => {
    mutation.mutate.mockReset();
    mutation.isPending = false;
    query.data = [];
    query.isLoading = false;
    query.error = null;
    query.refetch.mockReset();
  });

  it('selects only the exact action and resource grant', () => {
    query.data = [
      {
        id: 'wrong-action',
        action: 'sale_void',
        resourceType: 'sale',
        resourceId: 'sale-1',
        status: 'approved',
        decisionReason: null,
        approvalsCollected: 1,
        requiredApprovals: 1,
      },
      {
        id: 'wrong-resource',
        action: 'sale_refund',
        resourceType: 'sale',
        resourceId: 'sale-2',
        status: 'approved',
        decisionReason: null,
        approvalsCollected: 1,
        requiredApprovals: 1,
      },
      {
        id: 'exact-grant',
        action: 'sale_refund',
        resourceType: 'sale',
        resourceId: 'sale-1',
        status: 'approved',
        decisionReason: 'Receipt verified',
        approvalsCollected: 2,
        requiredApprovals: 2,
      },
    ];

    const { result } = renderHook(() =>
      useManagerApproval({
        action: 'sale_refund',
        resourceType: 'sale',
        resourceId: 'sale-1',
        summary: { label: 'VTA-1', amount: 125, currencyCode: 'USD' },
        enabled: true,
      })
    );

    expect(result.current.approvalRequestId).toBe('exact-grant');
    expect(result.current.allApproved).toBe(true);
    expect(result.current.views[0]).toMatchObject({
      action: 'sale_refund',
      status: 'approved',
      decisionReason: 'Receipt verified',
      approvalsCollected: 2,
      requiredApprovals: 2,
    });
  });

  it('ignores a grant for another amount only when the caller asks for it', () => {
    query.data = [
      {
        id: 'stale-grant',
        action: 'sale_refund',
        resourceType: 'sale',
        resourceId: 'sale-1',
        status: 'approved',
        decisionReason: null,
        approvalsCollected: 1,
        requiredApprovals: 1,
        summary: { amount: 100 },
      },
    ];
    const input = {
      action: 'sale_refund' as const,
      resourceType: 'sale',
      resourceId: 'sale-1',
      summary: { label: 'VTA-1', amount: 100 },
      enabled: true,
    };
    const poll = () => queryOptions.current!.refetchInterval({ state: { data: query.data } });
    const { result, rerender } = renderHook(useManagerApproval<'sale_refund'>, {
      initialProps: { ...input, matchAmount: true },
    });
    expect(result.current.approvalRequestId).toBe('stale-grant');
    expect(poll()).toBe(2_000);

    rerender({ ...input, summary: { label: 'VTA-1', amount: 125 }, matchAmount: true });
    expect(result.current.approvalRequestId).toBeNull();
    expect(result.current.views[0]?.status).toBe('not_requested');
    expect(poll()).toBe(false);

    rerender({ ...input, summary: { label: 'VTA-1', amount: 125 }, matchAmount: false });
    expect(result.current.approvalRequestId).toBe('stale-grant');
  });

  it('requests the exact server-owned resource with a trimmed reason', () => {
    const { result } = renderHook(() =>
      useManagerApproval({
        action: 'sale_refund',
        resourceType: 'sale',
        resourceId: 'sale-1',
        summary: { label: 'VTA-1', amount: 125, currencyCode: 'USD' },
        enabled: true,
      })
    );

    act(() => result.current.requestApproval('sale_refund', '  Customer request  '));
    expect(mutation.mutate).toHaveBeenCalledWith({
      action: 'sale_refund',
      reason: 'Customer request',
      resourceType: 'sale',
      resourceId: 'sale-1',
      summary: { label: 'VTA-1', amount: 125, currencyCode: 'USD' },
    });
  });
});
