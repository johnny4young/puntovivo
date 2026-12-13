import { describe, expect, it, vi } from 'vitest';
import type { trpc } from '@/lib/trpc';
import { invalidateAfterReturn } from './returnInvalidations';

describe('invalidateAfterReturn', () => {
  it('invalidates customer ledger and store-credit loyalty caches alongside sale and stock queries', async () => {
    const getBalanceInvalidate = vi.fn().mockResolvedValue(undefined);
    const ledgerListInvalidate = vi.fn().mockResolvedValue(undefined);
    const loyaltyInvalidate = vi.fn().mockResolvedValue(undefined);
    const stub = () => ({ invalidate: vi.fn().mockResolvedValue(undefined) });
    const utils = {
      cashSessions: { getActive: stub(), movements: stub(), report: stub() },
      sales: { list: stub(), summary: stub(), getById: stub(), returnableToday: stub() },
      dashboard: { summary: stub() },
      operations: { today: stub() },
      inventory: { listMovements: stub(), listStock: stub() },
      products: { list: stub(), search: stub() },
      customerLedger: {
        getBalance: { invalidate: getBalanceInvalidate },
        list: { invalidate: ledgerListInvalidate },
      },
      loyalty: { forCustomer: { invalidate: loyaltyInvalidate } },
      managerApprovals: { mine: stub() },
      productSerials: { list: stub(), lookup: stub() },
    } as unknown as ReturnType<typeof trpc.useUtils>;

    await invalidateAfterReturn(utils);

    expect(getBalanceInvalidate).toHaveBeenCalledOnce();
    expect(ledgerListInvalidate).toHaveBeenCalledOnce();
    expect(loyaltyInvalidate).toHaveBeenCalledOnce();
  });
});
