/**
 * Tests for `CompanyCoFiscalCard`.
 *
 * Coverage:
 * - Renders the card when the tenant is CO with a red readiness badge
 * and the presence issues the server reports.
 * - Renders nothing when the tenant is MX/CL (defensive layer; the
 * CompanyPage dispatches by country).
 * - The "Set up DIAN" CTA reveals the form from the optional EmptyState.
 * - Submitting the form calls `fiscalSettings.updateCo` with the right
 * shape (numbers parsed for the range bounds).
 * - The software PIN is write-only: blank keeps the stored PIN.
 */

import { formatDateTime } from '@/lib/utils';
import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18n from '@/i18n';

const toastSuccess = vi.fn();
const toastError = vi.fn();
const updateMutate = vi.fn();
const checkClockMutate = vi.fn();
const invalidateFiscalSettings = vi.fn(async () => undefined);
const invalidateSetupReadiness = vi.fn(async () => undefined);
const invalidateCheckoutReadiness = vi.fn(async () => undefined);

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: toastSuccess,
    error: toastError,
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

let mockCountryCode: 'MX' | 'CO' | 'CL' = 'CO';
type CoSettingsResponse = {
  countryCode: 'MX' | 'CO' | 'CL';
  settings: {
    enabled: boolean;
    nit: string | null;
    environment: 'habilitacion' | 'produccion';
    softwareId: string | null;
    softwarePinConfigured: boolean;
    clockSkewThresholdSeconds?: number;
    lastClockSkewMs?: number | null;
    lastClockSkewMeasuredAt?: string | null;
  } | null;
  validation: {
    ok: boolean;
    issues: Array<{ code: string; field: string; message: string }>;
  };
  maturity: 'mock' | 'draft' | 'certified';
};

const UNCONFIGURED_CO: CoSettingsResponse = {
  countryCode: 'CO',
  settings: {
    enabled: false,
    nit: null,
    environment: 'habilitacion',
    softwareId: null,
    softwarePinConfigured: false,
  },
  validation: {
    ok: false,
    issues: [
      { code: 'MISSING_NIT', field: 'fiscal.co.nit', message: 'falta nit' },
      {
        code: 'MISSING_SOFTWARE',
        field: 'fiscal.co.softwareId',
        message: 'falta software',
      },
    ],
  },
  maturity: 'mock',
};

let mockSettingsResponse: CoSettingsResponse = UNCONFIGURED_CO;

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      fiscalSettings: {
        getByCountry: { invalidate: invalidateFiscalSettings },
      },
      setupReadiness: {
        get: { invalidate: invalidateSetupReadiness },
        checkout: { invalidate: invalidateCheckoutReadiness },
      },
    }),
    tenantLocale: {
      get: {
        useQuery: () => ({
          data: { countryCode: mockCountryCode },
          isLoading: false,
          error: null,
        }),
      },
    },
    fiscalSettings: {
      getByCountry: {
        useQuery: () => ({
          data: mockSettingsResponse,
          isLoading: false,
          error: null,
        }),
      },
      updateCo: {
        useMutation: (options: { onSuccess?: unknown; onError?: unknown }) => ({
          mutate: (...args: unknown[]) => updateMutate(options, ...args),
          mutateAsync: async (...args: unknown[]) => updateMutate(options, ...args),
          isPending: false,
        }),
      },
      checkDianClock: {
        useMutation: (options: { onSuccess?: unknown; onError?: unknown }) => ({
          mutate: (...args: unknown[]) => checkClockMutate(options, ...args),
          isPending: false,
        }),
      },
    },
  },
}));

import { CompanyCoFiscalCard } from './CompanyCoFiscalCard';

describe('CompanyCoFiscalCard', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    mockCountryCode = 'CO';
    mockSettingsResponse = UNCONFIGURED_CO;
    await i18n.changeLanguage('en');
  });

  it('shows the optional EmptyState (no form) when DIAN is unconfigured', () => {
    render(<CompanyCoFiscalCard />);
    expect(screen.getByText(/Colombia — DIAN/i)).toBeInTheDocument();
    expect(screen.getByTestId('fiscal-co-readiness')).toHaveTextContent(/Not ready/i);
    expect(screen.getByTestId('fiscal-maturity-badge')).toHaveTextContent(/Demo/i);
    expect(screen.getByTestId('fiscal-co-empty')).toBeInTheDocument();
    expect(screen.queryByLabelText(/Issuer NIT/i)).not.toBeInTheDocument();
  });

  it('the Set up CTA reveals the DIAN form with the red badge', () => {
    render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));
    expect(screen.queryByTestId('fiscal-co-empty')).not.toBeInTheDocument();
    expect(screen.getByLabelText(/Issuer NIT/i)).toBeInTheDocument();
    expect(screen.getByLabelText(/DIAN software ID/i)).toBeInTheDocument();
    expect(screen.queryByLabelText(/numbering resolution/i)).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/Range from/i)).not.toBeInTheDocument();
  });

  it('renders the form directly when config already exists', () => {
    mockSettingsResponse = {
      ...UNCONFIGURED_CO,
      settings: {
        enabled: true,
        nit: '900123456-8',
        environment: 'produccion',
        softwareId: 'sw-1',
        softwarePinConfigured: true,
      },
    };
    render(<CompanyCoFiscalCard />);
    expect(screen.queryByTestId('fiscal-co-empty')).not.toBeInTheDocument();
    expect(screen.getByLabelText(/Issuer NIT/i)).toBeInTheDocument();
  });

  it('re-seeds the controlled NIT when saved settings refetch', () => {
    const { rerender } = render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));
    fireEvent.change(screen.getByLabelText(/Issuer NIT/i), {
      target: { value: '900373115-3' },
    });

    mockSettingsResponse = {
      ...UNCONFIGURED_CO,
      settings: {
        enabled: true,
        nit: '900123456-8',
        environment: 'produccion',
        softwareId: 'sw-1',
        softwarePinConfigured: true,
      },
    };
    rerender(<CompanyCoFiscalCard />);

    expect(screen.getByLabelText(/Issuer NIT/i)).toHaveValue('900123456-8');
  });

  it('renders nothing when the tenant is MX (CompanyPage dispatches)', () => {
    mockCountryCode = 'MX';
    const { container } = render(<CompanyCoFiscalCard />);
    expect(container.firstChild).toBeNull();
  });

  it('submit sends the issuer patch without numbering fields', () => {
    render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));
    fireEvent.change(screen.getByLabelText(/Issuer NIT/i), {
      target: { value: '900123456-8' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Save/i }));

    expect(updateMutate).toHaveBeenCalled();
    const lastCall = updateMutate.mock.calls.at(-1);
    expect(lastCall?.[1]).toMatchObject({
      nit: '900123456-8',
      environment: 'habilitacion',
    });
    expect(lastCall?.[1]).not.toHaveProperty('rangeFrom');
    expect(lastCall?.[1]).not.toHaveProperty('dianResolutionNumber');
  });

  it('submit sends the software ID and PIN when both are typed', () => {
    render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));
    fireEvent.change(screen.getByLabelText(/DIAN software ID/i), {
      target: { value: 'sw-1' },
    });
    fireEvent.change(screen.getByLabelText(/DIAN software PIN/i), {
      target: { value: '12301' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Save/i }));

    expect(updateMutate.mock.calls.at(-1)?.[1]).toMatchObject({
      softwareId: 'sw-1',
      softwarePin: '12301',
    });
  });

  it('sends every selected tax responsibility and the issuer address', () => {
    render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));
    fireEvent.click(screen.getByRole('checkbox', { name: /O-13/ }));
    fireEvent.click(screen.getByRole('checkbox', { name: /O-15/ }));
    fireEvent.change(document.querySelector('input[name="municipalityCode"]')!, {
      target: { value: '11001' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Save/i }));

    expect(updateMutate.mock.calls.at(-1)?.[1]).toMatchObject({
      taxLevelCode: 'O-13;O-15',
      municipalityCode: '11001',
      addressLine: null,
    });
  });

  it('never echoes a stored PIN and keeps it when the field is left blank', () => {
    mockSettingsResponse = {
      ...UNCONFIGURED_CO,
      settings: {
        ...UNCONFIGURED_CO.settings!,
        softwareId: 'sw-1',
        softwarePinConfigured: true,
      },
    };
    render(<CompanyCoFiscalCard />);
    const pin = screen.getByLabelText(/DIAN software PIN/i);
    expect(pin).toHaveValue('');
    expect(pin).toHaveAttribute('type', 'password');
    expect(pin).toHaveAttribute('placeholder', 'Configured. Leave blank to keep it.');

    fireEvent.click(screen.getByRole('button', { name: /Save/i }));
    const patch = updateMutate.mock.calls.at(-1)?.[1] as Record<string, unknown>;
    expect(patch.softwareId).toBe('sw-1');
    expect(patch).not.toHaveProperty('softwarePin');
  });

  // A-33 — live verification-digit hint on the NIT field.
  it('warns as the admin types a NIT with the wrong verification digit', () => {
    render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));

    const nit = screen.getByLabelText(/Issuer NIT/i);
    // 900123456 has DV 8, so -7 is wrong; the hint must say so and name 8.
    fireEvent.change(nit, { target: { value: '900123456-7' } });
    const mismatch = screen.getByTestId('co-nit-hint-mismatch');
    expect(mismatch).toHaveTextContent('8');

    // Correcting the DV flips the hint to the success state.
    fireEvent.change(nit, { target: { value: '900123456-8' } });
    expect(screen.queryByTestId('co-nit-hint-mismatch')).not.toBeInTheDocument();
    expect(screen.getByTestId('co-nit-hint-match')).toBeInTheDocument();
  });

  it('suggests the verification digit for a bare NIT', () => {
    render(<CompanyCoFiscalCard />);
    fireEvent.click(screen.getByTestId('fiscal-co-configure'));

    fireEvent.change(screen.getByLabelText(/Issuer NIT/i), { target: { value: '900373115' } });
    // DV of 900373115 is 3.
    expect(screen.getByTestId('co-nit-hint-suggest')).toHaveTextContent('3');
  });

  it('displays clock skew telemetry, triggers manual clock check, and submits threshold', () => {
    mockSettingsResponse = {
      ...UNCONFIGURED_CO,
      settings: {
        ...UNCONFIGURED_CO.settings!,
        enabled: true,
        nit: '900123456-8',
        clockSkewThresholdSeconds: 300,
        lastClockSkewMs: 420_000,
        lastClockSkewMeasuredAt: '2026-12-20T12:00:00.000Z',
      },
    };
    render(<CompanyCoFiscalCard />);

    expect(screen.getByTestId('fiscal-co-clock-skew')).toHaveTextContent('420 s');
    expect(screen.getByTestId('fiscal-co-clock-skew')).toHaveTextContent(
      formatDateTime('2026-12-20T12:00:00.000Z')
    );

    fireEvent.click(screen.getByTestId('fiscal-co-check-clock-btn'));
    expect(checkClockMutate).toHaveBeenCalledTimes(1);

    fireEvent.change(screen.getByLabelText(/Clock skew threshold/i), { target: { value: '180' } });
    fireEvent.click(screen.getByRole('button', { name: /Save/i }));
    expect(updateMutate.mock.calls.at(-1)?.[1]).toMatchObject({
      clockSkewThresholdSeconds: 180,
    });
  });
});
