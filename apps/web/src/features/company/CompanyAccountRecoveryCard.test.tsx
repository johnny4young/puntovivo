import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import i18n from '@/i18n';
import { render } from '@/test/utils';
import { __resetRuntimeConfigCacheForTests } from '@/lib/runtimeConfigClient';

const mocks = vi.hoisted(() => ({
  updatePolicyMutate: vi.fn(),
  invalidateStatus: vi.fn(),
  confirm: { mutate: vi.fn(), mutateAsync: vi.fn(), isPending: false, isError: false },
  status: {
    data: {
      configured: true,
      confirmed: true,
      remainingCount: 4,
      batchSize: 5,
      createdAt: '2026-12-01T00:00:00.000Z',
      confirmedAt: '2026-12-01T00:00:00.000Z',
      activeAdminCount: 1,
      activeUserCount: 2,
      emergencyRecoveryNotices: [] as Array<{ at: string; email: string; self: boolean }>,
      allowOsAuth: false,
    },
    isLoading: false,
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ auth: { recoveryCodeStatus: { invalidate: mocks.invalidateStatus } } }),
    auth: {
      recoveryCodeStatus: { useQuery: () => mocks.status },
      updateAccountRecoveryPolicy: {
        useMutation: (opts?: { onSuccess?: () => void }) => ({
          mutate: (input: unknown) => {
            mocks.updatePolicyMutate(input);
            opts?.onSuccess?.();
          },
          isPending: false,
        }),
      },
      generateRecoveryCode: {
        useMutation: () => ({ mutateAsync: vi.fn(), isPending: false, error: null }),
      },
      confirmRecoveryCodes: { useMutation: () => mocks.confirm },
    },
  },
}));

import { CompanyAccountRecoveryCard } from './CompanyAccountRecoveryCard';

beforeEach(async () => {
  await i18n.changeLanguage('es');
  mocks.updatePolicyMutate.mockReset();
  mocks.invalidateStatus.mockReset();
  mocks.confirm.mutate.mockReset();
  mocks.status = {
    data: {
      configured: true,
      confirmed: true,
      remainingCount: 4,
      batchSize: 5,
      createdAt: '2026-12-01T00:00:00.000Z',
      confirmedAt: '2026-12-01T00:00:00.000Z',
      activeAdminCount: 1,
      activeUserCount: 2,
      emergencyRecoveryNotices: [],
      allowOsAuth: false,
    },
    isLoading: false,
  };
});

afterEach(() => {
  delete window.api;
  __resetRuntimeConfigCacheForTests();
});

describe('CompanyAccountRecoveryCard', () => {
  it('shows remaining recovery codes and backup-admin recommendation when only 1 admin exists', () => {
    render(<CompanyAccountRecoveryCard />);
    expect(screen.getByTestId('company-account-recovery-codes-badge')).toHaveTextContent(
      '4 de 5 activos'
    );
    expect(screen.getByTestId('company-account-recovery-admins-badge')).toHaveTextContent(
      '1 activo'
    );
    expect(screen.getByRole('link', { name: 'Ir a usuarios' })).toHaveAttribute('href', '/users');
    // OS auth is unavailable outside Puntovivo Desktop.
    expect(screen.getByTestId('company-os-auth-status-badge')).toHaveTextContent('No disponible');
    expect(screen.getByTestId('company-os-auth-enable')).toBeDisabled();
  });

  it('lets desktop admins enable OS auth with current password confirmation and disable it cleanly', async () => {
    Object.defineProperty(window, 'api', {
      configurable: true,
      value: {
        session: {
          ownerRecovery: {
            status: vi.fn(async () => ({
              available: false,
              mode: 'none',
              osAuthSupported: true,
              osAuthEnabled: false,
            })),
            recover: vi.fn(),
          },
        },
      },
    });
    __resetRuntimeConfigCacheForTests();

    const { rerender } = render(<CompanyAccountRecoveryCard />);
    await waitFor(() => expect(screen.getByTestId('company-os-auth-enable')).not.toBeDisabled());
    expect(screen.getByTestId('company-os-auth-status-badge')).toHaveTextContent('Desactivada');
    expect(
      screen.getByText(/conozca el PIN de Windows o la contraseña del Mac de este equipo/)
    ).toHaveTextContent(/no se comparte con los cajeros/);

    const testInput = 'fixture-pass-1234';
    fireEvent.click(screen.getByTestId('company-os-auth-enable'));
    fireEvent.change(screen.getByLabelText('Confirme su contraseña actual'), {
      target: { value: testInput },
    });
    fireEvent.click(screen.getByTestId('company-os-auth-confirm-submit'));

    expect(mocks.updatePolicyMutate).toHaveBeenCalledWith({
      allowOsAuth: true,
      currentPassword: testInput,
    });

    mocks.status = { ...mocks.status, data: { ...mocks.status.data, allowOsAuth: true } };
    rerender(<CompanyAccountRecoveryCard />);
    expect(screen.getByTestId('company-os-auth-status-badge')).toHaveTextContent('Activada');

    fireEvent.click(screen.getByTestId('company-os-auth-disable'));
    expect(mocks.updatePolicyMutate).toHaveBeenLastCalledWith({ allowOsAuth: false });
  });

  it('shows healthy backup-admin copy once 2 or more admins are active', () => {
    mocks.status = {
      ...mocks.status,
      data: { ...mocks.status.data, activeAdminCount: 2 },
    };
    render(<CompanyAccountRecoveryCard />);
    expect(screen.getByTestId('company-account-recovery-admins-badge')).toHaveTextContent(
      '2 activos'
    );
    expect(screen.queryByRole('link', { name: 'Ir a usuarios' })).not.toBeInTheDocument();
  });

  it('distinguishes exhausted codes from unconfirmed codes', () => {
    mocks.status = {
      ...mocks.status,
      data: { ...mocks.status.data, configured: false, confirmed: false, remainingCount: 0 },
    };
    const { rerender } = render(<CompanyAccountRecoveryCard />);
    expect(screen.getByTestId('company-account-recovery-codes-badge')).toHaveTextContent(
      'Sin códigos'
    );

    mocks.status = {
      ...mocks.status,
      data: { ...mocks.status.data, configured: true, confirmed: false, remainingCount: 5 },
    };
    rerender(<CompanyAccountRecoveryCard />);
    expect(screen.getByTestId('company-account-recovery-codes-badge')).toHaveTextContent(
      'Sin confirmar'
    );
  });

  it('offers to confirm an unconfirmed batch and hides the action once confirmed', () => {
    mocks.status = {
      ...mocks.status,
      data: { ...mocks.status.data, confirmed: false, confirmedAt: null as unknown as string },
    };
    const { rerender } = render(<CompanyAccountRecoveryCard />);
    fireEvent.click(screen.getByTestId('company-account-recovery-confirm'));
    expect(mocks.confirm.mutate).toHaveBeenCalledOnce();

    mocks.status = {
      ...mocks.status,
      data: { ...mocks.status.data, confirmed: true },
    };
    rerender(<CompanyAccountRecoveryCard />);
    expect(screen.queryByTestId('company-account-recovery-confirm')).not.toBeInTheDocument();
  });
});
