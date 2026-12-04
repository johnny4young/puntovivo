import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';

const policyError = Object.assign(
  new Error('Password does not meet security requirements: Password must be at least 8 characters'),
  { data: { errorCode: 'AUTH_PASSWORD_POLICY' } }
);
const idleMutation = { mutate: vi.fn(), mutateAsync: vi.fn(), isPending: false, error: null };
let recoveryStatusData = {
  configured: true,
  confirmed: true,
  remainingCount: 5,
  batchSize: 5,
  createdAt: '2026-12-01T00:00:00.000Z',
  confirmedAt: '2026-12-01T00:00:00.000Z',
  activeAdminCount: 1,
  activeUserCount: 2,
};

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() }),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: { id: 'admin-1', role: 'admin', email: 'admin@example.com' },
    tenant: null,
    logout: vi.fn(),
  }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: () => idleMutation,
}));

vi.mock('../RolePermissionAudit', () => ({ RolePermissionAudit: () => null }));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      users: { list: { invalidate: vi.fn() } },
      auth: { recoveryCodeStatus: { invalidate: vi.fn() } },
    }),
    auth: {
      recoveryCodeStatus: {
        useQuery: () => ({ data: recoveryStatusData, isLoading: false, error: null }),
      },
      generateRecoveryCode: {
        useMutation: () => idleMutation,
      },
      confirmRecoveryCodes: {
        useMutation: () => idleMutation,
      },
    },
    users: {
      list: {
        useQuery: () => ({
          data: {
            items: [
              {
                id: 'cashier-1',
                name: 'Ana Caja',
                email: 'ana@example.com',
                role: 'cashier',
                isActive: true,
                hasPin: false,
              },
            ],
          },
          isLoading: false,
          error: null,
        }),
      },
      resetPassword: {
        useMutation: () => ({ ...idleMutation, error: policyError }),
      },
    },
  },
}));

import { UsersPage } from '../UsersPage';

describe('UsersPage', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('es');
    recoveryStatusData = {
      configured: true,
      confirmed: true,
      remainingCount: 5,
      batchSize: 5,
      createdAt: '2026-12-01T00:00:00.000Z',
      confirmedAt: '2026-12-01T00:00:00.000Z',
      activeAdminCount: 1,
      activeUserCount: 2,
    };
  });

  it('shows a password policy rejection in the operator language', async () => {
    render(<UsersPage />);

    fireEvent.click(screen.getByRole('button', { name: 'Restablecer la contraseña de Ana Caja' }));

    expect(
      await screen.findByText(
        'Su nueva contraseña no cumple con la política de seguridad del negocio.'
      )
    ).toBeInTheDocument();
    expect(screen.queryByText(/Password does not meet/)).not.toBeInTheDocument();
  });

  it('blocks creating the first staff account until recovery codes are confirmed, while allowing a backup admin', async () => {
    recoveryStatusData = {
      ...recoveryStatusData,
      configured: true,
      confirmed: false,
      activeAdminCount: 1,
      activeUserCount: 1,
    };
    render(<UsersPage />);

    fireEvent.click(screen.getByRole('button', { name: 'Agregar usuario' }));
    expect(await screen.findByTestId('users-recovery-guardrail')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Crear usuario' })).toBeDisabled();

    fireEvent.change(screen.getByLabelText('Rol'), { target: { value: 'admin' } });
    expect(screen.queryByTestId('users-recovery-guardrail')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Crear usuario' })).toBeEnabled();
  });

  it('does not re-gate creating more staff once staff exist, matching the server', async () => {
    recoveryStatusData = {
      ...recoveryStatusData,
      confirmed: false,
      activeAdminCount: 1,
      activeUserCount: 2,
    };
    render(<UsersPage />);

    // Creating more staff is not re-gated once staff exist; only activations are.
    fireEvent.click(screen.getByRole('button', { name: 'Agregar usuario' }));
    await screen.findByLabelText('Rol');
    expect(screen.queryByTestId('users-recovery-guardrail')).not.toBeInTheDocument();
  });

  it('keeps the typed form values while the recovery codes modal is open', async () => {
    recoveryStatusData = {
      ...recoveryStatusData,
      confirmed: false,
      activeAdminCount: 1,
      activeUserCount: 1,
    };
    render(<UsersPage />);

    fireEvent.click(screen.getByRole('button', { name: 'Agregar usuario' }));
    fireEvent.change(await screen.findByLabelText('Nombre'), { target: { value: 'Nueva Cajera' } });
    fireEvent.click(screen.getByTestId('users-recovery-guardrail-action'));

    expect(await screen.findByLabelText('Contraseña actual')).toBeInTheDocument();
    expect(screen.queryByLabelText('Nombre')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancelar' }));

    expect(await screen.findByLabelText('Nombre')).toHaveValue('Nueva Cajera');
  });
});
