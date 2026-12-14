/**
 * Tests for AuthorityHealthPanel.
 */

import { afterEach, describe, expect, it, vi, beforeEach } from 'vitest';
import { restoreClipboard, stubClipboard } from '@/test/clipboard';
import { fireEvent, render, screen, waitFor } from '@/test/utils';
import { AuthorityHealthPanel } from './AuthorityHealthPanel';

const { toastSuccess, toastError } = vi.hoisted(() => ({
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
}));
const invalidateAuthorityStatus = vi.fn();
const createPairingMutate = vi.fn();
const revokeMutate = vi.fn();
const siteItems = [{ id: 'site-1', name: 'Main' }];

const statusData = {
  runtime: {
    authorityMode: 'site_hub',
    hubUrl: null,
    siteId: 'site-1',
    deviceId: null,
    bindHost: '0.0.0.0',
    bindPort: 8090,
    allowedLanOrigins: ['http://192.168.1.10:3000'],
  },
  hub: {
    dbSchemaVersion: 21,
    activeDeviceCount: 2,
    tenantActiveDeviceCount: 2,
  },
  summary: {
    total: 2,
    online: 1,
    stale: 1,
    revoked: 0,
    hubClients: 1,
    authorityNodes: 1,
    webClients: 0,
  },
  devices: [
    {
      id: 'device-hub',
      name: 'Hub',
      kind: 'desktop',
      authorityRole: 'authority_node',
      pairedSiteId: 'site-1',
      pairedSiteName: 'Main',
      lastSeenAt: '2026-05-11T10:00:00.000Z',
      appVersion: '1.0.0',
      dbSchemaVersion: 21,
      healthStatus: 'online',
      isActive: true,
      createdAt: '2026-05-11T09:00:00.000Z',
    },
    {
      id: 'device-client',
      name: 'Caja 2',
      kind: 'hub_client',
      authorityRole: 'hub_client',
      pairedSiteId: 'site-1',
      pairedSiteName: 'Main',
      lastSeenAt: '2026-05-11T09:50:00.000Z',
      appVersion: '1.0.0',
      dbSchemaVersion: 21,
      healthStatus: 'stale',
      isActive: true,
      createdAt: '2026-05-11T09:10:00.000Z',
    },
  ],
  pairingCodes: [
    {
      id: 'pair-1',
      siteId: 'site-1',
      siteName: 'Main',
      deviceName: 'Caja 3',
      status: 'pending',
      expiresAt: '2026-05-11T10:10:00.000Z',
      claimedByDeviceId: null,
      claimedAt: null,
      createdAt: '2026-05-11T10:00:00.000Z',
    },
  ],
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      authority: { status: { invalidate: invalidateAuthorityStatus } },
    }),
    sites: {
      list: {
        useQuery: () => ({
          data: { items: siteItems },
        }),
      },
    },
    authority: {
      status: {
        useQuery: () => ({
          data: statusData,
          isLoading: false,
          isFetching: false,
          error: null,
          refetch: vi.fn(),
        }),
      },
      createPairingCode: {
        useMutation: ({ onSuccess }: { onSuccess: (result: unknown) => Promise<void> }) => ({
          isPending: false,
          mutate: (input: unknown) => {
            createPairingMutate(input);
            void onSuccess({
              code: 'ABCD-2345',
              expiresAt: '2026-05-11T10:10:00.000Z',
              siteId: 'site-1',
            });
          },
        }),
      },
      revokeDevice: {
        useMutation: ({ onSuccess }: { onSuccess: () => Promise<void> }) => ({
          isPending: false,
          variables: null,
          mutate: (input: unknown) => {
            revokeMutate(input);
            void onSuccess();
          },
        }),
      },
    },
  },
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: { id: 'user-1', email: 'admin@demo.co', role: 'admin', tenantId: 't1' },
  }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

beforeEach(() => {
  vi.clearAllMocks();
  stubClipboard({ asyncApi: 'resolve', legacyCopy: false });
  vi.spyOn(window, 'confirm').mockReturnValue(true);
});

afterEach(() => restoreClipboard());

async function showPairingCode(): Promise<void> {
  fireEvent.click(screen.getByTestId('authority-create-pairing-code'));
  expect(await screen.findByText('ABCD-2345')).toBeInTheDocument();
}

describe('AuthorityHealthPanel', () => {
  it('renders topology summary and hub-client row', () => {
    render(<AuthorityHealthPanel />);

    expect(screen.getByText(/Store hub/i)).toBeInTheDocument();
    expect(screen.getByText('Caja 2')).toBeInTheDocument();
    expect(screen.getByText(/Hub client/i)).toBeInTheDocument();
    expect(screen.getByText(/Stale/i)).toBeInTheDocument();
  });

  it('flags a connected terminal without a site only when there are several sites', () => {
    const till = statusData.devices[1]!;
    const paired = { pairedSiteId: till.pairedSiteId, pairedSiteName: till.pairedSiteName };
    Object.assign(till, { pairedSiteId: null, pairedSiteName: null });
    const { unmount } = render(<AuthorityHealthPanel />);
    expect(screen.queryByText('Not paired')).not.toBeInTheDocument();
    unmount();
    siteItems.push({ id: 'site-2', name: 'North' });
    render(<AuthorityHealthPanel />);
    expect(screen.getAllByText('Not paired')).toHaveLength(1);
    siteItems.pop();
    Object.assign(till, paired);
  });

  it('creates a pairing code and surfaces the one-time value', async () => {
    render(<AuthorityHealthPanel />);

    fireEvent.change(screen.getByTestId('authority-pairing-device-name'), {
      target: { value: 'Caja 3' },
    });
    fireEvent.click(screen.getByTestId('authority-create-pairing-code'));

    expect(createPairingMutate).toHaveBeenCalledWith({
      siteId: 'site-1',
      deviceName: 'Caja 3',
      expiresInMinutes: 10,
    });
    expect(await screen.findByText('ABCD-2345')).toBeInTheDocument();
  });

  it('copies the pairing code through the legacy fallback without a secure context', async () => {
    const { legacyCopied } = stubClipboard({ asyncApi: 'missing', legacyCopy: true });
    render(<AuthorityHealthPanel />);
    await showPairingCode();

    fireEvent.click(screen.getByTestId('authority-copy-pairing-code'));

    await waitFor(() => expect(toastSuccess).toHaveBeenCalledTimes(1));
    expect(legacyCopied).toEqual(['ABCD-2345']);
    expect(toastError).not.toHaveBeenCalled();
  });

  it('reports a failed copy instead of claiming success', async () => {
    stubClipboard({ asyncApi: 'missing', legacyCopy: false });
    render(<AuthorityHealthPanel />);
    await showPairingCode();
    toastSuccess.mockClear();

    fireEvent.click(screen.getByTestId('authority-copy-pairing-code'));

    await waitFor(() => expect(toastError).toHaveBeenCalledTimes(1));
    expect(toastSuccess).not.toHaveBeenCalled();
  });

  it('revokes a hub-client terminal after confirmation', async () => {
    render(<AuthorityHealthPanel />);

    fireEvent.click(screen.getByTestId('authority-revoke-device-client'));

    await waitFor(() => {
      expect(revokeMutate).toHaveBeenCalledWith({ deviceId: 'device-client' });
    });
  });
});
