import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen } from '@testing-library/react';
import i18n from '@/i18n';
import { render } from '@/test/utils';

const mocks = vi.hoisted(() => ({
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
    },
    isLoading: false,
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ auth: { recoveryCodeStatus: { invalidate: vi.fn() } } }),
    auth: {
      recoveryCodeStatus: { useQuery: () => mocks.status },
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
    },
    isLoading: false,
  };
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
