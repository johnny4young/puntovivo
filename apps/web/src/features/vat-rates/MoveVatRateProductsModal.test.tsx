import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18next from 'i18next';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import { assertNoA11yViolations } from '@/test/a11y';
import { render } from '@/test/utils';
import type { VatRate } from '@/types';
import { MoveVatRateProductsModal } from './MoveVatRateProductsModal';

const { mutate, usage } = vi.hoisted(() => ({
  mutate: vi.fn(),
  usage: vi.fn(),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), warning: vi.fn() }),
}));
vi.mock('@/hooks/useDebouncedValue', () => ({
  useDebouncedValue: (value: string) => value,
}));
vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({}),
    vatRates: {
      productUsage: { useQuery: usage },
      moveProducts: { useMutation: () => ({ mutate, isPending: false }) },
    },
  },
}));

function rate(id: string, name: string, value: number, isActive = true): VatRate {
  return {
    id,
    tenantId: 'tenant-1',
    name,
    rate: value,
    kind: 'iva',
    isActive,
    createdAt: '2026-12-27T00:00:00.000Z',
    updatedAt: '2026-12-27T00:00:00.000Z',
  };
}

const exempt = rate('exempt', 'IVA 0%', 0);
const general = rate('general', 'IVA 19%', 19);
const retired = rate('retired', 'IVA 16%', 16, false);

function product(id: string, name: string, price: number) {
  return {
    id,
    name,
    sku: id.toUpperCase(),
    price,
    isActive: true,
    categoryName: null,
    taxRate: 0,
    componentRate: 0,
  };
}

beforeAll(async () => {
  await i18next.changeLanguage('es');
});

beforeEach(() => {
  mutate.mockReset();
  usage.mockReset();
  usage.mockReturnValue({
    data: {
      total: 2,
      matching: 2,
      outdated: 0,
      items: [product('phone', 'Celular', 1_190_000), product('rice', 'Arroz', 5_000)],
    },
    isLoading: false,
    error: null,
  });
});

function renderModal() {
  return render(
    <MoveVatRateProductsModal
      from={exempt}
      vatRates={[exempt, general, retired]}
      onClose={vi.fn()}
    />
  );
}

describe('MoveVatRateProductsModal', () => {
  it('shows the effect on the price before moving only the selected products', async () => {
    const user = userEvent.setup();
    const { container } = renderModal();
    const target = await screen.findByLabelText('Nueva tarifa');

    // Neither the current rate nor an inactive one can receive products.
    expect(
      within(target)
        .getAllByRole('option')
        .map(option => option.textContent)
    ).toEqual(['Seleccione la nueva tarifa', 'IVA 19% (19%)']);
    expect(screen.getByRole('button', { name: 'Cambiar 0 productos' })).toBeDisabled();

    await user.selectOptions(target, 'general');
    const row = screen.getByTestId('vat-rate-impact-PHONE');
    expect(row).toHaveTextContent('0% → 19%');
    expect(row).toHaveTextContent(/1[.,]000[.,]000/);
    expect(row).toHaveTextContent(/1[.,]416[.,]100/);

    await user.click(screen.getByLabelText('Seleccionar Celular'));
    await assertNoA11yViolations(container);
    await user.click(screen.getByRole('button', { name: 'Cambiar 1 producto' }));
    expect(mutate).toHaveBeenCalledExactlyOnceWith({
      fromVatRateId: 'exempt',
      toVatRateId: 'general',
      productIds: ['phone'],
    });
  });

  it('selects the whole list and clears it again', async () => {
    const user = userEvent.setup();
    renderModal();
    const all = await screen.findByLabelText('Seleccionar todos los productos de la lista');

    await user.click(all);
    expect(screen.getByRole('button', { name: 'Cambiar 2 productos' })).toBeInTheDocument();
    await user.click(all);
    expect(screen.getByRole('button', { name: 'Cambiar 0 productos' })).toBeDisabled();
  });

  it('offers to retry when the products cannot be loaded', async () => {
    const user = userEvent.setup();
    const refetch = vi.fn();
    usage.mockReturnValue({ data: undefined, isLoading: false, error: new Error('x'), refetch });
    renderModal();

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'No se pudieron cargar los productos de esta tarifa.'
    );
    await user.click(screen.getByRole('button', { name: 'Reintentar' }));
    expect(refetch).toHaveBeenCalledOnce();
  });
});
