import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';
import { render } from '@/test/utils';
import { PurchasesPage } from './PurchasesPage';

const { createMutateAsync } = vi.hoisted(() => ({
  createMutateAsync: vi.fn(),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'u-1', role: 'admin' } }),
}));

vi.mock('@/features/tenant/TenantProvider', () => ({
  useTenant: () => ({ currentSite: { id: 'site-1', name: 'Sede Principal' } }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn() }),
}));

vi.mock('@/features/ai-shared', () => ({
  useAiFeatureFlag: () => ({ enabled: false }),
}));

vi.mock('@/features/ai-invoice-ocr', () => ({
  InvoiceOcrDialog: () => null,
}));

vi.mock('@/lib/taskMeasurement', () => ({
  isTaskActivationKey: () => false,
  useTaskMeasurementController: () => ({
    ensure: vi.fn(),
    markUsableControl: vi.fn(),
    markFirstProgress: vi.fn(),
    recordInteraction: vi.fn(),
    recordValidationError: vi.fn(),
    finish: vi.fn(),
  }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: () => ({
    isPending: false,
    error: null,
    mutateAsync: createMutateAsync,
    reset: vi.fn(),
  }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      purchases: { list: { invalidate: vi.fn() } },
      products: { list: { invalidate: vi.fn() }, search: { invalidate: vi.fn() } },
      inventory: {
        listMovements: { invalidate: vi.fn() },
        listStock: { invalidate: vi.fn() },
        listBalancesBySite: { invalidate: vi.fn() },
      },
      inventoryLots: { list: { invalidate: vi.fn() }, expiring: { invalidate: vi.fn() } },
      productSerials: { list: { invalidate: vi.fn() }, lookup: { invalidate: vi.fn() } },
    }),
    purchases: {
      list: {
        useQuery: () => ({ data: { items: [] }, isLoading: false, error: null, refetch: vi.fn() }),
      },
    },
    categories: { tree: { useQuery: () => ({ data: { items: [] } }) } },
    providers: {
      list: { useQuery: () => ({ data: { items: [{ id: 'prov-1', name: 'Proveedor Uno' }] } }) },
    },
  },
}));

vi.mock('@/components/dialogs/ProductSearchDialog', () => ({
  ProductSearchDialog: ({
    isOpen,
    onSelect,
  }: {
    isOpen: boolean;
    onSelect: (sel: unknown) => void;
  }) =>
    isOpen ? (
      <button
        type="button"
        onClick={() =>
          onSelect({
            product: {
              id: 'prod-1',
              name: 'Taladro',
              sku: 'TAL-1',
              cost: 50,
              tracksSerials: true,
              tracksLots: false,
            },
            unit: { id: 'und', name: 'Unidad', abbreviation: 'UND', equivalence: 1 },
          })
        }
      >
        Agregar taladro
      </button>
    ) : null,
}));

vi.mock('@/features/purchases/PurchaseFinalizeModal', () => ({
  PurchaseFinalizeModal: ({
    isOpen,
    error,
    onSubmit,
  }: {
    isOpen: boolean;
    error: string | null;
    onSubmit: (values: unknown) => Promise<void>;
  }) =>
    isOpen ? (
      <div>
        {error && <p data-testid="finalize-error">{error}</p>}
        <button
          type="button"
          onClick={() =>
            void onSubmit({
              providerId: 'prov-1',
              notes: '',
              documentType: '',
              documentNumber: '',
              lotReceiptsByItemKey: {},
            })
          }
        >
          Confirmar compra
        </button>
      </div>
    ) : null,
}));

vi.mock('@/features/purchases/PurchaseDetailsModal', () => ({
  PurchaseDetailsModal: () => null,
}));

describe('PurchasesPage', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('es');
    createMutateAsync.mockReset();
  });

  it('muestra la serie y el estado localizado en el error en línea cuando falla con PRODUCT_SERIAL_DUPLICATE', async () => {
    createMutateAsync.mockRejectedValueOnce({
      data: {
        code: 'CONFLICT',
        errorCode: 'PRODUCT_SERIAL_DUPLICATE',
        errorDetails: {
          serialNumbers: ['EQUIPO-EN-STOCK'],
          conflicts: [{ serialNumber: 'EQUIPO-EN-STOCK', status: 'in_stock' }],
        },
      },
      message: 'Serial numbers already exist for this product: EQUIPO-EN-STOCK (in_stock)',
    });

    const user = userEvent.setup();
    render(<PurchasesPage />);

    await user.click(screen.getByTestId('purchases-tab-new'));
    await user.click(screen.getByRole('button', { name: /agregar producto/i }));
    await user.click(screen.getByRole('button', { name: 'Agregar taladro' }));
    await user.type(screen.getByLabelText(/serie/i), 'Equipo-En-Stock');
    await user.click(screen.getByRole('button', { name: /registrar compra/i }));
    await user.click(screen.getByRole('button', { name: 'Confirmar compra' }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('EQUIPO-EN-STOCK (En stock)');
  });
});
