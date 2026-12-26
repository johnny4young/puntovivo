import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { render } from '@/test/utils';
import { InventoryControlPanel } from './InventoryControlPanel';

const {
  invalidate,
  invalidateCountSessions,
  mutationCalls,
  mutationStates,
  pagination,
  queryErrors,
  queryInputs,
  useCriticalMutationMock,
} = vi.hoisted(() => ({
  invalidate: vi.fn().mockResolvedValue(undefined),
  invalidateCountSessions: vi.fn().mockResolvedValue(undefined),
  mutationCalls: {} as Record<string, unknown[]>,
  pagination: {
    countTotalItems: 0,
    countTotalPages: 1,
    suggestionTotalItems: 2,
    suggestionTotalPages: 1,
  },
  queryErrors: {
    balances: null as unknown,
    sessions: null as unknown,
    suggestions: null as unknown,
    providers: null as unknown,
  },
  queryInputs: {
    balances: [] as Array<{ input: unknown; options: unknown }>,
    sessions: [] as unknown[],
    suggestions: [] as unknown[],
  },
  mutationStates: {} as Record<
    string,
    {
      options: { onSuccess?: (data: unknown) => void | Promise<void> } | undefined;
      result: {
        isPending: boolean;
        mutateAsync: (input: unknown) => Promise<unknown>;
        mutate: (input: unknown) => void;
      };
    }
  >,
  useCriticalMutationMock: vi.fn(),
}));

const now = '2026-08-31T10:00:00.000Z';
const baseCountingSession = {
  id: 'count-1',
  tenantId: 'tenant-1',
  siteId: 'site-1',
  siteName: 'Main Store',
  status: 'counting' as 'counting' | 'submitted' | 'approved' | 'rejected' | 'cancelled',
  isBlind: true,
  notes: null,
  rejectionReason: null,
  cancellationReason: null as string | null,
  createdBy: 'user-1',
  submittedBy: null,
  approvedBy: null,
  rejectedBy: null,
  cancelledBy: null,
  submittedAt: null,
  approvedAt: null,
  rejectedAt: null,
  cancelledAt: null,
  version: 0,
  syncStatus: 'pending' as const,
  syncVersion: 1,
  createdAt: now,
  updatedAt: now,
  lineCount: 2,
  countedLineCount: 0,
  approvedLineCount: 0,
  recountLineCount: 0,
  cancelledLineCount: 0,
  discrepancyLineCount: null as number | null,
  lines: [
    {
      id: 'line-standard',
      tenantId: 'tenant-1',
      sessionId: 'count-1',
      productId: 'product-standard',
      productName: 'Rice',
      productSku: 'RICE-1',
      unitId: 'unit-1',
      unitName: 'Unit',
      unitAbbreviation: 'UND',
      trackingMode: 'aggregate' as const,
      status: 'pending' as 'pending' | 'approved' | 'recount_required' | 'cancelled',
      recountReasonCode: null as string | null,
      recountReason: null as string | null,
      approvedBy: null as string | null,
      approvedAt: null as string | null,
      expectedQuantity: null as number | null,
      countedQuantity: null as number | null,
      discrepancy: null as number | null,
      unitCostSnapshot: null as number | null,
      countedBy: null as string | null,
      countedAt: null as string | null,
      version: 0,
      createdAt: now,
      updatedAt: now,
      identities: [],
    },
    {
      id: 'line-variant',
      tenantId: 'tenant-1',
      sessionId: 'count-1',
      productId: 'product-variant',
      productName: 'Blue shirt M',
      productSku: 'SHIRT-BLUE-M',
      unitId: 'unit-1',
      unitName: 'Unit',
      unitAbbreviation: 'UND',
      trackingMode: 'aggregate' as const,
      status: 'pending' as 'pending' | 'approved' | 'recount_required' | 'cancelled',
      recountReasonCode: null as string | null,
      recountReason: null as string | null,
      approvedBy: null as string | null,
      approvedAt: null as string | null,
      expectedQuantity: null as number | null,
      countedQuantity: null as number | null,
      discrepancy: null as number | null,
      unitCostSnapshot: null as number | null,
      countedBy: null as string | null,
      countedAt: null as string | null,
      version: 0,
      createdAt: now,
      updatedAt: now,
      identities: [],
    },
  ],
};

let activeCountSession = structuredClone(baseCountingSession);
let customSaveHandler: ((input: unknown) => Promise<unknown>) | null = null;

const balances = [
  {
    productId: 'product-standard',
    productName: 'Rice',
    productSku: 'RICE-1',
    tracksLots: false,
    tracksSerials: false,
    catalogType: 'standard',
  },
  {
    productId: 'product-lot',
    productName: 'Lot medicine',
    productSku: 'LOT-1',
    tracksLots: true,
    tracksSerials: false,
    catalogType: 'standard',
  },
  {
    productId: 'product-serial',
    productName: 'Serialized tablet',
    productSku: 'SERIAL-1',
    tracksLots: false,
    tracksSerials: true,
    catalogType: 'standard',
  },
  {
    productId: 'product-variant',
    productName: 'Blue shirt M',
    productSku: 'SHIRT-BLUE-M',
    tracksLots: false,
    tracksSerials: false,
    catalogType: 'variant',
  },
];
let balanceItems = balances;

const suggestions = [
  {
    productId: 'product-standard',
    productName: 'Rice',
    productSku: 'RICE-1',
    tracksLots: false,
    tracksSerials: false,
    catalogType: 'standard',
    minStock: 10,
    unitId: 'unit-1',
    unitName: 'Unit',
    unitAbbreviation: 'UND',
    unitCost: 4,
    onHand: 3,
    reserved: 0,
    available: 3,
    onOrder: 0,
    projectedAvailable: 3,
    suggestedQuantity: 7,
    canDraft: true,
    blockedReason: null,
  },
  {
    productId: 'product-lot',
    productName: 'Lot medicine',
    productSku: 'LOT-1',
    tracksLots: true,
    tracksSerials: false,
    catalogType: 'standard',
    minStock: 5,
    unitId: 'unit-1',
    unitName: 'Unit',
    unitAbbreviation: 'UND',
    unitCost: 2,
    onHand: 1,
    reserved: 0,
    available: 1,
    onOrder: 0,
    projectedAvailable: 1,
    suggestedQuantity: 4,
    canDraft: true,
    blockedReason: null,
  },
];

function mutationResult(key: string, input: unknown) {
  if (key === 'inventory.createCountSession') return activeCountSession;
  if (key === 'inventory.saveCountSession') {
    const payload = input as {
      id: string;
      version: number;
      lines: Array<{ lineId: string; countedQuantity: number; version: number }>;
    };
    const byId = new Map(payload.lines.map(line => [line.lineId, line]));
    activeCountSession = {
      ...activeCountSession,
      version: payload.version + 1,
      lines: activeCountSession.lines.map(line => {
        const update = byId.get(line.id);
        if (!update) return line;
        return {
          ...line,
          status: 'pending',
          recountReasonCode: null,
          recountReason: null,
          countedQuantity: update.countedQuantity,
          version: update.version + 1,
        };
      }),
    };
    activeCountSession.countedLineCount = activeCountSession.lines.filter(
      line => line.countedQuantity !== null
    ).length;
    activeCountSession.recountLineCount = activeCountSession.lines.filter(
      line => line.status === 'recount_required'
    ).length;
    return activeCountSession;
  }
  if (key === 'inventory.submitCountSession') {
    const payload = input as { id: string; version: number };
    activeCountSession = {
      ...activeCountSession,
      status: 'submitted',
      version: payload.version + 1,
    };
    return activeCountSession;
  }
  if (key === 'inventory.cancelCountSession') {
    const payload = input as { id: string; version: number; reason: string };
    activeCountSession = {
      ...activeCountSession,
      status: activeCountSession.approvedLineCount > 0 ? 'approved' : 'cancelled',
      cancellationReason: payload.reason,
      version: payload.version + 1,
      lines: activeCountSession.lines.map(line =>
        line.status === 'approved' ? line : { ...line, status: 'cancelled', discrepancy: null }
      ),
    };
    return activeCountSession;
  }
  if (key === 'orders.create') {
    return { id: 'order-draft-1', orderNumber: 'PED-000010', status: 'draft' };
  }
  return input;
}

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), warning: vi.fn() }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: useCriticalMutationMock,
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      productSerials: { list: { invalidate }, lookup: { invalidate } },
      inventoryLots: { list: { invalidate }, expiring: { invalidate } },
      inventory: {
        getCountSession: { invalidate },
        listCountSessions: { invalidate: invalidateCountSessions },
        listMovements: { invalidate },
        listEntries: { invalidate },
        listStock: { invalidate },
        listBalancesBySite: { invalidate },
        listReplenishmentSuggestions: { invalidate },
      },
      products: { list: { invalidate }, search: { invalidate } },
      orders: { list: { invalidate }, getById: { invalidate } },
    }),
    inventory: {
      listCountableProducts: {
        useQuery: (input: unknown, options: unknown) => {
          queryInputs.balances.push({ input, options });
          return {
            data: queryErrors.balances ? undefined : { items: balanceItems },
            isLoading: false,
            error: queryErrors.balances,
          };
        },
      },
      listCountSessions: {
        useQuery: (input: unknown) => {
          queryInputs.sessions.push(input);
          return {
            data: queryErrors.sessions
              ? undefined
              : {
                  items: [],
                  totalItems: pagination.countTotalItems,
                  totalPages: pagination.countTotalPages,
                },
            isLoading: false,
            error: queryErrors.sessions,
          };
        },
      },
      listReplenishmentSuggestions: {
        useQuery: (input: unknown) => {
          queryInputs.suggestions.push(input);
          return {
            data: queryErrors.suggestions
              ? undefined
              : {
                  items: suggestions,
                  totalItems: pagination.suggestionTotalItems,
                  totalPages: pagination.suggestionTotalPages,
                },
            isLoading: false,
            isFetching: false,
            error: queryErrors.suggestions,
            refetch: vi.fn(),
          };
        },
      },
      getCountSession: {
        useQuery: () => ({
          data: activeCountSession,
          isLoading: false,
          error: null,
        }),
      },
    },
    providers: {
      list: {
        useQuery: () => ({
          data: queryErrors.providers
            ? undefined
            : { items: [{ id: 'provider-1', name: 'Supplier', isActive: true }] },
          isLoading: false,
          error: queryErrors.providers,
        }),
      },
    },
  },
}));

describe('InventoryControlPanel', () => {
  beforeEach(() => {
    for (const key of Object.keys(mutationCalls)) delete mutationCalls[key];
    for (const key of Object.keys(mutationStates)) delete mutationStates[key];
    queryErrors.balances = null;
    queryErrors.sessions = null;
    queryErrors.suggestions = null;
    queryErrors.providers = null;
    activeCountSession = structuredClone(baseCountingSession);
    customSaveHandler = null;
    balanceItems = balances;
    queryInputs.balances.length = 0;
    queryInputs.sessions.length = 0;
    queryInputs.suggestions.length = 0;
    pagination.countTotalItems = 0;
    pagination.countTotalPages = 1;
    pagination.suggestionTotalItems = suggestions.length;
    pagination.suggestionTotalPages = 1;
    invalidate.mockClear();
    invalidateCountSessions.mockClear();
    useCriticalMutationMock.mockImplementation(
      (key: string, options?: { onSuccess?: (data: unknown) => void | Promise<void> }) => {
        const existing = mutationStates[key];
        if (existing) {
          existing.options = options;
          return existing.result;
        }
        mutationCalls[key] = [];
        const state: (typeof mutationStates)[string] = {
          options,
          result: {
            isPending: false,
            mutateAsync: async input => input,
            mutate: () => undefined,
          },
        };
        const mutateAsync = vi.fn(async (input: unknown) => {
          mutationCalls[key]!.push(input);
          if (key === 'inventory.saveCountSession' && customSaveHandler) {
            const data = await customSaveHandler(input);
            await state.options?.onSuccess?.(data);
            return data;
          }
          const data = mutationResult(key, input);
          await state.options?.onSuccess?.(data);
          return data;
        });
        state.result = {
          isPending: false,
          mutateAsync,
          mutate: (input: unknown) => {
            void mutateAsync(input);
          },
        };
        mutationStates[key] = state;
        return state.result;
      }
    );
  });

  it('keeps blind quantities hidden and excludes only identity-unsafe rows', async () => {
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    expect(screen.getByText('Expected stock stays hidden')).toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Select Lot medicine' })).toBeEnabled();
    expect(screen.getByRole('checkbox', { name: 'Select Serialized tablet' })).toBeEnabled();
    expect(screen.getByRole('checkbox', { name: 'Select Blue shirt M' })).toBeEnabled();

    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Blue shirt M' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));
    await waitFor(() =>
      expect(mutationCalls['inventory.createCountSession']).toEqual([
        {
          siteId: 'site-1',
          productIds: ['product-standard', 'product-variant'],
          notes: undefined,
        },
      ])
    );

    expect(await screen.findByText('Blind mode is active')).toBeInTheDocument();
    expect(screen.queryByRole('columnheader', { name: 'Expected' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save progress' })).toBeDisabled();
    await user.type(screen.getByLabelText('Counted quantity for Rice'), '8');
    expect(screen.getByRole('button', { name: 'Save progress' })).toBeEnabled();
    await user.type(screen.getByLabelText('Counted quantity for Blue shirt M'), '6');
    await user.click(screen.getByRole('button', { name: 'Submit for review' }));

    await waitFor(() =>
      expect(mutationCalls['inventory.saveCountSession']).toEqual([
        {
          id: 'count-1',
          version: 0,
          lines: [{ lineId: 'line-standard', countedQuantity: 8, version: 0 }],
        },
        {
          id: 'count-1',
          version: 1,
          lines: [{ lineId: 'line-variant', countedQuantity: 6, version: 0 }],
        },
      ])
    );
    await waitFor(() =>
      expect(mutationCalls['inventory.submitCountSession']).toEqual([{ id: 'count-1', version: 2 }])
    );
  });

  it('bounds the count selector DOM and lets search reach products beyond the first page', async () => {
    balanceItems = Array.from({ length: 101 }, (_, index) => ({
      ...balances[0]!,
      productId: `product-${index}`,
      productName: `Product ${index}`,
      productSku: `SKU-${index}`,
    }));
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    expect(queryInputs.balances.at(-1)).toEqual({
      input: { siteId: 'site-1' },
      options: { enabled: false },
    });
    await user.click(screen.getByRole('button', { name: 'New count' }));
    await waitFor(() =>
      expect(queryInputs.balances.at(-1)).toEqual({
        input: { siteId: 'site-1' },
        options: { enabled: true },
      })
    );
    const dialog = screen.getByRole('dialog', { name: 'Start blind count' });
    expect(within(dialog).getAllByRole('checkbox')).toHaveLength(100);
    expect(
      within(dialog).getByText(
        'Showing the first 100 products. Refine the search to find the rest.'
      )
    ).toBeInTheDocument();

    await user.type(within(dialog).getByLabelText('Products'), 'SKU-100');
    expect(within(dialog).getByRole('checkbox', { name: 'Select Product 100' })).toBeVisible();
    expect(
      within(dialog).queryByText(
        'Showing the first 100 products. Refine the search to find the rest.'
      )
    ).not.toBeInTheDocument();
  });

  it('creates only an explicit purchase-order draft from a suggestion', async () => {
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    expect(screen.getByText(/Nothing is ordered automatically/)).toBeInTheDocument();
    expect(
      screen.getByRole('checkbox', { name: 'Select Lot medicine for a draft order' })
    ).toBeEnabled();
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice for a draft order' }));
    await user.click(
      screen.getByRole('checkbox', { name: 'Select Lot medicine for a draft order' })
    );
    expect(
      screen.getByText(/cannot be received until a manager explicitly submits it/)
    ).toBeInTheDocument();
    await user.selectOptions(screen.getByLabelText('Provider'), 'provider-1');
    await user.click(screen.getByRole('button', { name: 'Create order draft' }));

    await waitFor(() =>
      expect(mutationCalls['orders.create']).toEqual([
        {
          providerId: 'provider-1',
          status: 'draft',
          items: [
            {
              productId: 'product-standard',
              unitId: 'unit-1',
              quantity: 7,
              costPerUnit: 4,
            },
            {
              productId: 'product-lot',
              unitId: 'unit-1',
              quantity: 4,
              costPerUnit: 2,
            },
          ],
          notes: 'Replenishment draft for Main Store',
        },
      ])
    );
  });

  it('pages count history and clears draft state before paging replenishment', async () => {
    pagination.countTotalItems = 26;
    pagination.countTotalPages = 2;
    pagination.suggestionTotalItems = 101;
    pagination.suggestionTotalPages = 2;
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('checkbox', { name: 'Select Rice for a draft order' }));
    await user.selectOptions(screen.getByLabelText('Provider'), 'provider-1');
    expect(screen.getByRole('button', { name: 'Create order draft' })).toBeEnabled();

    const nextButtons = screen.getAllByRole('button', { name: 'Next page' });
    expect(nextButtons).toHaveLength(2);
    await user.click(nextButtons[0]!);
    await waitFor(() =>
      expect(queryInputs.sessions).toContainEqual({ page: 2, perPage: 25, siteId: 'site-1' })
    );

    await user.click(screen.getAllByRole('button', { name: 'Next page' })[1]!);
    await waitFor(() =>
      expect(queryInputs.suggestions).toContainEqual({ page: 2, perPage: 100, siteId: 'site-1' })
    );
    expect(
      screen.getByRole('checkbox', { name: 'Select Rice for a draft order' })
    ).not.toBeChecked();
    expect(screen.queryByLabelText('Provider')).not.toBeInTheDocument();
  });

  it('clears count and replenishment work when the active site changes', async () => {
    const user = userEvent.setup();
    const view = render(
      <InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />
    );

    await user.click(screen.getByRole('checkbox', { name: 'Select Rice for a draft order' }));
    await user.selectOptions(screen.getByLabelText('Provider'), 'provider-1');
    await user.click(screen.getByRole('button', { name: 'New count' }));
    expect(screen.getByRole('dialog', { name: 'Start blind count' })).toBeVisible();

    view.rerender(<InventoryControlPanel currentSite={{ id: 'site-2', name: 'Second Store' }} />);

    await waitFor(() =>
      expect(
        screen.getByRole('checkbox', { name: 'Select Rice for a draft order' })
      ).not.toBeChecked()
    );
    expect(screen.queryByLabelText('Provider')).not.toBeInTheDocument();
    expect(screen.queryByRole('dialog', { name: 'Start blind count' })).not.toBeInTheDocument();
  });

  it('saves only quantities the counter actually entered', async () => {
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Blue shirt M' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));
    await user.type(await screen.findByLabelText('Counted quantity for Rice'), '4');
    await user.click(screen.getByRole('button', { name: 'Save progress' }));

    await waitFor(() =>
      expect(mutationCalls['inventory.saveCountSession']).toEqual([
        {
          id: 'count-1',
          version: 0,
          lines: [{ lineId: 'line-standard', countedQuantity: 4, version: 0 }],
        },
      ])
    );
  });

  it('shows read failures instead of false empty or covered states', async () => {
    queryErrors.balances = { data: { code: 'INTERNAL_SERVER_ERROR' } };
    queryErrors.sessions = { data: { code: 'INTERNAL_SERVER_ERROR' } };
    queryErrors.suggestions = { data: { code: 'INTERNAL_SERVER_ERROR' } };
    queryErrors.providers = { data: { code: 'INTERNAL_SERVER_ERROR' } };
    const user = userEvent.setup();

    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    expect(screen.getByText('Unable to load inventory counts.')).toBeInTheDocument();
    expect(screen.getByText('Unable to calculate replenishment suggestions.')).toBeInTheDocument();
    expect(
      screen.queryByText('No counts have been started for this site.')
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText('Every product with a configured minimum is covered at this site.')
    ).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'New count' }));
    expect(
      screen.getByText('Unable to load stock-tracked products for this site.')
    ).toBeInTheDocument();
  });

  it('serializa autoguardados rápidos sin deshabilitar campos ni perder borradores y envía sin versión obsoleta', async () => {
    let releaseFirstSave!: () => void;
    const firstSaveGate = new Promise<void>(resolve => {
      releaseFirstSave = resolve;
    });
    let saveCalls = 0;
    customSaveHandler = async input => {
      saveCalls += 1;
      if (saveCalls === 1) await firstSaveGate;
      return mutationResult('inventory.saveCountSession', input);
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Blue shirt M' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    const riceInput = await screen.findByLabelText('Counted quantity for Rice');
    const shirtInput = screen.getByLabelText('Counted quantity for Blue shirt M');
    await user.type(riceInput, '8');
    // Tabbing to second input starts first autosave in flight, yet second input remains enabled
    await user.click(shirtInput);
    expect(shirtInput).toBeEnabled();
    await user.type(shirtInput, '6');
    const submitPromise = user.click(screen.getByRole('button', { name: 'Submit for review' }));

    // Release first in-flight save; queued second save runs with version 1, then submit runs with version 2
    releaseFirstSave();
    await submitPromise;

    await waitFor(() =>
      expect(mutationCalls['inventory.saveCountSession']).toEqual([
        {
          id: 'count-1',
          version: 0,
          lines: [{ lineId: 'line-standard', countedQuantity: 8, version: 0 }],
        },
        {
          id: 'count-1',
          version: 1,
          lines: [{ lineId: 'line-variant', countedQuantity: 6, version: 0 }],
        },
      ])
    );
    await waitFor(() =>
      expect(mutationCalls['inventory.submitCountSession']).toEqual([{ id: 'count-1', version: 2 }])
    );
  });

  it('bloquea el envío cuando falla el primer autoguardado hasta que el operador reconfirme la línea', async () => {
    let shouldFail = true;
    customSaveHandler = async input => {
      if (shouldFail) {
        shouldFail = false;
        throw new Error('Fallo temporal');
      }
      return mutationResult('inventory.saveCountSession', input);
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Blue shirt M' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    await user.type(await screen.findByLabelText('Counted quantity for Rice'), '8');
    await user.type(screen.getByLabelText('Counted quantity for Blue shirt M'), '6');

    expect(
      await screen.findByText('Initial save failed; reconfirm before submitting.')
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Submit for review' })).toBeDisabled();

    await user.click(screen.getByRole('button', { name: 'Reconfirm' }));
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Submit for review' })).toBeEnabled()
    );
  });

  it('muestra líneas aprobadas reveladas y mantiene ciegas las líneas en reconteo con motivo y cancelación', async () => {
    activeCountSession = {
      ...structuredClone(baseCountingSession),
      status: 'counting',
      version: 3,
      countedLineCount: 1,
      approvedLineCount: 1,
      recountLineCount: 1,
      discrepancyLineCount: 1,
      lines: [
        {
          ...structuredClone(baseCountingSession.lines[0]!),
          status: 'approved',
          expectedQuantity: 10,
          countedQuantity: 8,
          discrepancy: -2,
          version: 2,
        },
        {
          ...structuredClone(baseCountingSession.lines[1]!),
          status: 'recount_required',
          recountReasonCode: 'INVENTORY_COUNT_BALANCE_CHANGED',
          recountReason: 'Site stock changed',
          expectedQuantity: null,
          countedQuantity: null,
          discrepancy: null,
          version: 2,
        },
      ],
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    expect(await screen.findByText('1 product requires recount')).toBeInTheDocument();
    expect(
      screen.getByText(/Stock changed at this site; recount or cancel this line\./)
    ).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: 'Expected' })).toBeInTheDocument();
    expect(screen.queryByLabelText('Counted quantity for Rice')).not.toBeInTheDocument();
    expect(screen.getByLabelText('Counted quantity for Blue shirt M')).toBeEnabled();

    // Cancel remaining lines requires a reason >= 3 chars
    const cancelBtn = screen.getByRole('button', { name: 'Cancel remaining lines' });
    expect(cancelBtn).toBeDisabled();
    await user.type(screen.getByLabelText('Cancellation reason'), 'Pendiente para mañana');
    expect(cancelBtn).toBeEnabled();
    await user.click(cancelBtn);

    await waitFor(() =>
      expect(mutationCalls['inventory.cancelCountSession']).toEqual([
        { id: 'count-1', version: 3, reason: 'Pendiente para mañana' },
      ])
    );
  });

  it('guarda y envía líneas de lotes vacíos (0 lotes) sin quedar bloqueado', async () => {
    activeCountSession = {
      ...structuredClone(baseCountingSession),
      lineCount: 1,
      lines: [
        {
          ...structuredClone(baseCountingSession.lines[0]!),
          id: 'line-zero-lot',
          productId: 'product-lot',
          productName: 'Lot medicine',
          productSku: 'LOT-1',
          trackingMode: 'lots' as unknown as 'aggregate',
          countedQuantity: null,
          identities: [],
        },
      ],
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Lot medicine' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    const submitButton = await screen.findByRole('button', { name: 'Submit for review' });
    expect(submitButton).toBeEnabled();
    await user.click(submitButton);

    await waitFor(() =>
      expect(mutationCalls['inventory.saveCountSession']).toEqual([
        {
          id: 'count-1',
          version: 0,
          lines: [{ lineId: 'line-zero-lot', countedQuantity: 0, version: 0, identities: [] }],
        },
      ])
    );
    await waitFor(() =>
      expect(mutationCalls['inventory.submitCountSession']).toEqual([{ id: 'count-1', version: 1 }])
    );
  });

  it('bloquea acciones concurrentes al encolar cancelación durante un autoguardado en vuelo', async () => {
    let releaseSave!: () => void;
    const saveGate = new Promise<void>(resolve => {
      releaseSave = resolve;
    });
    customSaveHandler = async input => {
      await saveGate;
      return mutationResult('inventory.saveCountSession', input);
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Blue shirt M' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    const riceInput = await screen.findByLabelText('Counted quantity for Rice');
    const cancelReasonInput = screen.getByLabelText('Cancellation reason');
    await user.type(riceInput, '5');
    // Blur Rice into Cancel reason input -> triggers in-flight autosave for Rice
    await user.type(cancelReasonInput, 'Conteo interrumpido');

    const cancelButton = screen.getByRole('button', { name: 'Cancel count' });
    await user.click(cancelButton);
    // While autosave is still in flight, cancel is queued and must block duplicate cancel/submit
    expect(cancelButton).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Submit for review' })).toBeDisabled();

    releaseSave();
    await waitFor(() =>
      expect(mutationCalls['inventory.cancelCountSession']).toEqual([
        { id: 'count-1', version: 1, reason: 'Conteo interrumpido' },
      ])
    );
    expect(mutationCalls['inventory.submitCountSession'] ?? []).toHaveLength(0);
  });

  it('drena líneas pendientes no relacionadas cuando falla un autoguardado en vuelo e invalida el listado al autoguardar', async () => {
    let rejectFirstSave!: (reason?: unknown) => void;
    const firstSaveGate = new Promise<void>((_, reject) => {
      rejectFirstSave = reject;
    });
    let callCount = 0;
    customSaveHandler = async input => {
      callCount += 1;
      if (callCount === 1) {
        await firstSaveGate;
      }
      return mutationResult('inventory.saveCountSession', input);
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Blue shirt M' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    const riceInput = await screen.findByLabelText('Counted quantity for Rice');
    const shirtInput = screen.getByLabelText('Counted quantity for Blue shirt M');
    await user.type(riceInput, '8');
    // Moving focus to shirt triggers Rice autosave (call #1, in flight)
    await user.click(shirtInput);
    await user.type(shirtInput, '6');
    // Blurring shirt queues line-variant while call #1 is still in flight
    await user.tab();

    // Reject call #1 (line-standard); line-variant must still drain automatically without stranding
    rejectFirstSave(new Error('Fallo temporal línea A'));

    await waitFor(() => expect(mutationCalls['inventory.saveCountSession']).toHaveLength(2));
    expect(mutationCalls['inventory.saveCountSession']?.[1]).toEqual({
      id: 'count-1',
      version: 0,
      lines: [{ lineId: 'line-variant', countedQuantity: 6, version: 0 }],
    });
    // Autosave must invalidate listCountSessions so panel badges stay fresh
    expect(invalidateCountSessions).toHaveBeenCalled();

    // Reconfirming Rice sends only line-standard with updated session version 1
    await user.click(await screen.findByRole('button', { name: 'Reconfirm' }));
    await waitFor(() => expect(mutationCalls['inventory.saveCountSession']).toHaveLength(3));
    expect(mutationCalls['inventory.saveCountSession']?.[2]).toEqual({
      id: 'count-1',
      version: 1,
      lines: [{ lineId: 'line-standard', countedQuantity: 8, version: 0 }],
    });
  });

  it('encola Guardar progreso bajo el mismo bloqueo que Cancelar mientras hay un autoguardado en vuelo', async () => {
    let releaseSave!: () => void;
    const saveGate = new Promise<void>(resolve => {
      releaseSave = resolve;
    });
    customSaveHandler = async input => {
      await saveGate;
      return mutationResult('inventory.saveCountSession', input);
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    const riceInput = await screen.findByLabelText('Counted quantity for Rice');
    const cancelReasonInput = screen.getByLabelText('Cancellation reason');
    await user.type(riceInput, '5');
    await user.type(cancelReasonInput, 'Motivo de prueba');

    const saveButton = screen.getByRole('button', { name: 'Save progress' });
    const cancelButton = screen.getByRole('button', { name: 'Cancel count' });
    await user.click(saveButton);

    // Mientras Guardar espera el autoguardado en vuelo, Cancelar y Guardar deben quedar bloqueados
    expect(saveButton).toBeDisabled();
    expect(cancelButton).toBeDisabled();

    releaseSave();
    await waitFor(() => expect(saveButton).toBeEnabled());
    expect(mutationCalls['inventory.cancelCountSession'] ?? []).toHaveLength(0);
  });

  it('no descarta una edición más reciente en cola sobre una línea ya guardada si falla el guardado previo', async () => {
    let rejectSecondSave!: (reason?: unknown) => void;
    const secondSaveGate = new Promise<void>((_, reject) => {
      rejectSecondSave = reject;
    });
    let callCount = 0;
    customSaveHandler = async input => {
      callCount += 1;
      if (callCount === 2) {
        await secondSaveGate;
      }
      return mutationResult('inventory.saveCountSession', input);
    };
    const user = userEvent.setup();
    render(<InventoryControlPanel currentSite={{ id: 'site-1', name: 'Main Store' }} />);

    await user.click(screen.getByRole('button', { name: 'New count' }));
    await user.click(screen.getByRole('checkbox', { name: 'Select Rice' }));
    await user.click(screen.getByRole('button', { name: 'Start count' }));

    const riceInput = await screen.findByLabelText('Counted quantity for Rice');
    await user.type(riceInput, '5');
    await user.tab();
    await waitFor(() => expect(mutationCalls['inventory.saveCountSession']).toHaveLength(1));

    // Editar a 6 y disparar el segundo autoguardado (en vuelo)
    await user.clear(riceInput);
    await user.type(riceInput, '6');
    await user.tab();
    await waitFor(() => expect(callCount).toBe(2));

    // Mientras 6 sigue en vuelo, el operador corrige a 7 y hace blur
    await user.clear(riceInput);
    await user.type(riceInput, '7');
    await user.tab();

    // Rechazar el guardado de 6 no debe borrar la edición más reciente (7) de la cola
    rejectSecondSave(new Error('Fallo transitorio en 6'));

    await waitFor(() => expect(mutationCalls['inventory.saveCountSession']).toHaveLength(3));
    expect(mutationCalls['inventory.saveCountSession']?.[2]).toEqual({
      id: 'count-1',
      version: 1,
      lines: [{ lineId: 'line-standard', countedQuantity: 7, version: 1 }],
    });
  });
});
