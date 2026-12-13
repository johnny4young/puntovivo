import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, within } from '@/test/utils';
import i18next from '@/i18n';

const mocks = vi.hoisted(() => ({
  create: vi.fn(),
  close: vi.fn(),
  setOverride: vi.fn(),
  invalidate: vi.fn(),
  refetch: vi.fn(),
  policyStatus: {
    businessDate: '2026-12-13',
    horizon: { lastEffectiveUntil: '2028-01-01', daysRemaining: 384 },
    policies: [
      {
        policyVersion: 'co-prepayroll-2027-h1-provisional-v1',
        legalStatus: 'provisional_pending_annual_decree',
        effectiveFrom: '2027-01-01',
        effectiveUntil: '2027-07-01',
        minimumMonthlyWage: 1_750_905,
        transportAssistance: 249_095,
      },
    ],
    overrides: {} as Record<
      string,
      { year: number; minimumMonthlyWage: number; transportAssistance: number; note: string }
    >,
  },
  data: { items: [], nextCursor: null } as {
    items: Array<Record<string, unknown>>;
    nextCursor: null | { fromDate: string; id: string };
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      workforce: {
        payroll: Object.assign(vi.fn(), {
          invalidate: mocks.invalidate,
          periods: { invalidate: mocks.invalidate },
          policy: { status: { invalidate: mocks.invalidate } },
        }),
      },
      auditLogs: { invalidate: mocks.invalidate },
    }),
    workforce: {
      payroll: {
        policy: {
          status: {
            useQuery: () => ({
              data: mocks.policyStatus,
              isPending: false,
              isFetching: false,
              error: null,
            }),
          },
          setAnnualOverride: {
            useMutation: (opts?: { onSuccess?: () => Promise<void> }) => ({
              mutateAsync: async (input: unknown) => {
                const res = await mocks.setOverride(input);
                await opts?.onSuccess?.();
                return res;
              },
              isPending: false,
            }),
          },
        },
        periods: {
          list: {
            useQuery: () => ({
              data: mocks.data,
              isPending: false,
              isFetching: false,
              error: null,
              refetch: mocks.refetch,
            }),
          },
        },
      },
    },
  },
}));
vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (path: string) => ({
    mutateAsync:
      path === 'workforce.payroll.periods.create'
        ? mocks.create
        : path === 'workforce.payroll.periods.close'
          ? mocks.close
          : vi.fn(),
    isPending: false,
  }),
}));

import { PayrollPeriodsPanel } from './PayrollPeriodsPanel';

beforeEach(async () => {
  await i18next.changeLanguage('en');
  mocks.create.mockReset().mockResolvedValue({ id: 'period-1', status: 'open', version: 1 });
  mocks.close.mockReset().mockResolvedValue({ id: 'period-1', status: 'closed', version: 2 });
  mocks.setOverride.mockReset().mockResolvedValue({
    year: 2027,
    minimumMonthlyWage: 1_900_000,
    transportAssistance: 270_000,
    note: 'Decree 2027',
  });
  mocks.policyStatus.overrides = {};
  mocks.invalidate.mockReset().mockResolvedValue(undefined);
  mocks.refetch.mockReset().mockResolvedValue(undefined);
  mocks.data = { items: [], nextCursor: null };
});

describe('PayrollPeriodsPanel', () => {
  it('creates a Colombia COP period with explicit half-open dates and evidence', async () => {
    const user = userEvent.setup();
    render(<PayrollPeriodsPanel onOpenRuns={vi.fn()} />);
    await user.click(screen.getByRole('button', { name: 'Create period' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText('First covered date'), '2026-08-01');
    await user.type(within(dialog).getByLabelText('Exclusive end date'), '2026-09-01');
    await user.type(within(dialog).getByLabelText('Pay date'), '2026-09-05');
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Reviewed August payroll period evidence'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(mocks.create).toHaveBeenCalledWith({
      countryCode: 'CO',
      currencyCode: 'COP',
      frequency: 'monthly',
      fromDate: '2026-08-01',
      untilDate: '2026-09-01',
      payDate: '2026-09-05',
      reason: 'Reviewed August payroll period evidence',
    });
  });

  it('closes the exact optimistic version only after an explicit private reason', async () => {
    mocks.data = {
      items: [
        {
          id: 'period-1',
          tenantId: 'tenant-1',
          countryCode: 'CO',
          frequency: 'monthly',
          fromDate: '2026-08-01',
          untilDate: '2026-09-01',
          payDate: '2026-09-05',
          currencyCode: 'COP',
          status: 'open',
          version: 4,
          createdReason: 'Reviewed creation',
          closedReason: null,
          createdByUserId: 'admin-1',
          closedByUserId: null,
          closedAt: null,
          createdAt: '2026-08-01T00:00:00.000Z',
          updatedAt: '2026-08-01T00:00:00.000Z',
        },
      ],
      nextCursor: null,
    };
    const user = userEvent.setup();
    render(<PayrollPeriodsPanel onOpenRuns={vi.fn()} />);
    await user.click(screen.getByRole('button', { name: 'Close period' }));
    const dialog = screen.getByRole('dialog');
    const closeButton = within(dialog).getByRole('button', { name: 'Close period' });
    expect(closeButton).toBeDisabled();
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Reconciled approved payroll evidence'
    );
    await user.click(closeButton);
    expect(mocks.close).toHaveBeenCalledWith({
      id: 'period-1',
      expectedVersion: 4,
      reason: 'Reconciled approved payroll evidence',
    });
  });

  it('rejects an overlong period before calling the server', async () => {
    const user = userEvent.setup();
    render(<PayrollPeriodsPanel onOpenRuns={vi.fn()} />);
    await user.click(screen.getByRole('button', { name: 'Create period' }));
    const dialog = screen.getByRole('dialog');
    await user.type(within(dialog).getByLabelText('First covered date'), '2026-08-01');
    await user.type(within(dialog).getByLabelText('Exclusive end date'), '2026-09-02');
    await user.type(within(dialog).getByLabelText('Pay date'), '2026-09-05');
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Reviewed invalid payroll period evidence'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save' }));
    expect(
      within(dialog).getByText('A pre-payroll period cannot exceed 31 calendar days.')
    ).toBeInTheDocument();
    expect(mocks.create).not.toHaveBeenCalled();
  });

  it('displays provisional 2027 policy parameters and saves an audited annual override', async () => {
    const user = userEvent.setup();
    render(<PayrollPeriodsPanel onOpenRuns={vi.fn()} />);

    const card = screen.getByTestId('payroll-annual-policy-card');
    expect(
      within(card).getByText('Provisional 2027 parameters (decree pending)')
    ).toBeInTheDocument();
    expect(within(card).getByText(/2027-12-31/)).toBeInTheDocument();

    await user.click(within(card).getByRole('button', { name: 'Confirm SMMLV & transport' }));
    const wageInput = within(card).getByLabelText('SMMLV (COP)');
    const transportInput = within(card).getByLabelText('Transport assistance (COP)');
    const noteInput = within(card).getByLabelText('Decree or reference');

    // Reject dot-formatted / blank transport inputs before calling server
    await user.clear(transportInput);
    await user.type(transportInput, '270.000');
    await user.type(noteInput, 'Decree 2027');
    await user.click(within(card).getByRole('button', { name: 'Save' }));
    expect(mocks.setOverride).not.toHaveBeenCalled();

    await user.clear(wageInput);
    await user.type(wageInput, '1900000');
    await user.clear(transportInput);
    await user.type(transportInput, '270000');
    await user.click(within(card).getByRole('button', { name: 'Save' }));

    expect(mocks.setOverride).toHaveBeenCalledWith({
      year: 2027,
      minimumMonthlyWage: 1_900_000,
      transportAssistance: 270_000,
      note: 'Decree 2027',
    });
  });
});
