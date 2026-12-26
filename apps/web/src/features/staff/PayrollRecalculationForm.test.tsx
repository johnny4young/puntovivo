import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18next from '@/i18n';
import { render, screen, within } from '@/test/utils';
import type { PayrollRun } from './payrollTypes';

const mocks = vi.hoisted(() => ({
  currentUser: { id: 'admin-1', role: 'admin' as const, email: 'admin@example.com' },
  closeShiftMutate: vi.fn(),
  closeShiftOptions: null as {
    onSuccess?: (result: { requiresCorrection: boolean }) => Promise<void> | void;
  } | null,
  invalidatePrep: vi.fn(),
  invalidateAttendance: vi.fn(),
  invalidateUsers: vi.fn(),
  toastSuccess: vi.fn(),
  toastWarning: vi.fn(),
  toastError: vi.fn(),
  preparation: {
    runId: 'run-1',
    runVersion: 1,
    kind: 'regular' as const,
    authorityToken: 'a'.repeat(64),
    ready: true,
    blockers: [] as string[],
    employees: [
      {
        userId: 'worker-1',
        userName: 'Ana Worker',
        userActive: true,
        siteId: 'site-1',
        siteName: 'Central',
        siteActive: true,
        payBasis: 'monthly' as 'hourly' | 'monthly',
        derivedWorkedSeconds: null as number | null,
        attendanceBlockers: [] as string[],
        openShifts: [] as Array<{
          id: string;
          siteId: string;
          siteName: string;
          clockedInAt: string;
          hasOpenBreak: boolean;
          openBreakStartedAt: string | null;
          hasOpenCashSession: boolean;
          earliestLegalCloseAt: string;
        }>,
        uncorrectedOverlongShiftIds: [] as string[],
        configurationBlockers: [] as string[],
      },
    ],
  },
}));

vi.mock('@/features/auth/AuthProvider', () => ({
  useAuth: () => ({ user: mocks.currentUser }),
}));

vi.mock('@/features/locale/LocaleProvider', () => ({
  useResolvedLocale: () => ({ timezone: 'America/Bogota' }),
}));

vi.mock('@/components/feedback/ToastProvider', () => ({
  useToast: () => ({
    success: mocks.toastSuccess,
    warning: mocks.toastWarning,
    error: mocks.toastError,
  }),
}));

vi.mock('@/lib/useCriticalMutation', () => ({
  useCriticalMutation: (
    _path: string,
    options?: {
      onSuccess?: (result: { requiresCorrection: boolean }) => Promise<void> | void;
    }
  ) => {
    mocks.closeShiftOptions = options ?? null;
    return {
      mutate: mocks.closeShiftMutate,
      isPending: false,
      error: null,
      reset: vi.fn(),
    };
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
    useUtils: () => ({
      workforce: { payroll: { runs: { preparation: { invalidate: mocks.invalidatePrep } } } },
      employeeShifts: { attendance: { list: { invalidate: mocks.invalidateAttendance } } },
      users: { list: { invalidate: mocks.invalidateUsers } },
    }),
    workforce: {
      payroll: {
        runs: {
          preparation: {
            useQuery: () => ({ data: mocks.preparation, isPending: false, error: null }),
          },
        },
      },
    },
  },
}));

import { PayrollRecalculationForm } from './PayrollRecalculationForm';

const run = {
  id: 'run-1',
  periodId: 'period-1',
  kind: 'regular',
  status: 'draft',
  currentRevision: 0,
  version: 1,
} as PayrollRun;

beforeEach(async () => {
  await i18next.changeLanguage('en');
  mocks.currentUser = { id: 'admin-1', role: 'admin', email: 'admin@example.com' };
  mocks.closeShiftMutate.mockReset();
  mocks.closeShiftOptions = null;
  mocks.invalidatePrep.mockReset();
  mocks.invalidateAttendance.mockReset();
  mocks.invalidateUsers.mockReset();
  mocks.toastSuccess.mockReset();
  mocks.toastWarning.mockReset();
  mocks.toastError.mockReset();
  mocks.preparation.runVersion = 1;
  mocks.preparation.ready = true;
  mocks.preparation.blockers = [];
  mocks.preparation.employees[0]!.userId = 'worker-1';
  mocks.preparation.employees[0]!.payBasis = 'monthly';
  mocks.preparation.employees[0]!.derivedWorkedSeconds = null;
  mocks.preparation.employees[0]!.attendanceBlockers = [];
  mocks.preparation.employees[0]!.openShifts = [];
  mocks.preparation.employees[0]!.uncorrectedOverlongShiftIds = [];
  mocks.preparation.employees[0]!.configurationBlockers = [];
});

describe('PayrollRecalculationForm', () => {
  it('submits every authoritative regular employee with explicit reviewed facts', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={vi.fn()}
        onSubmit={onSubmit}
      />
    );
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByRole('checkbox', { name: /Ana Worker/ })).toBeDisabled();
    await user.selectOptions(
      within(dialog).getByLabelText('Employee classification'),
      'private_cst'
    );
    await user.selectOptions(
      within(dialog).getByLabelText('Employer contribution exemption'),
      'does_not_apply'
    );
    await user.type(within(dialog).getByLabelText('Reviewed contribution base (COP)'), '2000000');
    await user.selectOptions(
      within(dialog).getByLabelText('Transport assistance'),
      'does_not_apply'
    );
    await user.selectOptions(within(dialog).getByLabelText('Withholding review'), 'complete');
    await user.type(within(dialog).getByLabelText('Withholding amount (COP)'), '0');
    await user.click(within(dialog).getByLabelText('Holiday calendar reviewed'));
    await user.click(within(dialog).getByLabelText('Employee rest day reviewed'));
    await user.click(within(dialog).getByLabelText('Benefits and provisions reviewed'));
    await user.type(
      within(dialog).getByLabelText('Employee review reason'),
      'Reviewed all employee payroll evidence'
    );
    await user.click(
      within(dialog).getByLabelText(
        'I reviewed the effective policy, its sources and documented limitations for this whole period.'
      )
    );
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Calculated reviewed August payroll evidence'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).toHaveBeenCalledWith(
      [
        expect.objectContaining({
          userId: 'worker-1',
          payrollDays: 30,
          ordinaryWorkedSeconds: null,
          employeeClassification: 'private_cst',
          contributionExemption: 'does_not_apply',
          contributionBaseAmount: 2_000_000,
          transportAssistance: 'does_not_apply',
          withholding: {
            status: 'complete',
            amount: 0,
            reason: 'Reviewed all employee payroll evidence',
          },
          benefitsReviewed: true,
          manualConcepts: [],
        }),
      ],
      'a'.repeat(64),
      true,
      'Calculated reviewed August payroll evidence'
    );
  });

  it('shows the authoritative hourly total and blocks incomplete attendance evidence', () => {
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.derivedWorkedSeconds = 27_000;
    mocks.preparation.employees[0]!.attendanceBlockers = ['attendance_evidence_incomplete'];
    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={vi.fn()}
        onSubmit={vi.fn()}
      />
    );
    expect(screen.getByText(/Attendance-derived hours: 7.5/)).toBeInTheDocument();
    expect(
      screen.getByText(/Resolve open, overlapping or otherwise incomplete/)
    ).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Calculate new revision' })).toBeDisabled();
  });

  it('submits authoritative hourly attendance as exact seconds without a decimal round trip', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.derivedWorkedSeconds = 1;
    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={vi.fn()}
        onSubmit={onSubmit}
      />
    );
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByLabelText('Reviewed worked hours')).toBeDisabled();
    await user.selectOptions(
      within(dialog).getByLabelText('Employee classification'),
      'private_cst'
    );
    await user.selectOptions(
      within(dialog).getByLabelText('Employer contribution exemption'),
      'does_not_apply'
    );
    await user.type(within(dialog).getByLabelText('Reviewed contribution base (COP)'), '1');
    await user.selectOptions(
      within(dialog).getByLabelText('Transport assistance'),
      'does_not_apply'
    );
    await user.selectOptions(within(dialog).getByLabelText('Withholding review'), 'complete');
    await user.type(within(dialog).getByLabelText('Withholding amount (COP)'), '0');
    await user.click(within(dialog).getByLabelText('Holiday calendar reviewed'));
    await user.click(within(dialog).getByLabelText('Employee rest day reviewed'));
    await user.click(within(dialog).getByLabelText('Benefits and provisions reviewed'));
    await user.type(
      within(dialog).getByLabelText('Employee review reason'),
      'Reviewed exact attendance evidence'
    );
    await user.click(
      within(dialog).getByLabelText(
        'I reviewed the effective policy, its sources and documented limitations for this whole period.'
      )
    );
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Calculated exact hourly payroll evidence'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).toHaveBeenCalledWith(
      [expect.objectContaining({ userId: 'worker-1', ordinaryWorkedSeconds: 1 })],
      'a'.repeat(64),
      true,
      'Calculated exact hourly payroll evidence'
    );
  });

  it('does not submit until policy acknowledgement and review evidence are explicit', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={vi.fn()}
        onSubmit={onSubmit}
      />
    );
    await user.click(screen.getByRole('button', { name: 'Calculate new revision' }));
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Select at least one employee and complete every displayed value with a private review reason.'
    );
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('ofrece cerrar el turno abierto desde el bloqueo de nomina y preserva los borradores al presionar Escape', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.derivedWorkedSeconds = 0;
    mocks.preparation.employees[0]!.attendanceBlockers = ['attendance_evidence_incomplete'];
    mocks.preparation.employees[0]!.openShifts = [
      {
        id: 'shift-open-1',
        siteId: 'site-1',
        siteName: 'Central',
        clockedInAt: '2026-08-10T13:00:00.000Z',
        hasOpenBreak: false,
        openBreakStartedAt: null,
        hasOpenCashSession: false,
        earliestLegalCloseAt: '2026-08-10T13:00:00.001Z',
      },
    ];

    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={onClose}
        onSubmit={vi.fn()}
      />
    );

    const reviewInput = screen.getByLabelText('Private review reason');
    await user.type(reviewInput, 'Borrador de revision conservado');

    await user.click(screen.getByRole('button', { name: 'Close open shift' }));
    const childDialog = await screen.findByRole('dialog');
    expect(childDialog).toHaveTextContent('Close shift · Ana Worker');

    // Escape cierra solo el modal hijo, no llama onClose del padre y preserva el borrador
    await user.keyboard('{Escape}');
    expect(onClose).not.toHaveBeenCalled();
    expect(await screen.findByLabelText('Private review reason')).toHaveValue(
      'Borrador de revision conservado'
    );
  });

  it('muestra advertencia persistente y deshabilita el recalculo cuando hay turnos mayores a 24 horas sin corregir', () => {
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.derivedWorkedSeconds = 30 * 3600;
    mocks.preparation.employees[0]!.uncorrectedOverlongShiftIds = ['shift-overlong-1'];

    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={vi.fn()}
        onSubmit={vi.fn()}
      />
    );

    expect(screen.getByTestId('payroll-overlong-warning-worker-1')).toHaveTextContent('Ana Worker');
    expect(screen.getByRole('link', { name: /Correct attendance/i })).toHaveAttribute(
      'href',
      '/schedule#attendance'
    );
    expect(screen.getByRole('button', { name: 'Calculate new revision' })).toBeDisabled();
  });

  it('muestra aviso de autocierre en vez del boton cuando el turno abierto pertenece al usuario actual', () => {
    mocks.currentUser = { id: 'worker-1', role: 'admin', email: 'worker@example.com' };
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.attendanceBlockers = ['attendance_evidence_incomplete'];
    mocks.preparation.employees[0]!.openShifts = [
      {
        id: 'shift-self-1',
        siteId: 'site-1',
        siteName: 'Central',
        clockedInAt: '2026-08-10T13:00:00.000Z',
        hasOpenBreak: false,
        openBreakStartedAt: null,
        hasOpenCashSession: false,
        earliestLegalCloseAt: '2026-08-10T13:00:00.001Z',
      },
    ];

    render(
      <PayrollRecalculationForm
        run={run}
        saving={false}
        error={null}
        onClose={vi.fn()}
        onSubmit={vi.fn()}
      />
    );

    expect(screen.queryByRole('button', { name: 'Close open shift' })).not.toBeInTheDocument();
    expect(screen.getByText(/own clock-out control/i)).toBeInTheDocument();
  });
});
