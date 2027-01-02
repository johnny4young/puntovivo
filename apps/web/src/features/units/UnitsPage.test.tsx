import { act, screen, waitFor, within } from '@testing-library/react';
import i18next from 'i18next';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';

import { __localeStoreForTests } from '@/features/locale/LocaleProvider';
import { render } from '@/test/utils';
import type { Unit } from '@/types';

const { useAuthMock, listItemsRef, updateMutateAsyncMock } = vi.hoisted(() => ({
  useAuthMock: vi.fn(),
  listItemsRef: { current: [] as Unit[] },
  updateMutateAsyncMock: vi.fn(),
}));

vi.mock('@/features/auth/AuthProvider', () => ({ useAuth: useAuthMock }));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() }),
}));

const conflict = {
  data: {
    errorCode: 'UNIT_ABBREVIATION_CONFLICT',
    errorDetails: { abbreviation: 'UND' },
  },
  message: 'A unit with this abbreviation already exists',
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ units: { list: { invalidate: vi.fn() } } }),
    units: {
      list: {
        useQuery: () => ({
          data: { items: listItemsRef.current },
          isLoading: false,
          error: null,
          refetch: vi.fn(),
        }),
      },
      create: {
        useMutation: () => ({
          mutateAsync: vi.fn(),
          isPending: false,
          error: conflict,
          reset: vi.fn(),
        }),
      },
      update: {
        useMutation: () => ({
          mutateAsync: updateMutateAsyncMock,
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
      delete: {
        useMutation: () => ({
          mutate: vi.fn(),
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
    },
  },
}));

import { UnitsPage } from './UnitsPage';

const defaultLocaleState = __localeStoreForTests.getState();

const legacyPoundUnit: Unit = {
  id: 'unit-lb-legacy',
  tenantId: 'tenant-1',
  name: 'Libra',
  abbreviation: 'LB',
  dimension: 'mass',
  standardCode: 'LBR',
  referenceFactor: 453.59237,
  isActive: true,
  createdAt: '2026-07-31T00:00:00.000Z',
  updatedAt: '2026-07-31T00:00:00.000Z',
};

beforeAll(async () => {
  useAuthMock.mockReturnValue({ user: { id: 'admin-1', role: 'admin' } });
  await i18next.changeLanguage('es');
});

afterEach(() => {
  listItemsRef.current = [];
  updateMutateAsyncMock.mockReset();
  useAuthMock.mockReturnValue({ user: { id: 'admin-1', role: 'admin' } });
  act(() => {
    __localeStoreForTests.setState(defaultLocaleState);
  });
});

afterAll(async () => {
  await i18next.changeLanguage('en');
});

describe('UnitsPage mutation errors', () => {
  it('renders the localized unit conflict instead of the internal tRPC message', async () => {
    const user = userEvent.setup();
    render(<UnitsPage />);

    await user.click(screen.getByRole('button', { name: 'Agregar unidad' }));

    expect(
      await screen.findByText(
        'Ya existe una unidad con la abreviatura UND. Edite la unidad existente.'
      )
    ).toBeVisible();
    expect(
      screen.queryByText('A unit with this abbreviation already exists')
    ).not.toBeInTheDocument();
  });

  it('muestra aviso para libra heredada en CO/respaldo COP, exige confirmación antes de mutar y actualiza a 500 g', async () => {
    const user = userEvent.setup();
    listItemsRef.current = [legacyPoundUnit];
    updateMutateAsyncMock.mockResolvedValue({
      ...legacyPoundUnit,
      referenceFactor: 500,
      standardCode: null,
    });
    act(() => {
      __localeStoreForTests.setState({
        resolved: {
          ...defaultLocaleState.resolved,
          locale: 'es-CO',
          countryCode: 'CO',
          currency: 'COP',
          isFallback: false,
        },
      });
    });

    render(<UnitsPage />);

    expect(
      screen.getByText(/Libra \(LB\) está configurada con la libra inglesa de 453,592 g/)
    ).toBeVisible();
    expect(screen.getByText('(453,592 g)')).toBeVisible();
    expect(updateMutateAsyncMock).not.toHaveBeenCalled();

    await user.click(screen.getByRole('button', { name: /Actualizar a 500 g/i }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText(/KGM/)).toBeVisible();

    // Cancelar no muta
    await user.click(within(dialog).getByRole('button', { name: /Cancelar/i }));
    expect(updateMutateAsyncMock).not.toHaveBeenCalled();

    // Confirmar envía el payload esperado
    await user.click(screen.getByRole('button', { name: /Actualizar a 500 g/i }));
    const confirmDialog = screen.getByRole('dialog');
    await user.click(within(confirmDialog).getByRole('button', { name: /Actualizar a 500 g/i }));

    await waitFor(() =>
      expect(updateMutateAsyncMock).toHaveBeenCalledWith({
        id: legacyPoundUnit.id,
        dimension: 'mass',
        referenceFactor: 500,
        standardCode: null,
      })
    );
  });

  it('permite mantener la libra en 453,592 g renombrándola a Libra inglesa (LBI) y muestra conflicto si LBI ya existe', async () => {
    const user = userEvent.setup();
    listItemsRef.current = [legacyPoundUnit];
    act(() => {
      __localeStoreForTests.setState({
        resolved: {
          ...defaultLocaleState.resolved,
          locale: 'es-CO',
          countryCode: 'US',
          currency: 'COP',
          isFallback: true,
        },
      });
    });

    updateMutateAsyncMock.mockRejectedValueOnce({
      data: {
        errorCode: 'UNIT_ABBREVIATION_CONFLICT',
        errorDetails: { abbreviation: 'LBI' },
      },
      message: 'A unit with this abbreviation already exists',
    });

    render(<UnitsPage />);

    await user.click(screen.getByRole('button', { name: /Mantener en 453,592 g/i }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: /Mantener en 453,592 g/i }));

    await waitFor(() =>
      expect(updateMutateAsyncMock).toHaveBeenCalledWith({
        id: legacyPoundUnit.id,
        name: 'Libra inglesa',
        abbreviation: 'LBI',
        dimension: 'mass',
        referenceFactor: 453.59237,
        standardCode: 'LBR',
      })
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/LBI/);
  });

  it('oculta el aviso de libra en México y US explícito, y oculta botones de mutación a no administradores', () => {
    listItemsRef.current = [legacyPoundUnit];

    act(() => {
      __localeStoreForTests.setState({
        resolved: {
          ...defaultLocaleState.resolved,
          locale: 'es-MX',
          countryCode: 'MX',
          currency: 'MXN',
          isFallback: false,
        },
      });
    });
    const { unmount } = render(<UnitsPage />);
    expect(screen.queryByRole('button', { name: /Actualizar a 500 g/i })).not.toBeInTheDocument();
    unmount();

    // No administrador en CO ve el aviso informativo sin botones de acción
    useAuthMock.mockReturnValue({ user: { id: 'cashier-1', role: 'cashier' } });
    act(() => {
      __localeStoreForTests.setState({
        resolved: {
          ...defaultLocaleState.resolved,
          locale: 'es-CO',
          countryCode: 'CO',
          currency: 'COP',
          isFallback: false,
        },
      });
    });
    render(<UnitsPage />);
    expect(screen.getByText(/500 g/)).toBeVisible();
    expect(screen.queryByRole('button', { name: /Actualizar a 500 g/i })).not.toBeInTheDocument();
  });

  it('usa título neutro cuando referenceFactor es nulo y usa English pound al mantener en inglés', async () => {
    const user = userEvent.setup();
    const nullFactorLb: Unit = {
      ...legacyPoundUnit,
      id: 'unit-lb-null',
      dimension: null,
      standardCode: null,
      referenceFactor: null,
    };
    listItemsRef.current = [nullFactorLb];
    act(() => {
      __localeStoreForTests.setState({
        resolved: {
          ...defaultLocaleState.resolved,
          locale: 'es-CO',
          countryCode: 'CO',
          currency: 'COP',
          isFallback: false,
        },
      });
    });

    const { unmount } = render(<UnitsPage />);
    expect(screen.getByText(/aún no tiene equivalencia de 500 g/i)).toBeVisible();
    expect(
      screen.queryByText(/está configurada con la libra inglesa de 453,592 g/i)
    ).not.toBeInTheDocument();
    unmount();

    await i18next.changeLanguage('en');
    let unmountEn: (() => void) | undefined;
    try {
      listItemsRef.current = [legacyPoundUnit];
      updateMutateAsyncMock.mockResolvedValue({
        ...legacyPoundUnit,
        name: 'English pound',
        abbreviation: 'LBI',
      });
      const rendered = render(<UnitsPage />);
      unmountEn = rendered.unmount;
      await user.click(screen.getByRole('button', { name: /Keep at 453\.592 g/i }));
      const dialog = screen.getByRole('dialog');
      await user.click(within(dialog).getByRole('button', { name: /Keep at 453\.592 g/i }));
      await waitFor(() =>
        expect(updateMutateAsyncMock).toHaveBeenCalledWith({
          id: legacyPoundUnit.id,
          name: 'English pound',
          abbreviation: 'LBI',
          dimension: 'mass',
          referenceFactor: 453.59237,
          standardCode: 'LBR',
        })
      );
    } finally {
      unmountEn?.();
      await i18next.changeLanguage('es');
    }
  });
});
