import { describe, expect, it, vi } from 'vitest';
import type { trpc } from '@/lib/trpc';
import { invalidateAfterReturn } from './returnInvalidations';

describe('invalidateAfterReturn', () => {
  it('invalidates customer ledger, loyalty, operations, returnable sales, and lot caches', async () => {
    const getBalanceInvalidate = vi.fn().mockResolvedValue(undefined);
    const ledgerListInvalidate = vi.fn().mockResolvedValue(undefined);
    const loyaltyInvalidate = vi.fn().mockResolvedValue(undefined);
    const todayInvalidate = vi.fn().mockResolvedValue(undefined);
    const returnableTodayInvalidate = vi.fn().mockResolvedValue(undefined);
    const lotsListInvalidate = vi.fn().mockResolvedValue(undefined);
    const lotsExpiringInvalidate = vi.fn().mockResolvedValue(undefined);
    const pendingTransfersInvalidate = vi.fn().mockResolvedValue(undefined);
    const transferReconciliationInvalidate = vi.fn().mockResolvedValue(undefined);
    const stub = () => ({ invalidate: vi.fn().mockResolvedValue(undefined) });
    const utils = {
      cashSessions: { getActive: stub(), movements: stub(), report: stub() },
      sales: {
        list: stub(),
        summary: stub(),
        getById: stub(),
        returnableToday: { invalidate: returnableTodayInvalidate },
      },
      dashboard: { summary: stub() },
      operations: { today: { invalidate: todayInvalidate } },
      inventory: { listMovements: stub(), listStock: stub() },
      inventoryLots: {
        list: { invalidate: lotsListInvalidate },
        expiring: { invalidate: lotsExpiringInvalidate },
      },
      products: { list: stub(), search: stub() },
      customerLedger: {
        getBalance: { invalidate: getBalanceInvalidate },
        list: { invalidate: ledgerListInvalidate },
      },
      loyalty: { forCustomer: { invalidate: loyaltyInvalidate } },
      managerApprovals: { mine: stub() },
      payments: {
        pendingTransfers: { invalidate: pendingTransfersInvalidate },
        transferReconciliation: { invalidate: transferReconciliationInvalidate },
      },
      productSerials: { list: stub(), lookup: stub() },
    } as unknown as ReturnType<typeof trpc.useUtils>;

    await invalidateAfterReturn(utils);

    expect(getBalanceInvalidate).toHaveBeenCalledOnce();
    expect(ledgerListInvalidate).toHaveBeenCalledOnce();
    expect(loyaltyInvalidate).toHaveBeenCalledOnce();
    expect(todayInvalidate).toHaveBeenCalledOnce();
    expect(returnableTodayInvalidate).toHaveBeenCalledOnce();
    expect(lotsListInvalidate).toHaveBeenCalledOnce();
    expect(lotsExpiringInvalidate).toHaveBeenCalledOnce();
    expect(pendingTransfersInvalidate).toHaveBeenCalledOnce();
    expect(transferReconciliationInvalidate).toHaveBeenCalledOnce();
  });
});
