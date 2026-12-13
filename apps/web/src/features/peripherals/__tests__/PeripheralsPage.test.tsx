import { beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { fireEvent } from '@testing-library/react';
import i18next from '@/i18n';
import { render, screen } from '@/test/utils';
import type { Site } from '@/types';
import { PeripheralsPage } from '../PeripheralsPage';

/**
 * PeripheralsPage smoke tests.
 *
 * The intent is to lock the operator-visible empty state, the row
 * grouping by kind, and the action-trigger surface (Test / Edit /
 * Activate / Remove). The trpc client is fully mocked so the page
 * stays a pure render assertion.
 */

interface PeripheralRow {
  id: string;
  tenantId: string;
  siteId: string;
  kind: 'printer' | 'cash_drawer' | 'scanner' | 'payment_terminal' | 'customer_display';
  driver: string;
  config: Record<string, unknown>;
  displayName: string | null;
  isActive: boolean;
  lastTestedAt: string | null;
  lastTestResult: 'ok' | 'failed' | null;
  lastTestDetails: Record<string, unknown> | null;
  createdAt: string;
  updatedAt: string;
}

const sites: Site[] = [
  {
    id: 'site-1',
    tenantId: 'tenant-1',
    companyId: 'company-1',
    name: 'Main Site',
    address: null,
    phone: null,
    isActive: true,
    createdAt: new Date('2026-04-17T12:00:00Z').toISOString(),
    updatedAt: new Date('2026-04-17T12:00:00Z').toISOString(),
  },
];

const printerRow: PeripheralRow = {
  id: 'periph-1',
  tenantId: 'tenant-1',
  siteId: 'site-1',
  kind: 'printer',
  driver: 'system',
  config: {},
  displayName: 'Front register',
  isActive: true,
  lastTestedAt: '2026-05-01T15:00:00Z',
  lastTestResult: 'ok',
  lastTestDetails: null,
  createdAt: new Date('2026-04-17T12:00:00Z').toISOString(),
  updatedAt: new Date('2026-04-17T12:00:00Z').toISOString(),
};

let peripheralRows: PeripheralRow[] = [];
let peripheralsError: Error | null = null;
const peripheralsRefetch = vi.fn();

let testResponse: { status: string; message: string; details?: { kind: string } } = {
  status: 'failed',
  message: 'DEVICE_TIMEOUT: Check network address',
};
const toastSuccess = vi.fn();
const toastError = vi.fn();
const { activeForSiteInvalidate } = vi.hoisted(() => ({
  activeForSiteInvalidate: vi.fn(async () => undefined),
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({
    user: {
      id: 'user-1',
      tenantId: 'tenant-1',
      role: 'admin',
    },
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

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      peripherals: {
        list: { invalidate: vi.fn(async () => undefined) },
        activeForSite: { invalidate: activeForSiteInvalidate },
      },
      setupReadiness: {
        get: { invalidate: vi.fn(async () => undefined) },
        checkout: { invalidate: vi.fn(async () => undefined) },
      },
    }),
    sites: {
      list: {
        useQuery: () => ({
          data: { items: sites },
          isLoading: false,
          error: null,
        }),
      },
    },
    peripherals: {
      list: {
        useQuery: () => ({
          data: peripheralsError ? undefined : peripheralRows,
          isLoading: false,
          error: peripheralsError,
          refetch: peripheralsRefetch,
        }),
      },
      register: {
        useMutation: (handlers: { onSuccess?: () => Promise<void> | void }) => ({
          mutate: vi.fn(),
          mutateAsync: vi.fn(async () => {
            await handlers.onSuccess?.();
          }),
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
      update: {
        useMutation: () => ({
          mutate: vi.fn(),
          mutateAsync: vi.fn(),
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
      setActive: {
        useMutation: () => ({
          mutate: vi.fn(),
          mutateAsync: vi.fn(),
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
      test: {
        useMutation: (handlers: {
          onSuccess?: (result: {
            status: string;
            message?: string;
            details?: { kind: string };
          }) => Promise<void> | void;
        }) => ({
          mutate: vi.fn(async () => {
            await handlers.onSuccess?.(testResponse);
          }),
          mutateAsync: vi.fn(),
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
      remove: {
        useMutation: () => ({
          mutate: vi.fn(),
          mutateAsync: vi.fn(),
          isPending: false,
          error: null,
          reset: vi.fn(),
        }),
      },
    },
  },
}));

describe('PeripheralsPage', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    await i18next.changeLanguage('en');
    peripheralRows = [];
    peripheralsError = null;
    testResponse = { status: 'failed', message: 'DEVICE_TIMEOUT: Check network address' };
  });

  it('shows a retryable error, not the empty state, when the list fails to load', async () => {
    const user = userEvent.setup();
    peripheralsError = new Error('boom');
    render(<PeripheralsPage />);

    expect(screen.queryByTestId('peripherals-empty-state')).not.toBeInTheDocument();
    expect(screen.getByText('Unable to load devices')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(peripheralsRefetch).toHaveBeenCalledTimes(1);
  });

  it('refreshes the active checkout configuration after registering a device', async () => {
    const user = userEvent.setup();
    render(<PeripheralsPage />);

    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    await user.selectOptions(screen.getByLabelText('Device type'), 'scanner');
    await user.click(screen.getByRole('button', { name: 'Save' }));

    expect(activeForSiteInvalidate).toHaveBeenCalledWith({ siteId: 'site-1' });
  });

  it('renders the empty state with the Add device CTA when no rows exist', () => {
    peripheralRows = [];
    render(<PeripheralsPage />);

    expect(screen.getByTestId('peripherals-empty-state')).toBeInTheDocument();
    expect(screen.getByText('No devices yet')).toBeInTheDocument();
    // The header CTA renders alongside the empty-state CTA — there
    // should be at least two "Add device" affordances.
    const ctas = screen.getAllByText('Add device');
    expect(ctas.length).toBeGreaterThanOrEqual(2);
  });

  it('renders the page title and description', () => {
    render(<PeripheralsPage />);

    expect(screen.getByText('Devices')).toBeInTheDocument();
    expect(
      screen.getByText(
        'Connect and test the equipment you use at checkout: printer, cash drawer, barcode scanner, and payment terminal.'
      )
    ).toBeInTheDocument();
  });

  it('uses plain device language in Spanish', async () => {
    await i18next.changeLanguage('es');
    render(<PeripheralsPage />);

    const emptyState = screen.getByTestId('peripherals-empty-state');
    expect(screen.getByRole('heading', { name: 'Dispositivos' })).toBeInTheDocument();
    expect(emptyState).toHaveTextContent('Aún no hay dispositivos');
    expect(emptyState).toHaveTextContent('Agregue un dispositivo para que Puntovivo pueda usarlo.');
    expect(emptyState).not.toHaveTextContent(/periférico|registry/i);
  });

  it('renders a row grouped under its kind when peripherals exist', () => {
    peripheralRows = [printerRow];
    render(<PeripheralsPage />);

    expect(screen.getByTestId('peripherals-section-printer')).toBeInTheDocument();
    expect(screen.getByTestId(`peripherals-row-${printerRow.id}`)).toBeInTheDocument();
    // Driver label is translated from the static `driver.system` key.
    expect(screen.getByText('System (OS print dialog)')).toBeInTheDocument();
    // Display name shows verbatim.
    expect(screen.getByText('Front register')).toBeInTheDocument();
    // OK badge — renders the status copy.
    expect(screen.getByText('OK')).toBeInTheDocument();
  });

  it('exposes Test / Edit / Activate / Remove action affordances per row', () => {
    peripheralRows = [printerRow];
    render(<PeripheralsPage />);

    expect(screen.getByRole('button', { name: 'Check registration' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Edit' })).toBeInTheDocument();
    // Active row → button label says Deactivate.
    expect(screen.getByRole('button', { name: 'Deactivate' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Remove' })).toBeInTheDocument();
  });

  it('resets the form state when switching from create to edit', async () => {
    const user = userEvent.setup();
    peripheralRows = [printerRow];
    render(<PeripheralsPage />);

    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    await user.type(screen.getByLabelText('Display name'), 'Scratch printer');
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    await user.click(screen.getByRole('button', { name: 'Edit' }));

    expect(screen.getByLabelText('Display name')).toHaveValue('Front register');
  });

  it('renders the Untested status when a peripheral has never been tested', () => {
    peripheralRows = [{ ...printerRow, lastTestedAt: null, lastTestResult: null }];
    render(<PeripheralsPage />);

    expect(screen.getAllByText('Not tested').length).toBeGreaterThanOrEqual(1);
  });

  it('offers automatic system printing without ESC/POS transport controls', async () => {
    const user = userEvent.setup();
    peripheralRows = [];
    render(<PeripheralsPage />);
    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    // Default new-entry pair is (printer, system) — no ESC/POS-only guidance.
    expect(screen.getByTestId('peripheral-auto-print-toggle')).toBeInTheDocument();
    expect(screen.queryByLabelText('Paper width')).not.toBeInTheDocument();
    expect(
      screen.queryByText(
        'For a network-connected ESC/POS printer, use a private IP address and a port from 9100 to 9103.'
      )
    ).not.toBeInTheDocument();
  });

  it('shows the  auto-print toggle for the ESC/POS printer driver', async () => {
    const user = userEvent.setup();
    peripheralRows = [];
    render(<PeripheralsPage />);
    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    // Switch the driver to escpos — the toggle must appear.
    const driverSelect = screen.getByLabelText('Connection method');
    await user.selectOptions(driverSelect, 'escpos');
    expect(screen.getByTestId('peripheral-auto-print-toggle')).toBeInTheDocument();
    // Help copy is rendered alongside.
    expect(screen.getByText('Print automatically when a sale closes')).toBeInTheDocument();
    expect(
      screen.getByText(
        'For a network-connected ESC/POS printer, use a private IP address and a port from 9100 to 9103.'
      )
    ).toBeInTheDocument();
    expect(
      (screen.getByLabelText('Advanced configuration (JSON)') as HTMLTextAreaElement).value
    ).toContain('"host": ""');
  });

  it('writes the auto-print flag into the config JSON when toggled on', async () => {
    const user = userEvent.setup();
    peripheralRows = [];
    render(<PeripheralsPage />);
    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    await user.selectOptions(screen.getByLabelText('Connection method'), 'escpos');
    const toggle = screen.getByTestId('peripheral-auto-print-toggle') as HTMLInputElement;
    await user.click(toggle);
    expect(toggle.checked).toBe(true);
    // The textarea now contains the serialized flag.
    const configTextarea = screen.getByLabelText(
      'Advanced configuration (JSON)'
    ) as HTMLTextAreaElement;
    expect(configTextarea.value).toContain('"autoPrintOnComplete": true');
  });

  it('configures GS1 weight and price prefixes with typed per-site controls', async () => {
    const user = userEvent.setup();
    render(<PeripheralsPage />);
    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    await user.selectOptions(screen.getByLabelText('Device type'), 'scanner');

    expect(screen.getByLabelText('Label scheme')).toHaveValue('generic');
    expect(screen.getByTestId('peripheral-gs1-prefix-20')).toHaveValue('weight');
    expect(screen.getByTestId('peripheral-gs1-prefix-21')).toHaveValue('price');

    await user.selectOptions(screen.getByTestId('peripheral-gs1-prefix-21'), 'weight');
    const config = screen.getByLabelText('Advanced configuration (JSON)') as HTMLTextAreaElement;
    expect(config.value).toContain('"weight": [');
    expect(config.value).toContain('"21"');
    expect(config.value).not.toMatch(/"price": \[[^\]]*"21"/s);
  });

  it('disables prefix roles when the scanner scheme opts out of GS1 decoding', async () => {
    const user = userEvent.setup();
    render(<PeripheralsPage />);
    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    await user.selectOptions(screen.getByLabelText('Device type'), 'scanner');
    await user.selectOptions(screen.getByLabelText('Label scheme'), 'none');

    expect(screen.getByTestId('peripheral-gs1-prefix-20')).toBeDisabled();
    expect(
      (screen.getByLabelText('Advanced configuration (JSON)') as HTMLTextAreaElement).value
    ).toContain('"gs1Scheme": "none"');
  });

  it('keeps the final active GS1 prefix instead of trapping the typed editor invalid', async () => {
    const user = userEvent.setup();
    render(<PeripheralsPage />);
    await user.click(screen.getByTestId('peripherals-add-button'));
    await screen.findByLabelText('Connection method');
    await user.selectOptions(screen.getByLabelText('Device type'), 'scanner');
    const config = screen.getByLabelText('Advanced configuration (JSON)') as HTMLTextAreaElement;
    fireEvent.change(config, {
      target: {
        value: JSON.stringify(
          {
            minLength: 6,
            maxLength: 32,
            interCharGapMs: 30,
            endOfScan: 'enter',
            gs1Scheme: 'generic',
            gs1Prefixes: { weight: ['20'], price: [] },
          },
          null,
          2
        ),
      },
    });

    await user.selectOptions(screen.getByTestId('peripheral-gs1-prefix-20'), 'none');

    expect(screen.getByText(/Assign at least one prefix/)).toBeVisible();
    expect(config.value).toContain('"20"');
    expect(screen.getByTestId('peripheral-gs1-prefix-20')).toHaveValue('weight');
  });
  it('reports a failed adapter response as failure, not a successful paper test', async () => {
    const user = userEvent.setup();
    peripheralRows = [
      {
        ...printerRow,
        driver: 'escpos',
        lastTestResult: 'failed',
        lastTestDetails: { kind: 'DEVICE_TIMEOUT', message: 'Check network address' },
      },
    ];
    render(<PeripheralsPage />);
    expect(screen.getByText('DEVICE_TIMEOUT: Check network address')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Test' }));
    expect(toastError).toHaveBeenCalledWith(
      expect.objectContaining({
        title: 'Device test failed',
        description: 'DEVICE_TIMEOUT: Check network address',
      })
    );
    expect(toastSuccess).not.toHaveBeenCalled();
  });
  it('explains a stale test result without announcing successful connection', async () => {
    const user = userEvent.setup();
    peripheralRows = [printerRow];
    testResponse = { status: 'failed', message: 'Old result', details: { kind: 'STALE_CONFIG' } };
    render(<PeripheralsPage />);
    await user.click(screen.getByRole('button', { name: 'Check registration' }));
    expect(toastError).toHaveBeenCalledWith(
      expect.objectContaining({
        title: 'Device test failed',
        description:
          'The connection changed while this test was running. Test the current connection again.',
      })
    );
    expect(toastSuccess).not.toHaveBeenCalled();
  });
});
