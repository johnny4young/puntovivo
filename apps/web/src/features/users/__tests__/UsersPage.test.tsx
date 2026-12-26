import { act, fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';

const policyError = Object.assign(
  new Error('Password does not meet security requirements: Password must be at least 8 characters'),
  { data: { errorCode: 'AUTH_PASSWORD_POLICY' } }
);
const toastMocks = {
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
  warning: vi.fn(),
};
const idleMutation = {
  mutate: vi.fn(),
  mutateAsync: vi.fn(),
  isPending: false,
  error: null,
  reset: vi.fn(),
};
let updateOptions: {
  onSuccess?: (
    data: { name?: string; openShift: Record<string, unknown> | null },
    variables: { id: string; isActive?: boolean }
  ) => Promise<void> | void;
} | null = null;
const closeShiftMutate = vi.fn();
let usersItems: Array<Record<string, unknown>> = [];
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
  useToast: () => toastMocks,
}));

vi.mock('@/features/locale/LocaleProvider', () => ({
  useResolvedLocale: () => ({ timezone: 'America/Bogota' }),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: { id: 'admin-1', role: 'admin', email: 'admin@example.com' },
    tenant: null,
    logout: vi.fn(),
  }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    path: string,
    options?: {
      onSuccess?: (
        data: { openShift: Record<string, unknown> | null },
        variables: { id: string; isActive?: boolean }
      ) => Promise<void> | void;
    }
  ) => {
    if (path === 'users.update') {
      updateOptions = options ?? null;
      return idleMutation;
    }
    if (path === 'employeeShifts.closeForEmployee') {
      return { ...idleMutation, mutate: closeShiftMutate };
    }
    return idleMutation;
  },
}));

vi.mock('../RolePermissionAudit', () => ({ RolePermissionAudit: () => null }));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      users: { list: { invalidate: vi.fn() } },
      auth: { recoveryCodeStatus: { invalidate: vi.fn() } },
      employeeShifts: { attendance: { list: { invalidate: vi.fn() } } },
      workforce: { payroll: { runs: { preparation: { invalidate: vi.fn() } } } },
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
            items: usersItems,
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
    vi.clearAllMocks();
    updateOptions = null;
    usersItems = [
      {
        id: 'cashier-1',
        name: 'Ana Caja',
        email: 'ana@example.com',
        role: 'cashier',
        isActive: true,
        hasPin: false,
        openShift: null,
      },
    ];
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

  it('avisa sobre un turno abierto al desactivar un usuario y abre el modal de cierre solo cuando no hay caja abierta', async () => {
    usersItems = [
      {
        id: 'cashier-1',
        name: 'Ana Caja',
        email: 'ana@example.com',
        role: 'cashier',
        isActive: true,
        hasPin: false,
        openShift: {
          id: 'shift-1',
          siteId: 'site-1',
          siteName: 'Sede Centro',
          clockedInAt: '2026-08-10T13:00:00.000Z',
          hasOpenBreak: false,
          openBreakStartedAt: null,
          hasOpenCashSession: false,
          earliestLegalCloseAt: '2026-08-10T13:00:00.001Z',
        },
      },
    ];

    render(<UsersPage />);
    fireEvent.click(screen.getByRole('button', { name: 'Editar a Ana Caja' }));
    fireEvent.click(await screen.findByLabelText('Usuario activo'));

    expect(await screen.findByTestId('users-open-shift-warning')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cerrar turno' })).toBeEnabled();

    // onSuccess con openShift sin caja abierta -> toast de advertencia y abre modal de cierre
    await act(async () => {
      await updateOptions?.onSuccess?.(
        { openShift: usersItems[0]!.openShift as Record<string, unknown> },
        { id: 'cashier-1', isActive: false }
      );
    });
    expect(toastMocks.warning).toHaveBeenCalled();
    expect(await screen.findByText(/Cerrar turno · Ana Caja/)).toBeInTheDocument();
  });

  it('avisa antes de guardar y solo emite toast cuando el usuario desactivado tiene caja abierta', async () => {
    usersItems = [
      {
        id: 'cashier-1',
        name: 'Ana Caja',
        email: 'ana@example.com',
        role: 'cashier',
        isActive: true,
        hasPin: false,
        openShift: {
          id: 'shift-1',
          siteId: 'site-1',
          siteName: 'Sede Centro',
          clockedInAt: '2026-08-10T13:00:00.000Z',
          hasOpenBreak: false,
          openBreakStartedAt: null,
          hasOpenCashSession: true,
          earliestLegalCloseAt: '2026-08-10T13:00:00.001Z',
        },
      },
    ];

    render(<UsersPage />);
    fireEvent.click(screen.getByRole('button', { name: 'Editar a Ana Caja' }));
    fireEvent.click(await screen.findByLabelText('Usuario activo'));

    expect(await screen.findByTestId('users-open-shift-warning')).toHaveTextContent(
      /caja abierta/i
    );
    expect(screen.queryByRole('button', { name: 'Cerrar turno' })).not.toBeInTheDocument();

    await act(async () => {
      await updateOptions?.onSuccess?.(
        { openShift: usersItems[0]!.openShift as Record<string, unknown> },
        { id: 'cashier-1', isActive: false }
      );
    });
    expect(toastMocks.warning).toHaveBeenCalled();
    expect(screen.queryByText(/Cerrar turno · Ana Caja/)).not.toBeInTheDocument();
  });

  it('no dispara aviso de desactivacion ni abre el modal al editar un usuario ya inactivo con turno abierto', async () => {
    usersItems = [
      {
        id: 'cashier-1',
        name: 'Ana Caja',
        email: 'ana@example.com',
        role: 'cashier',
        isActive: false,
        hasPin: false,
        openShift: {
          id: 'shift-1',
          siteId: 'site-1',
          siteName: 'Sede Centro',
          clockedInAt: '2026-08-10T13:00:00.000Z',
          hasOpenBreak: false,
          openBreakStartedAt: null,
          hasOpenCashSession: false,
          earliestLegalCloseAt: '2026-08-10T13:00:00.001Z',
        },
      },
    ];

    render(<UsersPage />);

    await act(async () => {
      await updateOptions?.onSuccess?.(
        { name: 'Ana Editada', openShift: usersItems[0]!.openShift as Record<string, unknown> },
        { id: 'cashier-1', isActive: false }
      );
    });

    expect(toastMocks.success).toHaveBeenCalled();
    expect(toastMocks.warning).not.toHaveBeenCalled();
    expect(screen.queryByText(/Cerrar turno ·/)).not.toBeInTheDocument();
  });

  it('usa el nombre actualizado devuelto por el servidor al abrir el modal tras desactivar y renombrar', async () => {
    usersItems = [
      {
        id: 'cashier-1',
        name: 'Ana Caja',
        email: 'ana@example.com',
        role: 'cashier',
        isActive: true,
        hasPin: false,
        openShift: {
          id: 'shift-1',
          siteId: 'site-1',
          siteName: 'Sede Centro',
          clockedInAt: '2026-08-10T13:00:00.000Z',
          hasOpenBreak: false,
          openBreakStartedAt: null,
          hasOpenCashSession: false,
          earliestLegalCloseAt: '2026-08-10T13:00:00.001Z',
        },
      },
    ];

    render(<UsersPage />);

    await act(async () => {
      await updateOptions?.onSuccess?.(
        { name: 'Ana Renombrada', openShift: usersItems[0]!.openShift as Record<string, unknown> },
        { id: 'cashier-1', isActive: false }
      );
    });

    expect(toastMocks.warning).toHaveBeenCalled();
    expect(await screen.findByText(/Cerrar turno · Ana Renombrada/)).toBeInTheDocument();
  });
});
