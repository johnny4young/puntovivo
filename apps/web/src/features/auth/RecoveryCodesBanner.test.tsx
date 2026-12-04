import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, screen } from '@testing-library/react';
import i18n from '@/i18n';
import { render } from '@/test/utils';

const mocks = vi.hoisted(() => ({
  role: 'admin' as 'admin' | 'cashier',
  acknowledgeMutate: vi.fn(),
  invalidateStatus: vi.fn(),
  confirm: { mutate: vi.fn(), mutateAsync: vi.fn(), isPending: false, isError: false },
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
      emergencyRecoveryNotices: [] as Array<{
        at: string;
        email: string;
        self: boolean;
        method: 'emergency_code' | 'os_auth';
        recoveredUserId: string;
      }>,
    },
  },
}));

vi.mock('./AuthProvider', () => ({
  useAuth: () => ({ user: { id: 'u1', email: 'owner@example.com', role: mocks.role } }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({ auth: { recoveryCodeStatus: { invalidate: mocks.invalidateStatus } } }),
    auth: {
      recoveryCodeStatus: { useQuery: () => mocks.status },
      acknowledgeEmergencyRecovery: {
        useMutation: (opts?: { onSuccess?: () => void }) => ({
          mutate: (input: unknown) => {
            mocks.acknowledgeMutate(input);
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

import { RecoveryCodesBanner } from './RecoveryCodesBanner';

beforeEach(async () => {
  await i18n.changeLanguage('es');
  window.localStorage.clear();
  mocks.confirm.mutate.mockReset();
  mocks.role = 'admin';
  mocks.acknowledgeMutate.mockReset();
  mocks.invalidateStatus.mockReset();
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
      emergencyRecoveryNotices: [],
    },
  };
});

describe('RecoveryCodesBanner', () => {
  it('stays hidden when the admin has healthy confirmed codes or during a single-user trial', () => {
    const { rerender } = render(<RecoveryCodesBanner />);
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();
    expect(screen.queryByTestId('emergency-recovery-notice-banner')).not.toBeInTheDocument();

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

  it('renders and acknowledges the post-login emergency recovery notice banner', () => {
    mocks.status = {
      data: {
        ...mocks.status.data,
        emergencyRecoveryNotices: [
          {
            at: '2026-12-03T15:30:00.000Z',
            email: 'owner@example.com',
            self: true,
            method: 'emergency_code',
            recoveredUserId: 'u1',
          },
        ],
      },
    };
    render(<RecoveryCodesBanner />);
    const notice = screen.getByTestId('emergency-recovery-notice-banner');
    expect(notice).toHaveTextContent(/código de emergencia local/);
    expect(screen.getByTestId('emergency-recovery-notice-audit-link')).toHaveAttribute(
      'href',
      '/audit-logs'
    );

    fireEvent.click(screen.getByTestId('emergency-recovery-notice-acknowledge'));
    expect(mocks.acknowledgeMutate).toHaveBeenCalledWith({
      notices: [{ recoveredUserId: 'u1', at: '2026-12-03T15:30:00.000Z' }],
    });
    expect(mocks.invalidateStatus).toHaveBeenCalledTimes(1);
  });

  it('names the recovered account and uses a warning icon for other admins', () => {
    mocks.status = {
      data: {
        ...mocks.status.data,
        emergencyRecoveryNotices: [
          {
            at: '2026-12-03T15:30:00.000Z',
            email: 'owner@example.com',
            self: false,
            method: 'emergency_code',
            recoveredUserId: 'u1',
          },
        ],
      },
    };
    render(<RecoveryCodesBanner />);
    const notice = screen.getByTestId('emergency-recovery-notice-banner');
    expect(notice).toHaveTextContent(
      /La contraseña de administrador de owner@example.com fue restablecida/
    );
    expect(notice.querySelector('svg')).toHaveClass('lucide-shield-alert');
  });

  it('names Touch ID or Windows Hello when the reset used OS authentication', () => {
    mocks.status = {
      data: {
        ...mocks.status.data,
        emergencyRecoveryNotices: [
          {
            at: '2026-12-03T15:30:00.000Z',
            email: 'owner@example.com',
            self: false,
            method: 'os_auth',
            recoveredUserId: 'u1',
          },
        ],
      },
    };
    render(<RecoveryCodesBanner />);
    const notice = screen.getByTestId('emergency-recovery-notice-banner');
    expect(notice).toHaveTextContent(
      /La contraseña de administrador de owner@example.com fue restablecida en un equipo con Touch ID o Windows Hello/
    );
    expect(notice).not.toHaveTextContent(/código de emergencia/);
  });

  it('lists every pending recovery and acknowledges all of them together', () => {
    mocks.status = {
      data: {
        ...mocks.status.data,
        emergencyRecoveryNotices: [
          {
            at: '2026-12-03T16:00:00.000Z',
            email: 'actor@example.com',
            self: false,
            method: 'emergency_code',
            recoveredUserId: 'u2',
          },
          {
            at: '2026-12-03T15:30:00.000Z',
            email: 'victim@example.com',
            self: false,
            method: 'os_auth',
            recoveredUserId: 'u3',
          },
        ],
      },
    };
    render(<RecoveryCodesBanner />);
    const items = screen.getByTestId('emergency-recovery-notice-banner').querySelectorAll('li');
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent(/actor@example.com/);
    expect(items[1]).toHaveTextContent(/victim@example.com.*Touch ID o Windows Hello/);

    fireEvent.click(screen.getByTestId('emergency-recovery-notice-acknowledge'));
    expect(mocks.acknowledgeMutate).toHaveBeenCalledWith({
      notices: [
        { recoveredUserId: 'u2', at: '2026-12-03T16:00:00.000Z' },
        { recoveredUserId: 'u3', at: '2026-12-03T15:30:00.000Z' },
      ],
    });
  });

  it('never renders for non-admin staff', () => {
    mocks.role = 'cashier';
    mocks.status = {
      data: {
        ...mocks.status.data,
        confirmed: false,
        remainingCount: 0,
        activeUserCount: 2,
        emergencyRecoveryNotices: [
          {
            at: '2026-12-03T15:30:00.000Z',
            email: 'owner@example.com',
            self: true,
            method: 'emergency_code',
            recoveredUserId: 'u1',
          },
        ],
      },
    };
    render(<RecoveryCodesBanner />);
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();
    expect(screen.queryByTestId('emergency-recovery-notice-banner')).not.toBeInTheDocument();
  });

  it('confirms saved codes from the banner when a multi-user admin left them unconfirmed', () => {
    mocks.status = {
      data: { ...mocks.status.data, confirmed: false, activeUserCount: 2 },
    };
    render(<RecoveryCodesBanner />);
    fireEvent.click(screen.getByTestId('recovery-codes-banner-confirm'));
    expect(mocks.confirm.mutate).toHaveBeenCalledOnce();
    expect(screen.queryByTestId('recovery-codes-banner-dismiss')).not.toBeInTheDocument();
  });

  it('lets the low-count warning be dismissed per user until the count changes', () => {
    mocks.status = {
      data: { ...mocks.status.data, remainingCount: 1, activeUserCount: 2 },
    };
    const first = render(<RecoveryCodesBanner />);
    fireEvent.click(screen.getByTestId('recovery-codes-banner-dismiss'));
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();

    // Survives a remount (another page) for the same user and batch state.
    first.unmount();
    const second = render(<RecoveryCodesBanner />);
    expect(screen.queryByTestId('recovery-codes-banner')).not.toBeInTheDocument();

    // A different batch state brings the warning back.
    mocks.status = {
      data: { ...mocks.status.data, remainingCount: 0, configured: false, confirmed: false },
    };
    second.rerender(<RecoveryCodesBanner />);
    expect(screen.getByTestId('recovery-codes-banner')).toHaveTextContent(/No le quedan códigos/);
    expect(screen.queryByTestId('recovery-codes-banner-dismiss')).not.toBeInTheDocument();
  });
});
