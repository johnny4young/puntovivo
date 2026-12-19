import { act } from 'react';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@/test/utils';
import userEvent from '@testing-library/user-event';
import i18n from '@/i18n';
import { formatCurrency } from '@/lib/utils';
import { __localeStoreForTests } from '@/features/locale/LocaleProvider';
import { OverdueReceivablesCard, type ReceivablesSummary } from './OverdueReceivablesCard';

const mutateAsyncMock = vi.fn();
const invalidateTodayMock = vi.fn(async () => undefined);
const toastSuccessMock = vi.fn();

vi.mock('@/lib/trpc', () => {
  const leaf = () => ({ invalidate: vi.fn(async () => undefined) });
  return {
    trpc: {
      useUtils: () => ({
        operations: { today: { invalidate: invalidateTodayMock } },
        customerLedger: { getBalance: leaf(), list: leaf() },
        cashSessions: {
          getActive: leaf(),
          movements: leaf(),
          report: leaf(),
          myShiftSummary: leaf(),
        },
      }),
    },
  };
});

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    _path: string,
    options?: { onSuccess?: () => Promise<void> | void; onError?: (error: Error) => void }
  ) => ({
    isPending: false,
    mutateAsync: async (input: Record<string, unknown>) => {
      try {
        await mutateAsyncMock(input);
      } catch (error) {
        options?.onError?.(error as Error);
        throw error;
      }
      await options?.onSuccess?.();
    },
  }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccessMock,
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

function sampleSummary(overrides: Partial<ReceivablesSummary> = {}): ReceivablesSummary {
  return {
    totalReceivable: 6_420_000,
    activeCustomerCount: 14,
    overdueAmount: 2_180_000,
    overdueCustomerCount: 4,
    topOverdueCustomers: [
      {
        customerId: 'cust-1',
        customerName: 'Ferretería El Prado',
        totalBalance: 1_200_000,
        overdueAmount: 940_000,
        oldestOverdueDays: 18,
        phone: '3105551001',
      },
      {
        customerId: 'cust-2',
        customerName: 'Taller San José',
        totalBalance: 620_000,
        overdueAmount: 620_000,
        oldestOverdueDays: 11,
        phone: null,
      },
    ],
    ...overrides,
  };
}

beforeAll(async () => {
  await i18n.changeLanguage('en');
});

beforeEach(() => {
  mutateAsyncMock.mockReset();
  invalidateTodayMock.mockReset();
  invalidateTodayMock.mockResolvedValue(undefined);
  toastSuccessMock.mockClear();
});

afterEach(() => {
  act(() => __localeStoreForTests.getState().reset());
});

function setTenantCountry(countryCode: string) {
  act(() =>
    __localeStoreForTests.getState().setResolved({
      ...__localeStoreForTests.getState().resolved,
      countryCode,
    })
  );
}

describe('OverdueReceivablesCard', () => {
  it('renders nothing when totalReceivable is zero', () => {
    render(
      <OverdueReceivablesCard
        summary={sampleSummary({ totalReceivable: 0, overdueAmount: 0, topOverdueCustomers: [] })}
        formatCurrency={formatCurrency}
      />
    );
    expect(screen.queryByTestId('today-receivables')).not.toBeInTheDocument();
  });

  it('renders KPIs, top overdue table, WhatsApp editable reminder, and payment modal', async () => {
    const user = userEvent.setup();
    setTenantCountry('CO');
    render(<OverdueReceivablesCard summary={sampleSummary()} formatCurrency={formatCurrency} />);

    expect(screen.getByTestId('today-receivables')).toBeInTheDocument();
    expect(screen.getByTestId('receivables-kpis')).toHaveTextContent('Ferretería El Prado');
    expect(screen.getByTestId('receivables-priority-table')).toHaveTextContent('Taller San José');
    expect(screen.getByTestId('receivables-view-all')).toHaveAttribute('href', '/customers');

    // Open WhatsApp dialog for customer WITH phone
    await user.click(screen.getByTestId('receivables-whatsapp-cust-1'));
    expect(screen.getByTestId('receivables-whatsapp-modal')).toBeInTheDocument();
    const openLink = screen.getByTestId('receivables-whatsapp-open');
    expect(openLink.getAttribute('href')).toMatch(/^https:\/\/wa\.me\/573105551001\?text=/);
    await user.click(screen.getByRole('button', { name: 'Cancel' }));

    // Open WhatsApp dialog for customer WITHOUT phone -> Open WhatsApp disabled
    await user.click(screen.getByTestId('receivables-whatsapp-cust-2'));
    expect(screen.queryByTestId('receivables-whatsapp-open')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Open WhatsApp' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Cancel' }));

    // Open Record payment modal and submit a partial payment
    await user.click(screen.getByTestId('receivables-pay-cust-1'));
    const amountInput = await screen.findByLabelText(/amount|monto/i);
    await user.clear(amountInput);
    await user.type(amountInput, '300000');
    await user.click(
      screen.getByRole('button', { name: /record payment|registrar abono|confirm/i })
    );

    await waitFor(() => {
      expect(mutateAsyncMock).toHaveBeenCalledWith(
        expect.objectContaining({
          customerId: 'cust-1',
          amount: 300_000,
        })
      );
    });
    expect(invalidateTodayMock).toHaveBeenCalledTimes(1);
  });

  it('dials a local number with the store country code', async () => {
    const user = userEvent.setup();
    setTenantCountry('US');
    render(<OverdueReceivablesCard summary={sampleSummary()} formatCurrency={formatCurrency} />);

    await user.click(screen.getByTestId('receivables-whatsapp-cust-1'));
    expect(screen.getByTestId('receivables-whatsapp-open').getAttribute('href')).toMatch(
      /^https:\/\/wa\.me\/13105551001\?text=/
    );
  });

  it('confirms a committed abono even when the refresh fails', async () => {
    const user = userEvent.setup();
    invalidateTodayMock.mockRejectedValue(new Error('refetch failed'));
    render(<OverdueReceivablesCard summary={sampleSummary()} formatCurrency={formatCurrency} />);

    await user.click(screen.getByTestId('receivables-pay-cust-1'));
    await user.type(await screen.findByLabelText(/amount|monto/i), '300000');
    await user.click(
      screen.getByRole('button', { name: /record payment|registrar abono|confirm/i })
    );

    await waitFor(() =>
      expect(toastSuccessMock).toHaveBeenCalledWith({
        title: expect.stringContaining('Ferretería El Prado'),
      })
    );
  });

  it('renders the compact Owner Companion variant with top overdue actions', () => {
    render(
      <OverdueReceivablesCard summary={sampleSummary()} formatCurrency={formatCurrency} compact />
    );

    expect(screen.getByTestId('companion-receivables')).toBeInTheDocument();
    expect(screen.getByTestId('companion-receivables-kpis')).toBeInTheDocument();
    expect(screen.getByTestId('companion-receivables-list')).toHaveTextContent(
      'Ferretería El Prado'
    );
  });

  it('keeps a rejected abono inside the dialog', async () => {
    const user = userEvent.setup();
    mutateAsyncMock.mockRejectedValueOnce(new Error('network'));
    render(<OverdueReceivablesCard summary={sampleSummary()} formatCurrency={formatCurrency} />);

    await user.click(screen.getByTestId('receivables-pay-cust-1'));
    await user.type(await screen.findByLabelText(/amount|monto/i), '300000');
    await user.click(
      screen.getByRole('button', { name: /record payment|registrar abono|confirm/i })
    );

    expect(await screen.findByText('network')).toBeInTheDocument();
    expect(toastSuccessMock).not.toHaveBeenCalled();
  });
});
