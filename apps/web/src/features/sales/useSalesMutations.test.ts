import { renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useCartWorkspaceStore } from '@/features/sales/useCartWorkspaceStore';
import { retireChargedWorkspace, useSalesMutations } from './useSalesMutations';

interface MutationOptions {
  onMutate?: (variables: unknown) => void;
  onSuccess?: (data: unknown, variables: unknown) => Promise<void>;
}
const mutations = vi.hoisted(() => new Map<string, unknown>());

vi.mock('react-i18next', async importOriginal => ({
  ...(await importOriginal<typeof import('react-i18next')>()),
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), warning: vi.fn() }),
}));
vi.mock('@/lib/trpc', () => ({ trpc: { useUtils: () => ({}) } }));
vi.mock('@/lib/sound', () => ({ playSaleComplete: vi.fn() }));
vi.mock('@/lib/invalidateGroups', async importOriginal => ({
  ...(await importOriginal<typeof import('@/lib/invalidateGroups')>()),
  invalidateCommittedGroups: async () => true,
}));
vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (path: string, options: unknown) => {
    mutations.set(path, options);
    return { isPending: false, mutateAsync: vi.fn() };
  },
}));

const OWNER = 'tenant-1:user-1';

describe('retireChargedWorkspace', () => {
  beforeEach(() => {
    useCartWorkspaceStore.getState().resetAllWorkspaces();
  });

  it('replaces the charged cart with a blank draft when it was still on screen', () => {
    const store = useCartWorkspaceStore.getState();
    const chargedId = store.createDraft(OWNER);

    const charged = retireChargedWorkspace(chargedId, OWNER);

    const next = useCartWorkspaceStore.getState();
    expect(charged?.id).toBe(chargedId);
    expect(next.workspaces[chargedId]).toBeUndefined();
    expect(next.activeId).not.toBeNull();
    expect(next.activeId).not.toBe(chargedId);
  });

  it('keeps the cart the cashier switched to while the charge was in flight', () => {
    const store = useCartWorkspaceStore.getState();
    const chargedId = store.createDraft(OWNER);
    const otherId = store.createDraft(OWNER);

    retireChargedWorkspace(chargedId, OWNER);

    const next = useCartWorkspaceStore.getState();
    expect(next.workspaces[chargedId]).toBeUndefined();
    expect(next.workspaces[otherId]).toBeDefined();
    expect(next.activeId).toBe(otherId);
    expect(Object.keys(next.workspaces)).toEqual([otherId]);
  });
});

describe('useSalesMutations', () => {
  const sale = { id: 'sale-1', saleNumber: 'V-1', total: 80, items: [{}] };
  const charge = (path: string, maybeAutoPrint: () => Promise<void>, onCharged?: () => void) => {
    renderHook(() =>
      useSalesMutations({
        ownerKey: OWNER,
        maybeAutoPrint,
        setProductSearchQuery: vi.fn(),
        setSaleError: vi.fn(),
        setIsPaymentModalOpen: vi.fn(),
        setCashSessionError: vi.fn(),
        setIsCashSessionModalOpen: vi.fn(),
        setCashSessionCloseError: vi.fn(),
        setIsCashSessionCloseModalOpen: vi.fn(),
        setCashSessionMovementError: vi.fn(),
        setIsCashSessionMovementModalOpen: vi.fn(),
        setDayCloseSessionId: vi.fn(),
        onSaleCompleted: vi.fn(),
        onCashSessionRecoverySucceeded: vi.fn(),
        onCashSessionRecoveryFailed: vi.fn(),
      })
    );
    const options = mutations.get(path) as MutationOptions;
    const variables = { status: 'completed', items: [{}] };
    options.onMutate?.(variables);
    onCharged?.();
    return options.onSuccess?.(sale, variables);
  };

  beforeEach(() => {
    mutations.clear();
    useCartWorkspaceStore.getState().resetAllWorkspaces();
  });

  it.each(['sales.create', 'sales.completeDraft'])(
    'settles %s while its receipt is still printing',
    async path => {
      const maybeAutoPrint = vi.fn(() => new Promise<void>(() => {}));
      await charge(path, maybeAutoPrint);
      expect(maybeAutoPrint).toHaveBeenCalledOnce();
    }
  );

  it.each(['sales.create', 'sales.completeDraft'])(
    '%s retires the cart on screen when the charge started, not the one opened since',
    async path => {
      const store = useCartWorkspaceStore.getState();
      const chargedId = store.createDraft(OWNER);
      let openedId = '';
      await charge(
        path,
        async () => {},
        () => (openedId = store.createDraft(OWNER))
      );
      expect(Object.keys(useCartWorkspaceStore.getState().workspaces)).toEqual([openedId]);
      expect(openedId).not.toBe(chargedId);
    }
  );
});
