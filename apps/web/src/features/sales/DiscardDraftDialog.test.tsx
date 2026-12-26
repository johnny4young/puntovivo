import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18next from 'i18next';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { managerApprovalActionEnum } from '@puntovivo/shared/manager-approval';
import enCommon from '@/i18n/locales/en/common.json';
import enSales from '@/i18n/locales/en/sales.json';
import esCommon from '@/i18n/locales/es/common.json';
import esSales from '@/i18n/locales/es/sales.json';

const h = vi.hoisted(() => ({
  preview: {
    data: undefined as unknown,
    error: null as unknown,
    isError: false,
    refetch: vi.fn(),
  },
  previewOptions: vi.fn(),
  mine: { data: [] as unknown[], isLoading: false, error: null, refetch: vi.fn() },
  invalidateMine: vi.fn(),
  mutate: vi.fn(),
  request: vi.fn(),
  handlers: {} as {
    onSuccess?: () => Promise<void>;
    onError?: (error: unknown) => void;
  },
  requestHandlers: {} as { onSuccess?: () => Promise<void> },
  toastError: vi.fn(),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: h.toastError }),
}));
vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (path: string, options: typeof h.handlers) => {
    if (path !== 'sales.discardDraft') {
      h.requestHandlers = options;
      return { mutate: h.request, isPending: false };
    }
    h.handlers = options;
    return { mutate: h.mutate, isPending: false };
  },
}));
vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ managerApprovals: { mine: { invalidate: h.invalidateMine } } }),
    managerApprovals: { mine: { useQuery: () => h.mine } },
    sales: {
      previewDiscard: {
        useQuery: (_input: unknown, options: unknown) => {
          h.previewOptions(options);
          return h.preview;
        },
      },
    },
  },
}));

import { DiscardDraftDialog } from './DiscardDraftDialog';

const FREE = {
  controlled: false,
  preparedLines: [],
  precheckPrinted: false,
  amount: 100,
  currencyCode: 'COP',
  approval: { required: false, reason: null, limitAmount: null },
};
const PREPARED = {
  ...FREE,
  controlled: true,
  preparedLines: [{ name: 'Ajiaco', quantity: 1.5 }],
};
const NEEDS_APPROVAL = {
  ...PREPARED,
  approval: { required: true, reason: 'role', limitAmount: null },
};
const grant = (amount: number) => ({
  id: 'request-1',
  action: 'sale_discard',
  resourceType: 'sale',
  resourceId: 'sale-1',
  summary: { amount },
  status: 'approved',
  decisionReason: null,
  approvalsCollected: 1,
  requiredApprovals: 1,
});
const serverError = (errorCode: string) => ({
  message: 'boom',
  data: { errorCode, code: 'FORBIDDEN' },
});

const onDiscarded = vi.fn();
const show = () =>
  render(
    <DiscardDraftDialog
      draft={{ id: 'sale-1', saleNumber: 'VTA-1' }}
      title="¿Descartar?"
      message="Todo vuelve al inventario."
      confirmText="Descartar"
      errorTitleKey="sales:park.toastErrorTitle"
      onClose={vi.fn()}
      onDiscarded={onDiscarded}
    />
  );
const confirmButton = () => screen.getByRole('button', { name: 'Descartar' });

beforeEach(async () => {
  vi.clearAllMocks();
  h.preview.data = FREE;
  h.preview.error = null;
  h.preview.isError = false;
  h.mine.data = [];
  await act(() => i18next.changeLanguage('es'));
});
afterEach(async () => {
  await act(() => i18next.changeLanguage('en'));
});

describe('DiscardDraftDialog', () => {
  it('descarta con un clic cuando no se preparó nada', async () => {
    show();
    expect(screen.getByText('Todo vuelve al inventario.')).toBeInTheDocument();
    expect(screen.queryByLabelText('Motivo')).not.toBeInTheDocument();
    await userEvent.click(confirmButton());
    expect(h.mutate).toHaveBeenCalledWith({ saleId: 'sale-1' });
    expect(h.previewOptions).toHaveBeenCalledWith({ staleTime: 0, gcTime: 0 });
  });

  it('no deja confirmar mientras revisa la cuenta', () => {
    h.preview.data = undefined;
    show();
    expect(screen.getByText('Revisando la cuenta…')).toBeInTheDocument();
    expect(confirmButton()).toBeDisabled();
  });

  it('muestra el error del servidor y no deja confirmar', () => {
    h.preview.data = undefined;
    h.preview.error = serverError('SALE_DISCARD_SITE_MISMATCH');
    h.preview.isError = true;
    show();
    expect(screen.getByText(/Cambie a la sede de la cuenta/)).toBeInTheDocument();
    expect(confirmButton()).toBeDisabled();
  });

  it('lista los platos preparados y pide el motivo a quien puede descartar', async () => {
    h.preview.data = PREPARED;
    show();
    expect(screen.queryByText('Todo vuelve al inventario.')).not.toBeInTheDocument();
    expect(screen.getByTestId('discard-prepared-lines')).toHaveTextContent('1,5 × Ajiaco');
    expect(screen.queryByTestId('checkout-approval-panel')).not.toBeInTheDocument();

    const reason = screen.getByLabelText('Motivo');
    fireEvent.change(reason, { target: { value: ' x ' } });
    await userEvent.click(confirmButton());
    expect(h.mutate).not.toHaveBeenCalled();
    expect(reason).toHaveFocus();
    expect(reason).toHaveAccessibleDescription(/al menos 3 caracteres/);

    fireEvent.change(reason, { target: { value: ' Se fue sin pagar ' } });
    await userEvent.click(confirmButton());
    expect(h.mutate).toHaveBeenCalledWith({ saleId: 'sale-1', reason: 'Se fue sin pagar' });
  });

  it('avisa cuando solo se imprimió la precuenta', () => {
    h.preview.data = { ...PREPARED, preparedLines: [], precheckPrinted: true };
    show();
    expect(screen.getByText(/La precuenta ya se imprimió/)).toBeInTheDocument();
    expect(screen.queryByTestId('discard-prepared-lines')).not.toBeInTheDocument();
  });

  it('pide la aprobación una sola vez y descarta con ella', async () => {
    h.preview.data = NEEDS_APPROVAL;
    const { unmount } = show();
    expect(screen.queryByLabelText('Motivo')).not.toBeInTheDocument();
    expect(confirmButton()).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Motivo para Descartar cuenta'), {
      target: { value: 'Se fue sin pagar' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Solicitar aprobación' }));
    expect(h.request).toHaveBeenCalledWith({
      action: 'sale_discard',
      reason: 'Se fue sin pagar',
      resourceType: 'sale',
      resourceId: 'sale-1',
      summary: { label: 'VTA-1', amount: 100, currencyCode: 'COP' },
    });
    unmount();

    h.mine.data = [grant(100)];
    show();
    await userEvent.click(confirmButton());
    expect(h.mutate).toHaveBeenCalledWith({ saleId: 'sale-1', approvalRequestId: 'request-1' });
    await h.handlers.onSuccess?.();
    expect(h.invalidateMine).toHaveBeenCalled();
    expect(onDiscarded).toHaveBeenCalled();
  });

  it('no usa una aprobación dada por otro monto', () => {
    h.preview.data = NEEDS_APPROVAL;
    h.mine.data = [grant(80)];
    show();
    expect(confirmButton()).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Solicitar aprobación' })).toBeInTheDocument();
  });

  it('vuelve a leer la cuenta al pedir la aprobación y al actualizar', async () => {
    // The request is filed for the current total, which may have grown since the dialog opened.
    h.preview.data = NEEDS_APPROVAL;
    show();
    await act(async () => h.requestHandlers.onSuccess?.());
    expect(h.preview.refetch).toHaveBeenCalledTimes(1);
    await userEvent.click(screen.getByRole('button', { name: 'Actualizar' }));
    expect(h.preview.refetch).toHaveBeenCalledTimes(2);
    expect(h.mine.refetch).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['MANAGER_APPROVAL_REQUIRED', 1],
    ['MANAGER_APPROVAL_MISMATCH', 1],
    ['SALE_DISCARD_REASON_REQUIRED', 1],
    ['SALE_NOT_FOUND', 0],
  ])('tras el error %s vuelve a consultar %i veces', async (code, times) => {
    show();
    h.handlers.onError?.(serverError(code));
    await waitFor(() => expect(h.toastError).toHaveBeenCalled());
    expect(h.preview.refetch).toHaveBeenCalledTimes(times);
  });
});

it.each([
  ['es', esCommon, esSales],
  ['en', enCommon, enSales],
])('cada acción que se aprueba tiene nombre en %s', (_locale, common, sales) => {
  const actions = [...managerApprovalActionEnum].sort();
  expect(Object.keys(common.userMenu.approvals.actions).sort()).toEqual(actions);
  expect(Object.keys(sales.approval.actions).sort()).toEqual(actions);
});
