import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen } from '@testing-library/react';
import i18n from '@/i18n';
import { render } from '@/test/utils';

const mocks = vi.hoisted(() => ({
  role: 'admin' as 'admin' | 'cashier',
  status: {
    data: {
      configured: true,
      confirmed: true,
      remainingCount: 5,
      batchSize: 5,
      createdAt: '2026-12-01T00:00:00.000Z',
      confirmedAt: '2026-12-01T00:00:00.000Z',
      activeAdminCount: 1,
      activeUserCount: 2,
    },
  },
}));

vi.mock('./AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'u1', email: 'owner@example.com', role: mocks.role } }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ auth: { recoveryCodeStatus: { invalidate: vi.fn() } } }),
    auth: {
      recoveryCodeStatus: { useQuery: () => mocks.status },
      generateRecoveryCode: {
        useMutation: () => ({ mutateAsync: vi.fn(), isPending: false, error: null }),
      },
    },
  },
}));

import { RecoveryCodesBanner } from './RecoveryCodesBanner';

beforeEach(async () => {
  await i18n.changeLanguage('es');
  mocks.role = 'admin';
  mocks.status = {
    data: {
      configured: true,
      confirmed: true,
      remainingCount: 5,
      batchSize: 5,
      createdAt: '2026-12-01T00:00:00.000Z',
      confirmedAt: '2026-12-01T00:00:00.000Z',
      activeAdminCount: 1,
      activeUserCount: 2,
    },
  };
});

describe('RecoveryCodesBanner', () => {
  it('stays hidden when the admin has healthy confirmed codes or during a single-user trial', () => {
    const { rerender } = render(<RecoveryCodesBanner />);
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();

    mocks.status = {
      data: { ...mocks.status.data, confirmed: false, activeUserCount: 1 },
    };
    rerender(<RecoveryCodesBanner />);
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();
  });

  it('shows when multi-user is active without confirmed codes or when remaining count is <= 1', () => {
    mocks.status = {
      data: { ...mocks.status.data, confirmed: false, activeUserCount: 2 },
    };
    const { rerender } = render(<RecoveryCodesBanner />);
    expect(screen.getByTestId('recovery-codes-banner')).toHaveTextContent(
      /varios usuarios y su cuenta aún no tiene códigos/
    );

    mocks.status = {
      data: { ...mocks.status.data, confirmed: true, remainingCount: 1, activeUserCount: 2 },
    };
    rerender(<RecoveryCodesBanner />);
    expect(screen.getByTestId('recovery-codes-banner')).toHaveTextContent(
      /Solo le queda 1 código de recuperación/
    );

    mocks.status = {
      data: {
        ...mocks.status.data,
        configured: false,
        confirmed: false,
        remainingCount: 0,
        activeUserCount: 2,
      },
    };
    rerender(<RecoveryCodesBanner />);
    expect(screen.getByTestId('recovery-codes-banner')).toHaveTextContent(
      /No le quedan códigos de recuperación disponibles/
    );
  });

  it('never renders for non-admin staff', () => {
    mocks.role = 'cashier';
    mocks.status = {
      data: { ...mocks.status.data, confirmed: false, remainingCount: 0, activeUserCount: 2 },
    };
    render(<RecoveryCodesBanner />);
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();
  });
});
