/**
 * DayCloseSummaryModal render contract.
 *
 * The payload arrives pre-gated from the server, so the component contract
 * is purely presentational: render what the payload carries, hide owner-only
 * margin/pulse data when those fields are null (cashier view), celebrate the
 * streak only when it is positive, and keep the single "Done" exit.
 */
import { act, screen } from '@testing-library/react';
import userEvent, { type UserEvent } from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';
import { render } from '@/test/utils';
import { DayCloseSummaryModal } from './DayCloseSummaryModal';

interface MockQueryState {
  data: unknown;
  isPending: boolean;
  isError: boolean;
}

let mockQueryState: MockQueryState;
const invalidateSummary = vi.fn().mockResolvedValue(undefined);
const invalidateChecklist = vi.fn().mockResolvedValue(undefined);
const toastSuccess = vi.fn();
const submitNoteMutate = vi.fn();
let isSubmitPending = false;
let capturedSubmitOptions:
  | {
      onSuccess?: (saved: {
        sessionId: string;
        cashierClosingNote: string;
        cashierClosingNoteAt: string;
      }) => Promise<void> | void;
      onError?: (error: unknown) => void;
    }
  | undefined;

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({ success: toastSuccess, error: vi.fn() }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    _path: string,
    options?: {
      onSuccess?: (saved: {
        sessionId: string;
        cashierClosingNote: string;
        cashierClosingNoteAt: string;
      }) => Promise<void> | void;
      onError?: (error: unknown) => void;
    }
  ) => {
    capturedSubmitOptions = options;
    return { mutate: submitNoteMutate, isPending: isSubmitPending };
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      cashSessions: {
        dayCloseSummary: { invalidate: invalidateSummary },
      },
      reports: {
        dayClose: {
          checklist: { invalidate: invalidateChecklist },
        },
      },
    }),
    cashSessions: {
      dayCloseSummary: {
        useQuery: () => mockQueryState,
      },
    },
  },
}));

const adminSummary = {
  session: {
    registerName: 'Front register',
    closedAt: '2026-07-10T22:15:00.000Z',
    actualCount: 350,
    overShort: 0,
    balanced: true,
    cashierClosingNote: null,
    cashierClosingNoteAt: null,
    canSubmitCashierClosingNote: false,
  },
  day: { date: '2026-07-10', salesCount: 12, revenue: 950 },
  pulse: { averageTicket: 79.17, previousWeekRevenue: 800, revenueChangePct: 18.8 },
  topProducts: [
    {
      productId: 'p1',
      name: 'Café 500g',
      sku: 'CAFE',
      revenue: 400,
      grossProfit: 180,
      grossMarginPct: 45,
    },
    {
      productId: 'p2',
      name: 'Pan artesanal',
      sku: 'PAN',
      revenue: 300,
      grossProfit: 120,
      grossMarginPct: 40,
    },
  ],
  margin: { grossProfit: 420, grossMarginPct: 44.21 },
  streakDays: 5,
};

const cashierSummary = {
  ...adminSummary,
  margin: null,
  pulse: null,
  topProducts: adminSummary.topProducts.map(product => ({
    ...product,
    grossProfit: null,
    grossMarginPct: null,
  })),
};

describe('DayCloseSummaryModal', () => {
  beforeEach(async () => {
    mockQueryState = { data: adminSummary, isPending: false, isError: false };
    invalidateSummary.mockClear();
    invalidateChecklist.mockClear();
    toastSuccess.mockClear();
    submitNoteMutate.mockReset();
    capturedSubmitOptions = undefined;
    isSubmitPending = false;
    await i18n.changeLanguage('en');
  });

  it('renders the full owner view: sales, balance, margin, streak, top products', () => {
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.getByText('Day closed')).toBeInTheDocument();
    expect(screen.getByText(/Front register/)).toBeInTheDocument();
    expect(screen.getAllByText('$950.00')).toHaveLength(2);
    expect(screen.getByText('12 sales')).toBeInTheDocument();
    expect(screen.getByText('Balanced')).toBeInTheDocument();
    expect(screen.getByText('Counted: $350.00')).toBeInTheDocument();
    expect(screen.getByTestId('day-close-margin')).toBeInTheDocument();
    expect(screen.getByText('$420.00')).toBeInTheDocument();
    expect(screen.getByText('44.2% gross margin')).toBeInTheDocument();
    expect(screen.getByText('5 days balancing')).toBeInTheDocument();
    expect(screen.getByText('Café 500g')).toBeInTheDocument();
    expect(
      screen.getByText(
        'Net product revenue: after discounts and returns, excluding taxes, tips and service charges.'
      )
    ).toBeInTheDocument();
    expect(screen.getByText('+$180.00')).toBeInTheDocument();
    expect(screen.getByTestId('day-close-pulse')).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Daily performance' })).toBeInTheDocument();
    expect(screen.getByText('Gross margin')).toBeInTheDocument();
    expect(screen.queryByText(/\{\{/)).not.toBeInTheDocument();
    expect(screen.getByText('$79.17')).toBeInTheDocument();
    expect(screen.getByText(/18.8% more than/)).toBeInTheDocument();
  });

  it('hides owner data for the cashier payload', () => {
    mockQueryState = { data: cashierSummary, isPending: false, isError: false };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.queryByTestId('day-close-margin')).not.toBeInTheDocument();
    expect(screen.queryByTestId('day-close-pulse')).not.toBeInTheDocument();
    expect(screen.queryByText(/^\+\$/)).not.toBeInTheDocument();
    // Revenue-only rows still list the products.
    expect(screen.getByText('Café 500g')).toBeInTheDocument();
    expect(screen.getByText('$400.00')).toBeInTheDocument();
  });

  it('builds an encoded WhatsApp deep link from aggregate metrics only', () => {
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    const link = screen.getByTestId('day-close-whatsapp');
    const decodedHref = decodeURIComponent(link.getAttribute('href') ?? '');
    expect(decodedHref).toContain('https://wa.me/?text=📊 Day pulse');
    expect(decodedHref).toContain('Sales: $950.00');
    expect(decodedHref).toContain('Average ticket: $79.17');
    expect(decodedHref).not.toContain('Café 500g');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', expect.stringContaining('noreferrer'));
  });

  it('localizes the pulse and WhatsApp text in neutral Spanish', async () => {
    await i18n.changeLanguage('es');
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.getByTestId('day-close-pulse')).toBeInTheDocument();
    expect(screen.getByText('10 de julio de 2026')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Compartir por WhatsApp' })).toBeInTheDocument();
    expect(
      screen.getByText(
        'Ingresos netos por productos: después de descuentos y devoluciones, sin impuestos, propinas ni cargos de servicio.'
      )
    ).toBeInTheDocument();
    const decodedHref = decodeURIComponent(
      screen.getByTestId('day-close-whatsapp').getAttribute('href') ?? ''
    );
    expect(decodedHref).toContain('Ventas:');
    expect(decodedHref).toContain('Ticket promedio:');
    expect(decodedHref).toContain('2026-07-10');
    expect(decodedHref).not.toContain('Café 500g');
  });

  it('shows the short semaphore with the absolute amount', () => {
    mockQueryState = {
      data: {
        ...adminSummary,
        session: { ...adminSummary.session, overShort: -5.5, balanced: false },
      },
      isPending: false,
      isError: false,
    };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.getByText('Short by $5.50')).toBeInTheDocument();
  });

  it('renders the neutral zero-streak copy without the flame', () => {
    mockQueryState = {
      data: { ...adminSummary, streakDays: 0 },
      isPending: false,
      isError: false,
    };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.getByText('A new streak starts tomorrow.')).toBeInTheDocument();
    expect(screen.queryByText(/🔥/)).not.toBeInTheDocument();
  });

  it('shows the loading state while the summary is pending', () => {
    mockQueryState = { data: undefined, isPending: true, isError: false };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.getByRole('status')).toHaveTextContent('Preparing your day summary…');
    expect(screen.getByTestId('day-close-summary')).toHaveAttribute('aria-busy', 'true');
  });

  it('shows the reassurance error copy when the query fails', () => {
    mockQueryState = { data: undefined, isPending: false, isError: true };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.getByRole('alert')).toHaveTextContent(
      'We could not load the day summary. Your register was closed correctly.'
    );
  });

  it('renders product losses with a negative sign and danger tone', () => {
    mockQueryState = {
      data: {
        ...adminSummary,
        topProducts: [
          {
            ...adminSummary.topProducts[0],
            grossProfit: -25,
            grossMarginPct: -6.25,
          },
        ],
      },
      isPending: false,
      isError: false,
    };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    const loss = screen.getByText('-$25.00');
    expect(loss).toHaveClass('text-danger-700');
    expect(screen.queryByText('+-$25.00')).not.toBeInTheDocument();
  });

  it('closes through the single Done button', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={onClose} />);

    await user.click(screen.getByRole('button', { name: 'Done' }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('hides the cashier closing note form on balanced sessions', () => {
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.queryByTestId('day-close-cashier-note-form')).not.toBeInTheDocument();
    expect(screen.queryByTestId('day-close-cashier-note-readonly')).not.toBeInTheDocument();
  });

  it('lets the owning cashier save a one-time closing note on discrepancy and switches to read-only', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    mockQueryState = {
      data: {
        ...cashierSummary,
        session: {
          ...cashierSummary.session,
          overShort: -12.5,
          balanced: false,
          canSubmitCashierClosingNote: true,
        },
      },
      isPending: false,
      isError: false,
    };
    submitNoteMutate.mockImplementation(async (payload: { sessionId: string; note: string }) => {
      await capturedSubmitOptions?.onSuccess?.({
        sessionId: payload.sessionId,
        cashierClosingNote: payload.note,
        cashierClosingNoteAt: '2026-07-10T22:20:00.000Z',
      });
    });

    render(<DayCloseSummaryModal sessionId="cs-1" onClose={onClose} />);

    const form = screen.getByTestId('day-close-cashier-note-form');
    expect(form).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save shift note' })).toBeDisabled();
    expect(screen.getByTestId('day-close-cashier-note-counter')).toHaveTextContent('0/500');

    const input = screen.getByTestId('day-close-cashier-note-input');
    await user.type(input, 'ab');
    expect(screen.getByRole('button', { name: 'Save shift note' })).toBeDisabled();

    await user.type(input, 'c — gave change for a large bill');
    expect(screen.getByRole('button', { name: 'Save shift note' })).toBeEnabled();
    await user.click(screen.getByRole('button', { name: 'Save shift note' }));

    expect(submitNoteMutate).toHaveBeenCalledWith({
      sessionId: 'cs-1',
      note: 'abc — gave change for a large bill',
    });
    expect(invalidateSummary).toHaveBeenCalledWith({ sessionId: 'cs-1' });
    expect(invalidateChecklist).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('day-close-cashier-note-form')).not.toBeInTheDocument();
    expect(screen.getByTestId('day-close-cashier-note-readonly')).toHaveTextContent(
      'abc — gave change for a large bill'
    );

    // Exiting remains unblocked.
    await user.click(screen.getByRole('button', { name: 'Done' }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('renders an already-recorded cashier closing note read-only and supports skipping the form', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    mockQueryState = {
      data: {
        ...cashierSummary,
        session: {
          ...cashierSummary.session,
          overShort: -5,
          balanced: false,
          cashierClosingNote: 'Damaged bill set aside',
          cashierClosingNoteAt: '2026-07-10T22:25:00.000Z',
          canSubmitCashierClosingNote: false,
        },
      },
      isPending: false,
      isError: false,
    };

    const { rerender } = render(<DayCloseSummaryModal sessionId="cs-1" onClose={onClose} />);
    expect(screen.getByTestId('day-close-cashier-note-readonly')).toHaveTextContent(
      'Damaged bill set aside'
    );
    expect(screen.queryByTestId('day-close-cashier-note-form')).not.toBeInTheDocument();

    mockQueryState = {
      data: {
        ...cashierSummary,
        session: {
          ...cashierSummary.session,
          overShort: -5,
          balanced: false,
          cashierClosingNote: null,
          cashierClosingNoteAt: null,
          canSubmitCashierClosingNote: true,
        },
      },
      isPending: false,
      isError: false,
    };
    rerender(<DayCloseSummaryModal sessionId="cs-2" onClose={onClose} />);
    await user.click(screen.getByRole('button', { name: 'Skip / Finish' }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  describe('unsaved cashier note', () => {
    const openNoteSummary = {
      ...cashierSummary,
      session: {
        ...cashierSummary.session,
        overShort: -5,
        balanced: false,
        canSubmitCashierClosingNote: true,
      },
    };

    beforeEach(() => {
      mockQueryState = { data: openNoteSummary, isPending: false, isError: false };
    });

    it.each([
      ['Done', (user: UserEvent) => user.click(screen.getByRole('button', { name: 'Done' }))],
      ['Skip', (user: UserEvent) => user.click(screen.getByTestId('day-close-cashier-note-skip'))],
      ['Escape', (user: UserEvent) => user.keyboard('{Escape}')],
    ])('asks before %s discards a typed note', async (_label, leave) => {
      const user = userEvent.setup();
      const onClose = vi.fn();
      render(<DayCloseSummaryModal sessionId="cs-1" onClose={onClose} />);
      await user.type(screen.getByTestId('day-close-cashier-note-input'), 'Damaged bill');

      await leave(user);
      expect(onClose).not.toHaveBeenCalled();

      await user.click(screen.getByRole('button', { name: 'Keep editing' }));
      expect(screen.getByTestId('day-close-cashier-note-input')).toHaveValue('Damaged bill');
      expect(screen.getByTestId('day-close-cashier-note-input')).toHaveFocus();

      await leave(user);
      await user.click(screen.getByRole('button', { name: 'Discard changes' }));
      expect(onClose).toHaveBeenCalledTimes(1);
    });

    it('stays open while the note is being saved', async () => {
      const user = userEvent.setup();
      const onClose = vi.fn();
      isSubmitPending = true;
      render(<DayCloseSummaryModal sessionId="cs-1" onClose={onClose} />);

      expect(screen.getByRole('button', { name: 'Done' })).toBeDisabled();
      await user.keyboard('{Escape}');
      await user.click(screen.getByRole('button', { name: /close/i }));
      expect(onClose).not.toHaveBeenCalled();
    });

    it('withdraws the form but keeps the reason when the server rejects the note for good', () => {
      const { rerender } = render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);
      act(() => {
        capturedSubmitOptions?.onError?.({
          data: { errorCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' },
        });
      });
      expect(invalidateSummary).toHaveBeenCalledWith({ sessionId: 'cs-1' });

      mockQueryState = {
        data: {
          ...openNoteSummary,
          session: { ...openNoteSummary.session, canSubmitCashierClosingNote: false },
        },
        isPending: false,
        isError: false,
      };
      rerender(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);
      expect(screen.queryByTestId('day-close-cashier-note-form')).not.toBeInTheDocument();
      expect(screen.getByRole('alert')).toHaveTextContent(/has expired/);
    });
  });
});

describe('day pulse share', () => {
  it('links the WhatsApp share to the aggregate pulse text', () => {
    mockQueryState = { data: adminSummary, isPending: false, isError: false };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    // The share now lives on the pulse card anchor; one canonical URL built
    // from buildDayPulseText (see the deep-link test above for its content).
    const link = screen.getByTestId('day-close-whatsapp');
    const href = link.getAttribute('href') ?? '';
    expect(href).toMatch(/^https:\/\/wa\.me\/\?text=/);
    expect(href).toContain(encodeURIComponent('$950.00'));
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', expect.stringContaining('noreferrer'));
  });

  it('hides the share link while the summary has not arrived', () => {
    mockQueryState = { data: undefined, isPending: true, isError: false };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    expect(screen.queryByTestId('day-close-whatsapp')).not.toBeInTheDocument();
  });

  it('uses adaptive surface tokens so dark mode stays dark and pulse header stays readable', () => {
    mockQueryState = { data: adminSummary, isPending: false, isError: false };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    const summary = screen.getByTestId('day-close-summary');
    expect(summary).toHaveClass('bg-surface-2');
    expect(summary).not.toHaveClass('bg-secondary-950');

    const pulse = screen.getByTestId('day-close-pulse');
    expect(pulse).toHaveClass('bg-surface');
  });

  it('muestra etiqueta sin costo en el cierre del día cuando no hay ventas con costo', () => {
    mockQueryState = {
      data: {
        ...adminSummary,
        margin: { grossProfit: null, grossMarginPct: null, uncostedRevenue: 10000 } as never,
      },
      isPending: false,
      isError: false,
    };
    render(<DayCloseSummaryModal sessionId="cs-1" onClose={vi.fn()} />);

    const marginTile = screen.getByTestId('day-close-margin');
    expect(marginTile).toHaveTextContent(/no cost|sin costo/i);
    expect(marginTile).not.toHaveTextContent('0.0%');
  });
});
