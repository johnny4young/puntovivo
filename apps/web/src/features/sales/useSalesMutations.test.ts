import { beforeEach, describe, expect, it } from 'vitest';
import { useCartWorkspaceStore } from '@/features/sales/useCartWorkspaceStore';
import { retireChargedWorkspace } from './useSalesMutations';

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
