import { act, fireEvent, render, screen } from '@/test/utils';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useLocation } from 'react-router';
import i18next from '@/i18n';
import { assertNoA11yViolations } from '@/test/a11y';
import { CompanyReadinessCard } from '../CompanyReadinessCard';
import type { CompanyReadiness } from '../companyGuidedSetup';

interface ReadinessQueryState {
  data?: CompanyReadiness | undefined;
  isLoading: boolean;
  error: { message: string } | null;
  refetch: () => Promise<void>;
}

const readinessQueryRef: { current: ReadinessQueryState } = {
  current: {
    data: undefined,
    isLoading: true,
    error: null,
    refetch: vi.fn(async () => undefined),
  },
};

const acknowledgeMutate = vi.fn();
const acknowledgeState = { isPending: false };
let mockSellingRoute: '/sales' | '/touch' = '/sales';
let mockSellingRouteResolving = false;

vi.mock('@/features/auth/useSellingRoute', () => ({
  useSellingRoute: () => ({ route: mockSellingRoute, isResolving: mockSellingRouteResolving }),
}));

function LocationProbe() {
  const location = useLocation();
  return <output data-testid="location-probe">{`${location.pathname}${location.search}`}</output>;
}

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      setupReadiness: { get: { invalidate: vi.fn(async () => undefined) } },
    }),
    setupReadiness: {
      get: {
        useQuery: () => readinessQueryRef.current,
      },
    },
    companies: {
      acknowledgeSetup: {
        useMutation: (options: { onSuccess?: () => Promise<void> | void }) => ({
          mutate: () => {
            acknowledgeMutate();
            void options.onSuccess?.();
          },
          isPending: acknowledgeState.isPending,
        }),
      },
    },
  },
}));

function sampleSections(): CompanyReadiness['sections'] {
  return [
    { id: 'locale', status: 'ready', cta: { route: '/company', tab: 'locale' } },
    { id: 'sites', status: 'ready', cta: { route: '/sites' } },
    { id: 'fiscal', status: 'blocker', cta: { route: '/company', tab: 'fiscal' } },
    {
      id: 'peripherals',
      status: 'optional-pending',
      cta: { route: '/peripherals' },
    },
    { id: 'payments', status: 'ready', cta: { route: '/company', tab: 'payments' } },
    { id: 'modules', status: 'ready', cta: { route: '/company', tab: 'modules' } },
    { id: 'users', status: 'optional-pending', cta: { route: '/users' } },
    { id: 'ai', status: 'not-applicable', cta: null },
    { id: 'catalog', status: 'blocker', cta: { route: '/products' } },
    {
      id: 'cashSession',
      status: 'optional-pending',
      cta: { route: '/sales' },
    },
    { id: 'sync', status: 'ready', cta: { route: '/operations' } },
    { id: 'businessType', status: 'ready', cta: { route: '/company', tab: 'readiness' } },
  ];
}

function setReadiness(overrides: Partial<CompanyReadiness> = {}): CompanyReadiness {
  const data: CompanyReadiness = {
    score: 60,
    blockerCount: 2,
    sections: sampleSections(),
    acknowledgedAt: null,
    // step zero already answered by default: the suites here exercise the
    // later steps, and the picker owns its own test.
    businessType: 'retail',
    numberingGaps: [],
    ...overrides,
  };
  readinessQueryRef.current = {
    data,
    isLoading: false,
    error: null,
    refetch: vi.fn(async () => undefined),
  };
  return data;
}

describe('CompanyReadinessCard', () => {
  beforeEach(async () => {
    await i18next.changeLanguage('en');
    mockSellingRoute = '/sales';
    mockSellingRouteResolving = false;
    acknowledgeMutate.mockReset();
    acknowledgeState.isPending = false;
    readinessQueryRef.current = {
      data: undefined,
      isLoading: true,
      error: null,
      refetch: vi.fn(async () => undefined),
    };
  });

  it('renders loading and recoverable error states', () => {
    const { unmount } = render(<CompanyReadinessCard />);
    expect(screen.getByText(/Setup readiness/i)).toBeInTheDocument();
    unmount();

    readinessQueryRef.current = {
      data: undefined,
      isLoading: false,
      error: { message: 'boom' },
      refetch: vi.fn(async () => undefined),
    };
    render(<CompanyReadinessCard />);
    expect(screen.getByRole('button', { name: /retry|reintentar/i })).toBeInTheDocument();
  });

  it('lists missing numbering per site and hides the panel when every site is covered', () => {
    setReadiness({
      numberingGaps: [
        { siteId: 'north', siteName: 'North store', documentTypes: ['sale', 'quotation'] },
      ],
    });
    const { unmount } = render(<CompanyReadinessCard />);
    expect(
      screen.getByText('North store — missing: Sales (required), Quotations')
    ).toBeInTheDocument();
    expect(
      screen.getByText(/^Sales numbering is required at each active site/)
    ).toBeInTheDocument();
    unmount();

    setReadiness({ numberingGaps: [] });
    render(<CompanyReadinessCard />);
    expect(screen.queryByText(/^Sales numbering is required at each active site/)).toBeNull();
  });

  it('does not report completed setup before a payload exists', () => {
    readinessQueryRef.current.isLoading = false;
    render(<CompanyReadinessCard />);
    expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
    expect(screen.queryByTestId('company-readiness-ready')).not.toBeInTheDocument();
  });

  describe.each(['en', 'es'] as const)('progress in %s', language => {
    const progressLabel = (ready: number, total: number) =>
      language === 'en'
        ? `${ready} of ${total} required areas done`
        : `${ready} de ${total} áreas obligatorias listas`;

    function expectProgress(ready: number, total = 2) {
      const label = progressLabel(ready, total);
      const progress = screen.getByRole('progressbar', { name: new RegExp(`^${label}`) });
      expect(progress).toHaveAttribute('aria-valuemin', '0');
      expect(progress).toHaveAttribute('aria-valuemax', String(total));
      expect(progress).toHaveAttribute('aria-valuenow', String(ready));
      expect(progress.firstElementChild).toHaveStyle({ width: `${(ready / total) * 100}%` });
      expect(screen.getByTestId('company-readiness-progress')).toHaveTextContent(label);
      expect(
        screen.getByText(
          language === 'en' ? /^There are 6 clear areas covering/ : /^Hay 6 áreas claras que reúnen/
        )
      ).toBeInTheDocument();
    }

    beforeEach(async () => {
      await i18next.changeLanguage(language);
    });

    it('counts only required areas as progress and lists the rest apart', () => {
      setReadiness({
        businessType: null,
        blockerCount: 1,
        sections: sampleSections().map(section => {
          if (section.id === 'businessType') return { ...section, status: 'optional-pending' };
          if (section.id === 'fiscal') return { ...section, status: 'not-applicable', cta: null };
          if (section.id === 'payments') return { ...section, status: 'warning' };
          return section;
        }),
      });
      render(<CompanyReadinessCard />, { initialEntries: ['/company?step=business'] });

      expectProgress(1);
      expect(screen.getByTestId('company-readiness-progress')).toHaveTextContent(
        language === 'en' ? '1 to review · 3 optional' : '1 por revisar · 3 opcionales'
      );
      expect(screen.getAllByTestId(/^company-guided-step-/)).toHaveLength(4);
      fireEvent.click(screen.getByTestId('company-guided-optional-toggle'));
      expect(screen.getAllByTestId(/^company-guided-step-/)).toHaveLength(6);
      for (const [id, status] of [
        ['businessType', 'optional'],
        ['business', 'ready'],
        ['selling', 'blocker'],
        ['fiscal', 'not-applicable'],
        ['payments', 'warning'],
        ['devices', 'optional'],
      ]) {
        expect(screen.getByTestId(`company-guided-step-${id}`)).toHaveAttribute(
          'data-status',
          status
        );
      }
      // A missing required step says so once, not as kind and status twice.
      expect(screen.getByTestId('company-guided-step-selling')).toHaveTextContent(
        language === 'en' ? /Required(?! · Required)/ : /Obligatoria(?! · Obligatori)/
      );
      expect(screen.getByTestId('company-guided-step-selling')).not.toHaveTextContent(
        language === 'en' ? 'Required · Required' : 'Obligatoria · Obligatorio'
      );
      expect(screen.getByTestId('company-readiness-cta-catalog')).toBeInTheDocument();
      expect(screen.queryByTestId('company-readiness-ready')).not.toBeInTheDocument();
    });

    it('keeps an unconfigured business at zero and exposes its first required action', () => {
      setReadiness({
        businessType: null,
        blockerCount: 3,
        sections: sampleSections().map(section => ({
          ...section,
          status: ['locale', 'sites', 'catalog'].includes(section.id)
            ? 'blocker'
            : 'optional-pending',
        })),
      });
      render(<CompanyReadinessCard />);

      expectProgress(0);
      expect(screen.getByTestId('company-readiness-cta-locale')).toBeInTheDocument();
      expect(screen.queryByTestId('company-readiness-acknowledge')).not.toBeInTheDocument();
    });

    it('uses the same total at completion without changing the operational readiness claim', () => {
      setReadiness({
        blockerCount: 0,
        sections: sampleSections().map(section => ({ ...section, status: 'ready' })),
      });
      render(<CompanyReadinessCard />, { initialEntries: ['/company?step=business'] });

      expectProgress(2);
      expect(screen.getByTestId('company-readiness-ready')).toHaveTextContent(
        language === 'en' ? 'Operational base ready' : 'Base operativa lista'
      );
      expect(screen.getByTestId('company-readiness-acknowledge')).toBeInTheDocument();
    });

    it('recomputes progress and the next action when profile and site readiness change', () => {
      const sections = sampleSections().map(section => {
        if (section.id === 'businessType')
          return { ...section, status: 'optional-pending' as const };
        if (section.status === 'blocker') return { ...section, status: 'ready' as const };
        return section;
      });
      setReadiness({ businessType: null, blockerCount: 0, sections });
      const { rerender } = render(<CompanyReadinessCard />, {
        initialEntries: ['/company?step=business'],
      });
      expectProgress(2);
      expect(screen.getByTestId('company-readiness-ready')).toBeInTheDocument();

      setReadiness({
        businessType: 'retail',
        blockerCount: 0,
        sections: sections.map(section =>
          section.id === 'businessType' ? { ...section, status: 'ready' } : section
        ),
      });
      rerender(<CompanyReadinessCard />);
      expectProgress(2);

      setReadiness({
        businessType: 'retail',
        blockerCount: 1,
        sections: sections.map(section => {
          if (section.id === 'businessType') return { ...section, status: 'ready' };
          if (section.id === 'sites') return { ...section, status: 'blocker' };
          return section;
        }),
      });
      rerender(<CompanyReadinessCard />);
      expectProgress(1);
      expect(screen.getByTestId('company-readiness-cta-sites')).toBeInTheDocument();
      expect(screen.queryByTestId('company-readiness-ready')).not.toBeInTheDocument();
    });
  });

  it('shows primary Day-1 areas upfront and tucks optional steps behind a disclosure until acknowledged', () => {
    setReadiness();
    render(<CompanyReadinessCard />);

    for (const step of ['businessType', 'business', 'selling', 'fiscal']) {
      expect(screen.getByTestId(`company-guided-step-${step}`)).toBeInTheDocument();
    }
    expect(screen.getAllByTestId(/^company-guided-step-/)).toHaveLength(4);
    expect(screen.queryByTestId('company-guided-step-payments')).not.toBeInTheDocument();
    expect(screen.queryByTestId('company-guided-step-devices')).not.toBeInTheDocument();

    fireEvent.click(screen.getByTestId('company-guided-optional-toggle'));
    expect(screen.getAllByTestId(/^company-guided-step-/)).toHaveLength(6);
    expect(screen.getByTestId('company-guided-step-selling')).toHaveAttribute(
      'data-status',
      'blocker'
    );
    expect(screen.getByTestId('company-guided-step-business')).toHaveAttribute(
      'data-status',
      'ready'
    );
    expect(screen.getByTestId('company-readiness-cta-catalog')).toBeInTheDocument();
    expect(screen.queryByTestId('company-readiness-cta-fiscal')).not.toBeInTheDocument();
    expect(screen.queryByTestId('company-readiness-acknowledge')).not.toBeInTheDocument();
    expect(screen.queryByText('AI features')).not.toBeInTheDocument();
    expect(screen.queryByText('Sync')).not.toBeInTheDocument();
  });

  it('lets the operator expand and inspect an optional area on Day 1 or via direct deep link', () => {
    setReadiness({
      blockerCount: 0,
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    const { unmount } = render(<CompanyReadinessCard />);

    // Day-1 default focuses on Selling rather than jumping to Devices, with 3 optional steps collapsed.
    expect(screen.getAllByTestId(/^company-guided-step-/)).toHaveLength(3);
    expect(screen.getByTestId('company-guided-detail-selling')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('company-guided-optional-toggle'));
    fireEvent.click(screen.getByTestId('company-guided-step-devices'));

    expect(screen.getByTestId('company-guided-detail-devices')).toBeInTheDocument();
    expect(screen.getByText('Peripherals')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Configure if needed' })).toBeInTheDocument();

    // Collapsing while an optional step is active returns focus to the primary Day-1 step.
    fireEvent.click(screen.getByTestId('company-guided-optional-toggle'));
    expect(screen.queryByTestId('company-guided-step-devices')).not.toBeInTheDocument();
    expect(screen.getByTestId('company-guided-detail-selling')).toBeInTheDocument();
    unmount();

    // Direct URL deep link to an optional step auto-expands the optional group and keeps it open when inspecting a primary step.
    render(<CompanyReadinessCard />, { initialEntries: ['/company?step=devices'] });
    expect(screen.getByTestId('company-guided-step-devices')).toBeInTheDocument();
    expect(screen.getByTestId('company-guided-detail-devices')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('company-guided-step-business'));
    expect(screen.getByTestId('company-guided-step-devices')).toBeInTheDocument();
  });

  it('normalizes the legacy readiness tab before selecting a guided step', () => {
    setReadiness({
      blockerCount: 0,
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    render(
      <>
        <CompanyReadinessCard />
        <LocationProbe />
      </>,
      { initialEntries: ['/company?tab=readiness'] }
    );

    fireEvent.click(screen.getByTestId('company-guided-optional-toggle'));
    fireEvent.click(screen.getByTestId('company-guided-step-devices'));

    expect(screen.getByTestId('location-probe')).toHaveTextContent('/company?step=devices');
  });

  it('acknowledges setup only after required blockers are resolved', async () => {
    setReadiness({
      blockerCount: 0,
      score: 90,
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    render(<CompanyReadinessCard />);

    expect(screen.getByTestId('company-readiness-ready')).toBeInTheDocument();
    await act(async () => {
      fireEvent.click(screen.getByTestId('company-readiness-acknowledge'));
    });
    expect(acknowledgeMutate).toHaveBeenCalledOnce();
  });

  it('keeps the sales continuation available after setup was acknowledged', () => {
    setReadiness({
      blockerCount: 0,
      acknowledgedAt: '2026-07-28T12:00:00.000Z',
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    render(<CompanyReadinessCard />);

    expect(screen.queryByTestId('company-readiness-acknowledge')).not.toBeInTheDocument();
    expect(screen.getByTestId('company-readiness-continue')).toBeInTheDocument();
    expect(screen.getAllByTestId(/^company-guided-step-/)).toHaveLength(6);
    expect(screen.queryByTestId('company-guided-optional-toggle')).not.toBeInTheDocument();
  });

  it('routes touch-register verticals to /touch when continuing to sell', () => {
    mockSellingRoute = '/touch';
    setReadiness({
      blockerCount: 0,
      acknowledgedAt: '2026-07-28T12:00:00.000Z',
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    render(
      <>
        <CompanyReadinessCard />
        <LocationProbe />
      </>,
      { initialEntries: ['/company'] }
    );

    fireEvent.click(screen.getByTestId('company-readiness-continue'));

    expect(screen.getByTestId('location-probe')).toHaveTextContent('/touch');
  });

  it('holds the continue action until the selling route resolves', () => {
    mockSellingRouteResolving = true;
    setReadiness({
      blockerCount: 0,
      acknowledgedAt: '2026-07-28T12:00:00.000Z',
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    render(<CompanyReadinessCard />);

    expect(screen.getByTestId('company-readiness-continue')).toBeDisabled();
  });

  it('passes axe-core WCAG 2 AA on the guided happy path', async () => {
    setReadiness({
      blockerCount: 0,
      score: 90,
      sections: sampleSections().map(section =>
        section.status === 'blocker' ? { ...section, status: 'ready' } : section
      ),
    });
    const { container } = render(<CompanyReadinessCard />);
    await assertNoA11yViolations(container);
    fireEvent.click(screen.getByTestId('company-guided-optional-toggle'));
    await assertNoA11yViolations(container);
  });
});
