import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReactElement } from 'react';
import { render } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ToastProvider } from '@/components/feedback/ToastProvider';
import { AuthContext, type AuthContextType } from '@/features/auth/AuthContext';
import { createMockUser } from '@/test/utils';
import type { UserRole } from '@/types';
import { CompanySyncCard } from '../CompanySyncCard';

const { pullQuery, pushMutation, resolveMutation, retryMutation, attentionInvalidate } = vi.hoisted(
  () => ({
    pullQuery: vi.fn(),
    pushMutation: vi.fn(),
    resolveMutation: vi.fn(),
    retryMutation: vi.fn(),
    attentionInvalidate: vi.fn(async () => undefined),
  })
);

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      operations: { needsAttention: { invalidate: attentionInvalidate } },
    }),
  },
  vanillaClient: {
    sync: {
      pull: { query: pullQuery },
      push: { mutate: pushMutation },
      resolve: { mutate: resolveMutation },
      retry: { mutate: retryMutation },
    },
  },
}));

function renderWithProviders(ui: ReactElement) {
  const queryClient = new QueryClient({
    defaultOptions: {
      queries: {
        retry: false,
      },
      mutations: {
        retry: false,
      },
    },
  });

  return render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>{ui}</ToastProvider>
    </QueryClientProvider>
  );
}

describe('CompanySyncCard', () => {
  beforeEach(() => {
    vi.clearAllMocks();

    pullQuery.mockResolvedValue({
      pendingCount: 2,
      retryingCount: 1,
      failedCount: 1,
      conflictsCount: 1,
      externalSyncEnabled: true,
      lastSyncAt: '2026-04-08T10:00:00.000Z',
      oldestPendingAt: '2026-04-08T09:58:00.000Z',
      status: 'conflict',
      queue: [
        {
          id: 'queue-1',
          entityType: 'products',
          entityId: 'product-1',
          operation: 'update',
          createdAt: '2026-04-08T10:01:00.000Z',
          attempts: 1,
          lastError: 'Remote endpoint unavailable',
        },
      ],
      conflicts: [
        {
          id: 'conflict-1',
          entityType: 'products',
          entityId: 'product-1',
          localData: { id: 'product-1', name: 'Local Name', price: 10 },
          remoteData: { id: 'product-1', name: 'Remote Name', stock: 5 },
          createdAt: '2026-04-08T10:02:00.000Z',
        },
      ],
    });
    pushMutation.mockResolvedValue({
      success: true,
      synced: 2,
      processedIds: ['queue-1', 'queue-2'],
      conflictIds: [],
      errors: [],
      deadLettered: [],
      pendingCount: 0,
      retryingCount: 0,
      failedCount: 0,
      conflictsCount: 0,
      lastSyncAt: '2026-04-08T10:05:00.000Z',
      oldestPendingAt: null,
      status: 'synced',
      externalSyncEnabled: true,
    });
    resolveMutation.mockResolvedValue({
      success: true,
      id: 'conflict-1',
      resolution: 'local_wins',
      pendingCount: 1,
      retryingCount: 0,
      failedCount: 0,
      conflictsCount: 0,
      lastSyncAt: '2026-04-08T10:05:00.000Z',
      oldestPendingAt: '2026-04-08T10:05:00.000Z',
      status: 'pending',
      externalSyncEnabled: true,
    });
  });

  it('loads sync status and processes the queue', async () => {
    const user = userEvent.setup();

    renderWithProviders(<CompanySyncCard />);

    expect(await screen.findByText('Sync Center')).toBeInTheDocument();
    await screen.findByText(/product change waiting to sync/i);
    expect(screen.getByText('Retrying')).toBeInTheDocument();
    expect(screen.getByText('Failures')).toBeInTheDocument();
    expect(screen.getByText(/oldest queued change/i)).toBeInTheDocument();
    expect(screen.getByText(/retry attempt 1/i)).toBeInTheDocument();
    expect(screen.getByText(/we couldn't sync this change/i)).toBeInTheDocument();
    expect(screen.queryByText(/entity id:/i)).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: /process queue/i }));

    await waitFor(() => {
      expect(pushMutation).toHaveBeenCalledWith({ limit: 50 });
      expect(attentionInvalidate).toHaveBeenCalled();
    });
  });

  it('avisa cuando procesar la cola deja un cambio como fallido', async () => {
    const user = userEvent.setup();
    pushMutation.mockResolvedValue({
      success: true,
      synced: 0,
      errors: [],
      deadLettered: ['Unsupported sync entity type: purchase_items'],
    });
    renderWithProviders(<CompanySyncCard />);
    await screen.findByText(/product change waiting to sync/i);

    await user.click(screen.getByRole('button', { name: /process queue/i }));

    expect(await screen.findByRole('alert')).toHaveTextContent(/cannot be synced yet/i);
  });

  it('pulls a fresh snapshot on demand', async () => {
    const user = userEvent.setup();

    renderWithProviders(<CompanySyncCard />);

    await screen.findByText(/product change waiting to sync/i);
    await user.click(screen.getByRole('button', { name: /pull snapshot/i }));

    await waitFor(() => {
      expect(pullQuery).toHaveBeenCalledTimes(2);
      expect(attentionInvalidate).toHaveBeenCalled();
    });
  });

  it('resolves a conflict in favor of local data', async () => {
    const user = userEvent.setup();

    renderWithProviders(<CompanySyncCard />);

    await screen.findByText(/product conflict/i);
    await user.click(screen.getByRole('button', { name: /keep local/i }));
    expect(screen.getByText(/keep local changes/i)).toBeInTheDocument();
    expect(screen.getByText(/keep the local product changes/i)).toBeInTheDocument();
    expect(resolveMutation).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');

    await user.click(within(dialog).getByRole('button', { name: /^keep local$/i }));

    await waitFor(() => {
      expect(resolveMutation).toHaveBeenCalledWith({
        id: 'conflict-1',
        resolution: 'local_wins',
      });
    });
  });

  it('asks for confirmation before accepting remote conflict data', async () => {
    const user = userEvent.setup();

    renderWithProviders(<CompanySyncCard />);

    await screen.findByText(/product conflict/i);
    await user.click(screen.getByRole('button', { name: /accept remote/i }));
    expect(screen.getByText(/accept remote changes/i)).toBeInTheDocument();
    expect(screen.getByText(/accept the remote product version/i)).toBeInTheDocument();
    expect(resolveMutation).not.toHaveBeenCalled();
    const dialog = screen.getByRole('dialog');

    await user.click(within(dialog).getByRole('button', { name: /^accept remote$/i }));

    await waitFor(() => {
      expect(resolveMutation).toHaveBeenCalledWith({
        id: 'conflict-1',
        resolution: 'remote_wins',
      });
    });
  });

  it('renders a translated rejection without leaking an unhandled mutation promise', async () => {
    const user = userEvent.setup();
    resolveMutation.mockRejectedValueOnce(
      Object.assign(new Error('Remote audit rows require device-aware chain verification'), {
        data: { errorCode: 'SYNC_REMOTE_APPLY_BLOCKED' },
      })
    );

    renderWithProviders(<CompanySyncCard />);

    await screen.findByText(/product conflict/i);
    await user.click(screen.getByRole('button', { name: /accept remote/i }));
    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: /^accept remote$/i }));

    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/unable to resolve conflict/i);
    expect(alert).toHaveTextContent(
      /this protected change cannot be replaced here.*keep the pending evidence/i
    );
    expect(screen.getByText(/product conflict/i)).toBeInTheDocument();
  });

  it.each([true, false])(
    'preserves blocked evidence with local record present=%s',
    async localRecordExists => {
      pullQuery.mockResolvedValueOnce({
        pendingCount: 0,
        conflictsCount: 1,
        queue: [],
        conflicts: [
          {
            id: 'value-conflict',
            entityType: 'products',
            entityId: 'product-1',
            createdAt: '2026-04-08T10:02:00.000Z',
            localData: { cost: 1 },
            remoteData: { cost: 0 },
            localRecordExists,
            resolutionAvailability: { local: false, remote: false, merged: false },
          },
        ],
      });
      renderWithProviders(<CompanySyncCard />);
      const notice = await screen.findByText(/this change affects stock or protected records/i);
      for (const name of [
        /^keep local$/i,
        /^merge$/i,
        localRecordExists ? /^accept remote$/i : /^discard local change$/i,
      ]) {
        const button = screen.getByRole('button', { name });
        expect(button).toBeDisabled();
        expect(button).toHaveAttribute('aria-describedby', notice.id);
      }
      expect(
        screen.queryByText(/discard the stale local change to unblock sync/i)
      ).not.toBeInTheDocument();
      expect(
        screen.getByRole('button', {
          name: localRecordExists ? /^accept remote$/i : /^discard local change$/i,
        })
      ).not.toHaveClass('btn-primary');
      expect(screen.getByText(/product conflict/i)).toBeInTheDocument();
      expect(resolveMutation).not.toHaveBeenCalled();
    }
  );

  describe('filas fallidas', () => {
    const renderAs = (role: UserRole) => {
      pullQuery.mockResolvedValue({
        pendingCount: 1,
        failedCount: 1,
        conflictsCount: 0,
        queue: [
          {
            id: 'pending-1',
            entityType: 'products',
            entityId: 'product-1',
            operation: 'update',
            createdAt: '2026-04-08T10:01:00.000Z',
            attempts: 2,
            lastError: null,
          },
        ],
        deadLetters: [
          {
            id: 'dead-1',
            entityType: 'purchase_items',
            entityId: 'item-1',
            operation: 'update',
            createdAt: '2026-04-08T10:00:00.000Z',
            attempts: 1,
            lastError: {
              kind: 'UNSUPPORTED_ENTITY',
              message: 'Unsupported sync entity type: purchase_items',
            },
          },
        ],
        conflicts: [],
      });
      const auth = { user: createMockUser({ role }) } as AuthContextType;
      renderWithProviders(
        <AuthContext.Provider value={auth}>
          <CompanySyncCard />
        </AuthContext.Provider>
      );
    };

    it('un administrador reintenta solo la fila fallida', async () => {
      const user = userEvent.setup();
      retryMutation.mockResolvedValue({ ok: true, id: 'dead-1' });
      renderAs('admin');

      expect(await screen.findByText(/cannot be synced yet/i)).toBeInTheDocument();
      expect(screen.getByText('Failed')).toBeInTheDocument();
      expect(screen.getAllByText(/retry attempt/i)).toHaveLength(1);
      const loads = pullQuery.mock.calls.length;
      await user.click(screen.getByRole('button', { name: 'Retry' }));

      await waitFor(() => expect(retryMutation).toHaveBeenCalledWith({ id: 'dead-1' }));
      await waitFor(() => expect(pullQuery.mock.calls.length).toBeGreaterThan(loads));
    });

    it('un gerente ve la fila fallida sin poder reintentarla', async () => {
      renderAs('manager');

      expect(await screen.findByText(/cannot be synced yet/i)).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Retry' })).not.toBeInTheDocument();
    });
  });

  it('only offers discard for missing-local conflicts', async () => {
    const user = userEvent.setup();

    pullQuery.mockResolvedValueOnce({
      pendingCount: 1,
      retryingCount: 1,
      failedCount: 1,
      conflictsCount: 1,
      externalSyncEnabled: true,
      lastSyncAt: '2026-04-08T10:00:00.000Z',
      oldestPendingAt: '2026-04-08T09:58:00.000Z',
      status: 'conflict',
      queue: [
        {
          id: 'queue-missing-local',
          entityType: 'sales',
          entityId: 'sale-missing-local',
          operation: 'update',
          createdAt: '2026-04-08T10:01:00.000Z',
          attempts: 2,
          lastError: 'Unable to sync sales:sale-missing-local because the local record is missing',
        },
      ],
      conflicts: [
        {
          id: 'conflict-missing-local',
          entityType: 'sales',
          entityId: 'sale-missing-local',
          localData: { id: 'sale-missing-local', total: 10 },
          remoteData: {},
          localRecordExists: false,
          createdAt: '2026-04-08T10:02:00.000Z',
        },
      ],
    });

    renderWithProviders(<CompanySyncCard />);

    await screen.findByText(/sale conflict/i);
    expect(screen.getByText(/sale change waiting to sync/i)).toBeInTheDocument();
    expect(screen.getAllByText(/local record no longer exists/i)).toHaveLength(2);
    expect(screen.getByRole('button', { name: /keep local/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /merge/i })).toBeDisabled();

    await user.click(screen.getByRole('button', { name: /discard local change/i }));
    expect(screen.getByText(/discard stale local change/i)).toBeInTheDocument();
    const dialog = screen.getByRole('dialog');

    await user.click(within(dialog).getByRole('button', { name: /discard local change/i }));

    await waitFor(() => {
      expect(resolveMutation).toHaveBeenCalledWith({
        id: 'conflict-missing-local',
        resolution: 'remote_wins',
      });
    });
  });

  it('allows editing merged conflict data before resolving', async () => {
    const user = userEvent.setup();

    renderWithProviders(<CompanySyncCard />);

    await screen.findByText(/product conflict/i);
    await user.click(screen.getByRole('button', { name: /merge/i }));

    expect(screen.getByText(/merge conflict data/i)).toBeInTheDocument();
    const textarea = screen.getByLabelText(/merged json/i);
    fireEvent.change(textarea, {
      target: { value: '{"id":"product-1","name":"Merged Name","price":10,"stock":5}' },
    });

    const dialog = screen.getByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: /save merge/i }));

    await waitFor(() => {
      expect(resolveMutation).toHaveBeenCalledWith({
        id: 'conflict-1',
        resolution: 'merged',
        mergedData: {
          id: 'product-1',
          name: 'Merged Name',
          price: 10,
          stock: 5,
        },
      });
    });
  });
});
