import { describe, expect, it, vi, beforeEach } from 'vitest';
import { screen, fireEvent } from '@testing-library/react';
import { render } from '@/test/utils';
import { ToastProvider } from '@/components/feedback/ToastProvider';
import { CompanyCoUvtCard } from './CompanyCoUvtCard';

const mockMutate = vi.fn();
const mockInvalidate = vi.fn();

const mockScheduleData = {
  countryCode: 'CO',
  businessDate: '2026-12-18',
  schedule: [
    {
      year: 2025,
      valueCop: 49_799,
      builtInValueCop: 49_799,
      effectiveFrom: '2025-01-01',
      effectiveUntil: '2025-12-31',
      status: 'official' as const,
      resolutionRef: 'Res. DIAN 000193 del 4 dic 2024',
      variationPercent: 5.81,
      canOverride: false,
      override: null,
    },
    {
      year: 2026,
      valueCop: 52_374,
      builtInValueCop: 52_374,
      effectiveFrom: '2026-01-01',
      effectiveUntil: '2026-12-31',
      status: 'official' as const,
      resolutionRef: 'Res. DIAN 000238 del 15 dic 2025',
      variationPercent: 5.17,
      canOverride: false,
      override: null,
    },
    {
      year: 2027,
      valueCop: 55_673,
      builtInValueCop: 55_673,
      effectiveFrom: '2027-01-01',
      effectiveUntil: '2027-12-31',
      status: 'provisional_pending_resolution' as const,
      resolutionRef: 'Proyecto Res. DIAN UVT 2027 (25 nov 2026)',
      variationPercent: 6.3,
      canOverride: true,
      override: null,
    },
  ],
};

let currentQueryReturn = {
  data: mockScheduleData,
  isSuccess: true,
};

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      fiscalSettings: {
        getCoUvtSchedule: {
          invalidate: mockInvalidate,
        },
      },
    }),
    fiscalSettings: {
      getCoUvtSchedule: {
        useQuery: () => currentQueryReturn,
      },
      setCoUvtOverride: {
        useMutation: () => ({
          mutate: mockMutate,
          isPending: false,
        }),
      },
    },
  },
}));

describe('CompanyCoUvtCard', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    currentQueryReturn = {
      data: mockScheduleData,
      isSuccess: true,
    };
  });

  it('renders annual UVT rows and shows confirm action only for provisional years', () => {
    render(
      <ToastProvider>
        <CompanyCoUvtCard />
      </ToastProvider>
    );

    expect(screen.getByTestId('fiscal-co-uvt')).toBeInTheDocument();
    expect(screen.getByTestId('uvt-row-2025')).toBeInTheDocument();
    expect(screen.getByTestId('uvt-row-2026')).toBeInTheDocument();
    expect(screen.getByTestId('uvt-row-2027')).toBeInTheDocument();

    expect(screen.queryByTestId('uvt-edit-2025')).not.toBeInTheDocument();
    expect(screen.queryByTestId('uvt-edit-2026')).not.toBeInTheDocument();
    expect(screen.getByTestId('uvt-edit-2027')).toBeInTheDocument();
  });

  it('validates input and submits audited override for provisional 2027 UVT', () => {
    render(
      <ToastProvider>
        <CompanyCoUvtCard />
      </ToastProvider>
    );

    fireEvent.click(screen.getByTestId('uvt-edit-2027'));
    expect(screen.getByTestId('uvt-override-form')).toBeInTheDocument();

    // Missing resolution note fails client validation before calling server.
    fireEvent.click(screen.getByTestId('uvt-override-submit'));
    expect(screen.getByRole('alert')).toBeInTheDocument();
    expect(mockMutate).not.toHaveBeenCalled();

    fireEvent.change(screen.getByLabelText(/Final value|Valor definitivo/i), {
      target: { value: '55673' },
    });
    fireEvent.change(screen.getByLabelText(/DIAN resolution|Resolución DIAN/i), {
      target: { value: 'Res. DIAN 000250 del 19 dic 2026' },
    });
    fireEvent.click(screen.getByTestId('uvt-override-submit'));

    expect(mockMutate).toHaveBeenCalledWith({
      year: 2027,
      valueCop: 55_673,
      resolutionNote: 'Res. DIAN 000250 del 19 dic 2026',
    });
  });

  it('renders nothing for non-Colombia tenants', () => {
    currentQueryReturn = {
      data: { countryCode: 'MX', businessDate: '2026-12-18', schedule: [] },
      isSuccess: true,
    };
    const { container } = render(
      <ToastProvider>
        <CompanyCoUvtCard />
      </ToastProvider>
    );
    expect(container.querySelector('[data-testid="fiscal-co-uvt"]')).toBeNull();
  });
});
