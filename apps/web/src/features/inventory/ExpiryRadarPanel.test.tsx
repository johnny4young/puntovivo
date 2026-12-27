/**
 * ExpiryRadarPanel render + interaction contract.
 *
 * The panel merges two mocked reads (expiring lots + active suggestions),
 * preserves adopted lot value (legacy: on hand × unit cost) in rows and summary,
 * and drives the two mutations from the action column. The tier preview and
 * urgency tones are asserted through the row chips.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import i18n from '@/i18n';
import { render } from '@/test/utils';
import { setActiveTenantLocale } from '@/lib/utils';
import { __localeStoreForTests } from '@/features/locale/LocaleProvider';
import { ExpiryRadarPanel } from './ExpiryRadarPanel';

interface MockLot {
  id: string;
  siteId: string;
  productId: string;
  lotNumber: string;
  expiresAt: string | null;
  onHand: number;
  unitCost: number;
  carryingValueCents?: number | null;
  status: string;
  receivedAt: string;
  productName: string;
  isPharmacyMedicine: boolean;
}

const DAY_MS = 24 * 60 * 60 * 1000;
const inDays = (n: number) => new Date(Date.now() + n * DAY_MS).toISOString();

let mockExpiring: {
  data?: { items: MockLot[]; cutoff: string };
  isLoading: boolean;
  error: { message: string } | null;
};
let mockSuggestions: {
  data?: {
    items: Array<{
      id: string;
      productId: string;
      lotId: string;
      lotNumber: string;
      discountPct: number;
      lotExpiresAt: string | null;
      productName: string;
    }>;
  };
  isLoading: boolean;
  error: null;
};
let mockExpiryPromotions: {
  data: Array<{
    id: string;
    sourceLotId: string;
    name: string;
    status: 'active' | 'paused';
    discountPct: number;
    version: number;
  }>;
  isLoading: boolean;
  error: Error | null;
  refetch: ReturnType<typeof vi.fn>;
};
const invalidateExpiring = vi.fn(async () => undefined);
const suggestMutate = vi.fn();
const dismissMutate = vi.fn();
const activateMutate = vi.fn();
/** Every `expiring.useQuery` input, newest last ( window assertions). */
const expiringQueryInputs: Array<{ withinDays: number }> = [];

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      inventoryLots: {
        activeSuggestions: { invalidate: vi.fn(async () => undefined) },
        expiring: { invalidate: invalidateExpiring },
      },
      promotions: {
        expiryForLots: { invalidate: vi.fn(async () => undefined) },
        list: { invalidate: vi.fn(async () => undefined) },
      },
    }),
    inventoryLots: {
      expiring: {
        // record the input so the window-selector test can assert
        // the query actually re-runs with the picked sweep.
        useQuery: (input: { withinDays: number }) => {
          expiringQueryInputs.push(input);
          return mockExpiring;
        },
      },
      activeSuggestions: { useQuery: () => mockSuggestions },
      suggestDiscount: {
        useMutation: () => ({ mutate: suggestMutate, isPending: false }),
      },
      dismissSuggestion: {
        useMutation: () => ({ mutate: dismissMutate, isPending: false }),
      },
    },
    promotions: {
      expiryForLots: { useQuery: () => mockExpiryPromotions },
      activateExpirySuggestion: {
        useMutation: () => ({ mutate: activateMutate, isPending: false }),
      },
    },
  },
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: vi.fn(), error: vi.fn(), info: vi.fn(), warning: vi.fn() }),
}));

// the panel previews the percent from the tenant's tuned ladder
// (auth.me session payload). Default to an untuned tenant so the existing
// assertions keep exercising the fallback ladder.
let mockTenantSettings: {
  businessType?: 'retail' | 'pharmacy';
  discount?: { expiryTiers: Array<{ maxDays: number; pct: number }> };
} = {};
vi.mock('@/features/tenant/TenantProvider', () => ({
  useTenant: () => ({ tenantSettings: mockTenantSettings }),
}));

function makeLot(overrides: Partial<MockLot>): MockLot {
  return {
    id: 'lot-1',
    siteId: 'site-1',
    productId: 'p-1',
    lotNumber: 'L-001',
    expiresAt: inDays(5),
    onHand: 10,
    unitCost: 4,
    status: 'active',
    receivedAt: new Date().toISOString(),
    productName: 'Yogur Fresa',
    isPharmacyMedicine: false,
    ...overrides,
  };
}

describe('ExpiryRadarPanel', () => {
  afterEach(() => {
    setActiveTenantLocale(null);
    act(() => __localeStoreForTests.getState().reset());
    vi.restoreAllMocks();
  });

  beforeEach(async () => {
    await i18n.changeLanguage('en');
    vi.clearAllMocks();
    expiringQueryInputs.length = 0;
    mockTenantSettings = {};
    mockExpiring = {
      data: { items: [], cutoff: inDays(30) },
      isLoading: false,
      error: null,
    };
    mockSuggestions = { data: { items: [] }, isLoading: false, error: null };
    mockExpiryPromotions = {
      data: [],
      isLoading: false,
      error: null,
      refetch: vi.fn(),
    };
  });

  it.each([
    {
      language: 'en',
      locale: 'en-US',
      dateFormatShort: 'MM/dd/yyyy',
      calendarDate: '09/30/2026',
      instantDate: '09/29/2026',
    },
    {
      language: 'es',
      locale: 'es-CO',
      dateFormatShort: 'dd/MM/yyyy',
      calendarDate: '30/09/2026',
      instantDate: '29/09/2026',
    },
  ])('renders lot calendar dates without a Bogota timezone shift ($language)', async scenario => {
    // The radar now hides lots that expired on the live clock. Pin the clock
    // before these fixed fixture dates so the test cannot age into a failure.
    vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-09-20T15:00:00.000Z'));
    await i18n.changeLanguage(scenario.language);
    setActiveTenantLocale({
      locale: scenario.locale,
      currency: 'COP',
      displayDecimals: 0,
      timezone: 'America/Bogota',
      dateFormatShort: scenario.dateFormatShort,
    });
    mockExpiring.data = {
      items: [
        makeLot({ id: 'calendar-lot', lotNumber: 'CALENDAR-LOT', expiresAt: '2026-09-30' }),
        makeLot({
          id: 'instant-lot',
          lotNumber: 'INSTANT-LOT',
          expiresAt: '2026-09-30T02:00:00.000Z',
        }),
      ],
      cutoff: '2026-10-25T00:00:00.000Z',
    };

    render(<ExpiryRadarPanel />);

    expect(
      within(screen.getByRole('row', { name: /CALENDAR-LOT/ })).getByText(scenario.calendarDate)
    ).toBeInTheDocument();
    expect(
      within(screen.getByRole('row', { name: /INSTANT-LOT/ })).getByText(scenario.instantDate)
    ).toBeInTheDocument();
  });

  it.each([
    { language: 'en', title: 'Correct the business timezone in Company settings.' },
    { language: 'es', title: 'Ajuste la zona horaria en Empresa.' },
  ])(
    'fails closed instead of crashing for a legacy invalid tenant zone ($language)',
    async scenario => {
      // Keep the fixed-date lot unexpired regardless of the real date.
      vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-09-20T15:00:00.000Z'));
      await i18n.changeLanguage(scenario.language);
      act(() =>
        __localeStoreForTests.getState().setResolved({
          ...__localeStoreForTests.getState().resolved,
          timezone: 'Unsupported/Legacy_Zone',
        })
      );
      mockExpiring.data = {
        items: [makeLot({ id: 'legacy-zone-lot', expiresAt: '2026-09-30' })],
        cutoff: '2026-10-25T00:00:00.000Z',
      };

      render(<ExpiryRadarPanel />);

      expect(screen.getByText(scenario.title)).toBeVisible();
      expect(screen.queryByTestId('expiry-suggest-legacy-zone-lot')).not.toBeInTheDocument();
      expect(suggestMutate).not.toHaveBeenCalled();

      act(() =>
        __localeStoreForTests.getState().setResolved({
          ...__localeStoreForTests.getState().resolved,
          timezone: 'America/Bogota',
        })
      );
      expect(screen.queryByText(scenario.title)).not.toBeInTheDocument();
      expect(screen.getByTestId('expiry-suggest-legacy-zone-lot')).toBeVisible();
    }
  );

  it('uses tenant calendar days for date-only badges and tiers after local evening', () => {
    // 00:30 UTC is still September 25 in Bogota. The calendar lot is five
    // business days away; the timestamp is only four elapsed days away.
    vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2026-09-26T00:30:00.000Z'));
    __localeStoreForTests.getState().setResolved({
      ...__localeStoreForTests.getState().resolved,
      timezone: 'America/Bogota',
    });
    mockTenantSettings = {
      discount: {
        expiryTiers: [
          { maxDays: 4, pct: 40 },
          { maxDays: 5, pct: 20 },
        ],
      },
    };
    mockExpiring.data = {
      items: [
        makeLot({ id: 'calendar-boundary', expiresAt: '2026-09-30' }),
        makeLot({ id: 'instant-boundary', expiresAt: '2026-09-30T00:00:00.000Z' }),
      ],
      cutoff: '2026-10-25T00:00:00.000Z',
    };

    render(<ExpiryRadarPanel />);

    expect(screen.getByTestId('expiry-days-calendar-boundary')).toHaveTextContent('in 5 days');
    expect(screen.getByTestId('expiry-suggest-calendar-boundary')).toHaveTextContent(
      'Suggest -20%'
    );
    expect(screen.getByTestId('expiry-days-instant-boundary')).toHaveTextContent('in 4 days');
    expect(screen.getByTestId('expiry-suggest-instant-boundary')).toHaveTextContent('Suggest -40%');
  });

  it('refreshes a long-open calendar badge and preview after tenant midnight', () => {
    let clock = Date.parse('2026-09-26T04:59:30.000Z'); // Bogotá Sep 25 23:59
    vi.spyOn(Date, 'now').mockImplementation(() => clock);
    __localeStoreForTests.getState().setResolved({
      ...__localeStoreForTests.getState().resolved,
      timezone: 'America/Bogota',
    });
    mockTenantSettings = {
      discount: {
        expiryTiers: [
          { maxDays: 5, pct: 20 },
          { maxDays: 6, pct: 10 },
        ],
      },
    };
    mockExpiring.data = {
      items: [
        makeLot({ id: 'rollover-lot', expiresAt: '2026-10-01' }),
        makeLot({ id: 'instant-rollover', expiresAt: '2026-09-26T05:00:00.000Z' }),
      ],
      cutoff: '2026-10-25T00:00:00.000Z',
    };

    render(<ExpiryRadarPanel />);
    expect(screen.getByTestId('expiry-days-rollover-lot')).toHaveTextContent('in 6 days');
    expect(screen.getByTestId('expiry-suggest-rollover-lot')).toHaveTextContent('Suggest -10%');
    expect(screen.getByTestId('expiry-days-instant-rollover')).toBeVisible();

    clock = Date.parse('2026-09-26T05:00:30.000Z'); // Bogotá Sep 26 00:00
    act(() => {
      window.dispatchEvent(new Event('focus'));
    });
    expect(screen.getByTestId('expiry-days-rollover-lot')).toHaveTextContent('in 5 days');
    expect(screen.getByTestId('expiry-suggest-rollover-lot')).toHaveTextContent('Suggest -20%');
    expect(screen.queryByTestId('expiry-days-instant-rollover')).not.toBeInTheDocument();
    expect(invalidateExpiring).toHaveBeenCalledTimes(1);
  });

  it('does not send a stale instant-lot suggestion before the next clock tick', async () => {
    let clock = Date.parse('2026-09-26T04:59:30.000Z');
    vi.spyOn(Date, 'now').mockImplementation(() => clock);
    mockExpiring.data = {
      items: [makeLot({ id: 'instant-submit', expiresAt: '2026-09-26T05:00:00.000Z' })],
      cutoff: '2026-10-25T00:00:00.000Z',
    };
    const user = userEvent.setup();
    render(<ExpiryRadarPanel />);
    const action = screen.getByTestId('expiry-suggest-instant-submit');
    expect(action).toBeVisible();

    clock = Date.parse('2026-09-26T05:00:01.000Z');
    await user.click(action);
    expect(suggestMutate).not.toHaveBeenCalled();
    expect(screen.queryByTestId('expiry-suggest-instant-submit')).not.toBeInTheDocument();
  });

  // the row preview follows the tenant's ladder, not a hardcode.
  it('previews the percent from the tenant tuned ladder', () => {
    mockTenantSettings = {
      discount: {
        expiryTiers: [
          { maxDays: 3, pct: 40 },
          { maxDays: 10, pct: 15 },
        ],
      },
    };
    mockExpiring.data = {
      items: [makeLot({ id: 'lot-t', expiresAt: inDays(5) })],
      cutoff: inDays(30),
    };
    render(<ExpiryRadarPanel />);

    // 5 days out: default ladder would say -30%, the tuned one says -15%.
    expect(screen.getByTestId('expiry-suggest-lot-t')).toHaveTextContent('Suggest -15%');
  });

  it('offers no CTA for a lot outside the tuned ladder window', () => {
    mockTenantSettings = { discount: { expiryTiers: [{ maxDays: 3, pct: 40 }] } };
    mockExpiring.data = {
      items: [makeLot({ id: 'lot-far', expiresAt: inDays(20) })],
      cutoff: inDays(30),
    };
    render(<ExpiryRadarPanel />);

    expect(screen.queryByTestId('expiry-suggest-lot-far')).not.toBeInTheDocument();
  });

  it('prices the risk per row and in the summary, with the urgency chip', () => {
    mockExpiring.data = {
      items: [
        makeLot({ id: 'lot-1', productName: 'Yogur Fresa', onHand: 10, unitCost: 4 }),
        makeLot({
          id: 'lot-2',
          productId: 'p-2',
          productName: 'Queso Campesino',
          lotNumber: 'L-002',
          expiresAt: inDays(20),
          onHand: 5,
          unitCost: 10,
        }),
      ],
      cutoff: inDays(30),
    };
    render(<ExpiryRadarPanel />);

    // Row risk: 10×4 and 5×10.
    expect(screen.getByTestId('expiry-risk-lot-1')).toHaveTextContent('$40.00');
    expect(screen.getByTestId('expiry-risk-lot-2')).toHaveTextContent('$50.00');
    // Summary total 90 (the KpiTile renders the formatted figure).
    expect(screen.getByText('$90.00')).toBeInTheDocument();
    // Urgency chips: 5 days → danger tier text, 20 days → in 20 days.
    expect(screen.getByTestId('expiry-days-lot-1')).toHaveTextContent('in 5 days');
    expect(screen.getByTestId('expiry-days-lot-2')).toHaveTextContent('in 20 days');
  });
  it('keeps adopted lot cents instead of recreating value from rounded unit cost', () => {
    mockExpiring.data = {
      items: [
        makeLot({ id: 'exact', onHand: 3.001, unitCost: 0.33, carryingValueCents: 100 }),
        makeLot({ id: 'zero', onHand: 1, unitCost: 10, carryingValueCents: 0 }),
      ],
      cutoff: inDays(30),
    };
    render(<ExpiryRadarPanel />);
    expect(screen.getByTestId('expiry-risk-exact')).toHaveTextContent('$1.00');
    expect(screen.getByTestId('expiry-risk-zero')).toHaveTextContent('$0.00');
  });

  it('fires the suggest mutation with the lot id from the CTA', async () => {
    const user = userEvent.setup();
    mockExpiring.data = {
      items: [makeLot({ id: 'lot-9', expiresAt: inDays(3) })],
      cutoff: inDays(30),
    };
    render(<ExpiryRadarPanel />);

    const cta = screen.getByTestId('expiry-suggest-lot-9');
    // 3 days out → tier 1 preview (-30%).
    expect(cta).toHaveTextContent('Suggest -30%');
    await user.click(cta);
    expect(suggestMutate).toHaveBeenCalledWith({ lotId: 'lot-9' });
  });

  it('shows the active badge and dismisses through it', async () => {
    const user = userEvent.setup();
    const lot = makeLot({ id: 'lot-5' });
    mockExpiring.data = { items: [lot], cutoff: inDays(30) };
    mockSuggestions.data = {
      items: [
        {
          id: 's-5',
          productId: lot.productId,
          lotId: 'lot-5',
          lotNumber: lot.lotNumber,
          discountPct: 30,
          lotExpiresAt: lot.expiresAt,
          productName: lot.productName,
        },
      ],
    };
    render(<ExpiryRadarPanel />);

    expect(screen.getByTestId('expiry-active-lot-5')).toHaveTextContent('Active -30%');
    expect(screen.queryByTestId('expiry-suggest-lot-5')).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(dismissMutate).toHaveBeenCalledWith({ suggestionId: 's-5' });
  });

  it('requires explicit approval before a suggestion becomes a checkout promotion', async () => {
    const user = userEvent.setup();
    const lot = makeLot({ id: 'lot-approve' });
    mockExpiring.data = { items: [lot], cutoff: inDays(30) };
    mockSuggestions.data = {
      items: [
        {
          id: 'suggestion-approve',
          productId: lot.productId,
          lotId: lot.id,
          lotNumber: lot.lotNumber,
          discountPct: 30,
          lotExpiresAt: lot.expiresAt,
          productName: lot.productName,
        },
      ],
    };
    render(<ExpiryRadarPanel />);

    await user.click(screen.getByTestId('expiry-activate-lot-approve'));
    expect(activateMutate).toHaveBeenCalledWith({ suggestionId: 'suggestion-approve' });
  });

  it('keeps pharmacy expiry suggestions informational instead of offering a doomed activation', () => {
    const lot = makeLot({ id: 'lot-pharmacy' });
    mockTenantSettings = { businessType: 'pharmacy' };
    mockExpiring.data = { items: [lot], cutoff: inDays(30) };
    mockSuggestions.data = {
      items: [
        {
          id: 'suggestion-pharmacy',
          productId: lot.productId,
          lotId: lot.id,
          lotNumber: lot.lotNumber,
          discountPct: 30,
          lotExpiresAt: lot.expiresAt,
          productName: lot.productName,
        },
      ],
    };

    render(<ExpiryRadarPanel />);

    expect(screen.getByTestId('expiry-pharmacy-informational-lot-pharmacy')).toHaveTextContent(
      'Informational only under pharmacy policy'
    );
    expect(screen.queryByTestId('expiry-activate-lot-pharmacy')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Dismiss' })).toBeEnabled();
  });

  it('keeps a medicine suggestion informational after the tenant leaves the pharmacy preset', () => {
    const lot = makeLot({ id: 'lot-profiled-medicine', isPharmacyMedicine: true });
    mockTenantSettings = { businessType: 'retail' };
    mockExpiring.data = { items: [lot], cutoff: inDays(30) };
    mockSuggestions.data = {
      items: [
        {
          id: 'suggestion-profiled-medicine',
          productId: lot.productId,
          lotId: lot.id,
          lotNumber: lot.lotNumber,
          discountPct: 30,
          lotExpiresAt: lot.expiresAt,
          productName: lot.productName,
        },
      ],
    };

    render(<ExpiryRadarPanel />);

    expect(screen.getByTestId('expiry-pharmacy-informational-lot-profiled-medicine')).toBeVisible();
    expect(screen.queryByTestId('expiry-activate-lot-profiled-medicine')).not.toBeInTheDocument();
  });

  it('shows a converted promotion and never offers the lot as a new suggestion', () => {
    const lot = makeLot({ id: 'lot-converted' });
    mockExpiring.data = { items: [lot], cutoff: inDays(30) };
    mockExpiryPromotions.data = [
      {
        id: 'promotion-1',
        sourceLotId: lot.id,
        name: 'Expiry offer',
        status: 'paused',
        discountPct: 30,
        version: 2,
      },
    ];
    render(<ExpiryRadarPanel />);

    expect(screen.getByTestId('expiry-promotion-lot-converted')).toHaveTextContent(
      'Promotion paused -30%'
    );
    expect(screen.queryByTestId('expiry-suggest-lot-converted')).not.toBeInTheDocument();
  });

  it('renders the empty state when nothing expires in the window', () => {
    render(<ExpiryRadarPanel />);
    expect(screen.getByText('Nothing expiring soon')).toBeInTheDocument();
    expect(
      screen.getByText('No lots with stock expire within the next 30 days.')
    ).toBeInTheDocument();
  });

  // the window selector drives the query input and the copy.
  it('defaults to the 30-day sweep and re-queries on a window change', async () => {
    const user = userEvent.setup();
    render(<ExpiryRadarPanel />);

    expect(screen.getByTestId('expiry-window-30')).toHaveAttribute('aria-pressed', 'true');
    expect(expiringQueryInputs.at(-1)).toEqual({ withinDays: 30 });

    await user.click(screen.getByTestId('expiry-window-7'));
    expect(screen.getByTestId('expiry-window-7')).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('expiry-window-30')).toHaveAttribute('aria-pressed', 'false');
    // The query re-runs with the picked window (the key carries it).
    expect(expiringQueryInputs.at(-1)).toEqual({ withinDays: 7 });
    // And the empty-state copy follows the selection.
    expect(
      screen.getByText('No lots with stock expire within the next 7 days.')
    ).toBeInTheDocument();
  });
});
