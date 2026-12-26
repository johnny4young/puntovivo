import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';

import i18n from '@/i18n';
import { render } from '@/test/utils';
import { SerialWarrantyLookup } from './SerialWarrantyLookup';

const { criticalMutationUse, markDefectiveMutateAsync, invalidateFns, toastMock, queryState } =
  vi.hoisted(() => ({
    criticalMutationUse: vi.fn(),
    markDefectiveMutateAsync: vi.fn(),
    toastMock: { success: vi.fn(), error: vi.fn() },
    invalidateFns: {
      listMovements: vi.fn().mockResolvedValue(undefined),
      listStock: vi.fn().mockResolvedValue(undefined),
      listBalancesBySite: vi.fn().mockResolvedValue(undefined),
      productsList: vi.fn().mockResolvedValue(undefined),
      productsSearch: vi.fn().mockResolvedValue(undefined),
      serialsList: vi.fn().mockResolvedValue(undefined),
      serialsLookup: vi.fn().mockResolvedValue(undefined),
      purchasesGetById: vi.fn().mockResolvedValue(undefined),
      profitMargin: vi.fn().mockResolvedValue(undefined),
    },
    queryState: {
      data: {
        items: [
          {
            id: 'serial-1',
            serialNumber: 'SN-001',
            status: 'returned' as const,
            currentSiteId: 'site-1',
            currentSiteName: 'Main site',
            receivedAt: '2026-07-16T10:00:00.000Z',
            soldAt: '2026-07-16T11:00:00.000Z',
            returnedAt: '2026-07-16T12:00:00.000Z',
            warrantyExpiresAt: '2028-12-31',
            productId: 'product-1',
            productName: 'Laptop',
            productSku: 'LAP-001',
            saleId: null,
            saleNumber: null,
            customerId: null,
            customerName: null,
            canMarkDefective: true,
            events: [
              {
                id: 'ev-1',
                eventType: 'received' as const,
                previousStatus: null,
                nextStatus: 'in_stock' as const,
                siteId: 'site-1',
                siteName: 'Main site',
                unitCost: 80,
                purchaseId: 'pur-1',
                purchaseNumber: 'CMP-001',
                reason: 'Compra inicial',
                actorId: 'u-1',
                actorName: 'Admin',
                occurredAt: '2026-07-10T10:00:00.000Z',
              },
              {
                id: 'ev-2',
                eventType: 'returned_to_supplier' as const,
                previousStatus: 'in_stock' as const,
                nextStatus: 'returned_to_supplier' as const,
                siteId: 'site-1',
                siteName: 'Main site',
                unitCost: 80,
                purchaseId: 'pur-1',
                purchaseNumber: 'CMP-001',
                reason: 'Anulación',
                actorId: 'u-1',
                actorName: 'Admin',
                occurredAt: '2026-07-11T10:00:00.000Z',
              },
              {
                id: 'ev-3',
                eventType: 'reactivated' as const,
                previousStatus: 'returned_to_supplier' as const,
                nextStatus: 'in_stock' as const,
                siteId: 'site-1',
                siteName: 'Main site',
                unitCost: 95,
                purchaseId: 'pur-2',
                purchaseNumber: 'CMP-002',
                reason: 'Nueva compra',
                actorId: 'u-1',
                actorName: 'Admin',
                occurredAt: '2026-07-12T10:00:00.000Z',
              },
            ],
            history: [
              {
                saleItemSerialId: 'history-1',
                saleItemId: 'line-1',
                saleId: 'sale-1',
                saleNumber: 'VTA-000123',
                saleStatus: 'completed',
                paymentStatus: 'refunded',
                customerId: 'customer-1',
                customerName: 'Ana Torres',
                soldAt: '2026-07-16T11:00:00.000Z',
              },
              {
                saleItemSerialId: 'history-2',
                saleItemId: 'line-2',
                saleId: 'sale-2',
                saleNumber: 'VTA-000124',
                saleStatus: 'cancelled',
                paymentStatus: 'pending',
                customerId: 'customer-2',
                customerName: 'Wrong Draft Customer',
                soldAt: '2026-07-16T13:00:00.000Z',
              },
            ],
          },
        ],
      },
      isLoading: false,
      error: null,
    },
  }));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => toastMock,
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (path: string, opts?: { onSuccess?: () => void }) => {
    criticalMutationUse(path);
    return {
      isPending: false,
      error: null,
      reset: vi.fn(),
      mutateAsync: async (input: unknown) => {
        const res = await markDefectiveMutateAsync(input);
        await opts?.onSuccess?.();
        return res;
      },
    };
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      inventory: {
        listMovements: { invalidate: invalidateFns.listMovements },
        listStock: { invalidate: invalidateFns.listStock },
        listBalancesBySite: { invalidate: invalidateFns.listBalancesBySite },
      },
      products: {
        list: { invalidate: invalidateFns.productsList },
        search: { invalidate: invalidateFns.productsSearch },
      },
      productSerials: {
        list: { invalidate: invalidateFns.serialsList },
        lookup: { invalidate: invalidateFns.serialsLookup },
      },
      purchases: {
        getById: { invalidate: invalidateFns.purchasesGetById },
      },
      reports: {
        profit: {
          margin: { invalidate: invalidateFns.profitMargin },
        },
      },
    }),
    productSerials: {
      lookup: { useQuery: () => queryState },
      markDefective: {
        useMutation: (opts?: { onSuccess?: () => void }) => ({
          isPending: false,
          error: null,
          reset: vi.fn(),
          mutateAsync: async (input: unknown) => {
            const res = await markDefectiveMutateAsync(input);
            await opts?.onSuccess?.();
            return res;
          },
        }),
      },
    },
  },
}));

beforeEach(async () => {
  await i18n.changeLanguage('en');
  criticalMutationUse.mockReset();
  markDefectiveMutateAsync.mockReset().mockResolvedValue({ id: 'serial-1', status: 'defective' });
  toastMock.success.mockReset();
  toastMock.error.mockReset();
  Object.values(invalidateFns).forEach(fn => fn.mockClear());
  queryState.data.items[0]!.canMarkDefective = true;
  queryState.data.items[0]!.events[0]!.reason = 'Compra inicial';
  queryState.data.items[0]!.events[1]!.reason = 'Anulación';
});

describe('SerialWarrantyLookup', () => {
  it('keeps the latest historical sale visible after a return clears the current pointer', async () => {
    const user = userEvent.setup();
    render(<SerialWarrantyLookup />);

    await user.type(screen.getByLabelText('Serial number'), 'sn-001');
    await user.click(screen.getByRole('button', { name: 'Look up' }));

    expect(screen.getByText('Laptop')).toBeVisible();
    expect(screen.getByText('Returned')).toBeVisible();
    expect(screen.getByText('VTA-000123')).toBeVisible();
    expect(screen.getByText('Ana Torres')).toBeVisible();
    expect(screen.queryByText('VTA-000124')).not.toBeInTheDocument();
    expect(screen.queryByText('Wrong Draft Customer')).not.toBeInTheDocument();
    expect(screen.getByText('2028-12-31')).toBeVisible();
  });

  it('muestra la sede actual, el historial de compras y permite marcar como defectuosa con motivo obligatorio', async () => {
    const user = userEvent.setup();
    render(<SerialWarrantyLookup />);

    await user.type(screen.getByLabelText('Serial number'), 'sn-001');
    await user.click(screen.getByRole('button', { name: 'Look up' }));

    expect(screen.getByText('Site')).toBeVisible();
    expect(screen.getAllByText('Main site').length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText(/CMP-001/).length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText(/CMP-002/)).toBeVisible();

    await user.click(screen.getByRole('button', { name: /mark as defective/i }));
    const confirmBtn = screen.getByRole('button', { name: /^confirm$/i });
    expect(confirmBtn).toBeDisabled();

    await user.type(screen.getByLabelText(/reason/i), 'Pantalla fracturada');
    expect(confirmBtn).toBeEnabled();
    await user.click(confirmBtn);

    expect(criticalMutationUse).toHaveBeenCalledWith('productSerials.markDefective');
    expect(markDefectiveMutateAsync).toHaveBeenCalledWith({
      serialId: 'serial-1',
      reason: 'Pantalla fracturada',
    });
    expect(invalidateFns.listMovements).toHaveBeenCalled();
    expect(invalidateFns.listStock).toHaveBeenCalled();
    expect(invalidateFns.listBalancesBySite).toHaveBeenCalled();
    expect(invalidateFns.productsList).toHaveBeenCalled();
    expect(invalidateFns.productsSearch).toHaveBeenCalled();
    expect(invalidateFns.serialsList).toHaveBeenCalled();
    expect(invalidateFns.serialsLookup).toHaveBeenCalled();
    expect(invalidateFns.purchasesGetById).toHaveBeenCalled();
    expect(invalidateFns.profitMargin).toHaveBeenCalled();
  });

  it('oculta la acción de marcar como defectuosa cuando canMarkDefective es false', async () => {
    queryState.data.items[0]!.canMarkDefective = false;
    const user = userEvent.setup();
    render(<SerialWarrantyLookup />);

    await user.type(screen.getByLabelText('Serial number'), 'sn-001');
    await user.click(screen.getByRole('button', { name: 'Look up' }));

    expect(screen.queryByRole('button', { name: /mark as defective/i })).not.toBeInTheDocument();
  });

  it('traduce notas del sistema al español en el historial de la serie', async () => {
    await i18n.changeLanguage('es');
    queryState.data.items[0]!.events[0]!.reason = 'Purchase CMP-001 · order ORD-001';
    queryState.data.items[0]!.events[1]!.reason = 'Voided purchase CMP-001';
    const user = userEvent.setup();
    render(<SerialWarrantyLookup />);

    await user.type(screen.getByLabelText('Número de serie'), 'sn-001');
    await user.click(screen.getByRole('button', { name: 'Consultar' }));

    expect(screen.getByText(/Compra CMP-001 · pedido ORD-001/)).toBeVisible();
    expect(screen.getByText(/Anulación de la compra CMP-001/)).toBeVisible();
    expect(screen.queryByText(/Purchase CMP-001 · order ORD-001/)).not.toBeInTheDocument();
    expect(screen.queryByText(/Voided purchase CMP-001/)).not.toBeInTheDocument();
  });
});
