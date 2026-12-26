import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18next from '@/i18n';
import { render, screen, within } from '@/test/utils';
import type { PayrollRun } from './payrollTypes';

const mocks = vi.hoisted(() => ({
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
        attendanceClassification: null as {
          regularSeconds: number;
          overtimeSeconds: number;
          dayOvertimeSeconds: number;
          nightOvertimeSeconds: number;
          ordinaryNightSeconds: number;
          sundaySeconds: number;
          holidaySeconds: number;
          contextAttendanceIds: string[];
          contextAttendanceCorrectionVersions: Record<string, number>;
          overtimePolicyIds: string[];
          firstDayOfWeek: number;
        } | null,
        requiresOvertimeReview: false,
        attendanceReviewReasons: [] as string[],
        configurationBlockers: [] as string[],
      },
    ],
  },
}));

vi.mock('@/lib/trpc', () => ({
  trpc: {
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
  mocks.preparation.runVersion = 1;
  mocks.preparation.ready = true;
  mocks.preparation.blockers = [];
  mocks.preparation.employees[0]!.payBasis = 'monthly';
  mocks.preparation.employees[0]!.derivedWorkedSeconds = null;
  mocks.preparation.employees[0]!.attendanceBlockers = [];
  mocks.preparation.employees[0]!.attendanceClassification = null;
  mocks.preparation.employees[0]!.requiresOvertimeReview = false;
  mocks.preparation.employees[0]!.attendanceReviewReasons = [];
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

  it('muestra desglose de horas con sub-minuto <1m, subconjuntos y bloquea hasta resolver revision de recargos', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.derivedWorkedSeconds = 70 * 3_600 + 30;
    mocks.preparation.employees[0]!.requiresOvertimeReview = true;
    mocks.preparation.employees[0]!.attendanceClassification = {
      regularSeconds: 46 * 3_600,
      overtimeSeconds: 24 * 3_600 + 30,
      dayOvertimeSeconds: 30,
      nightOvertimeSeconds: 24 * 3_600,
      ordinaryNightSeconds: 41 * 3_600,
      sundaySeconds: 10 * 3_600,
      holidaySeconds: 0,
      contextAttendanceIds: [],
      contextAttendanceCorrectionVersions: {},
      overtimePolicyIds: ['CO-2026-42H'],
      firstDayOfWeek: 1,
    };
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
    expect(within(dialog).getByText(/46h regular/)).toBeInTheDocument();
    expect(within(dialog).getByText(/<1m day/)).toBeInTheDocument();
    expect(within(dialog).getByText(/41h ordinary night · 10h Sunday/)).toBeInTheDocument();
    expect(within(dialog).getByText(/10h Sunday logged/)).toBeInTheDocument();
    expect(within(dialog).getByText(/1× ordinary rate/)).toBeInTheDocument();

    // Completar campos base sin resolver revision de recargos: debe bloquear envio.
    await user.selectOptions(
      within(dialog).getByLabelText('Employee classification'),
      'private_cst'
    );
    await user.selectOptions(
      within(dialog).getByLabelText('Employer contribution exemption'),
      'does_not_apply'
    );
    await user.type(within(dialog).getByLabelText('Reviewed contribution base (COP)'), '870000');
    await user.selectOptions(
      within(dialog).getByLabelText('Transport assistance'),
      'does_not_apply'
    );
    await user.selectOptions(within(dialog).getByLabelText('Withholding review'), 'complete');
    await user.type(within(dialog).getByLabelText('Withholding amount (COP)'), '0');
    await user.click(within(dialog).getByLabelText('Holiday calendar reviewed'));
    await user.click(within(dialog).getByLabelText(/Employee rest day reviewed/));
    await user.click(within(dialog).getByLabelText('Benefits and provisions reviewed'));
    await user.type(
      within(dialog).getByLabelText('Employee review reason'),
      'Reviewed hourly overtime evidence'
    );
    await user.click(
      within(dialog).getByLabelText(
        'I reviewed the effective policy, its sources and documented limitations for this whole period.'
      )
    );
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Calculated overtime reviewed revision'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).not.toHaveBeenCalled();

    // Cambiar a manual_concept_added debe agregar automaticamente una fila de devengo en blanco.
    await user.selectOptions(
      within(dialog).getByLabelText('Overtime and night hours review'),
      'manual_concept_added'
    );
    expect(within(dialog).getByLabelText('Stable code')).toBeInTheDocument();

    // Sin monto positivo sigue bloqueado.
    await user.type(within(dialog).getByLabelText('Stable code'), 'ot_surcharge');
    await user.type(within(dialog).getByLabelText('Label'), 'Overtime surcharge');
    await user.type(within(dialog).getByLabelText('Amount'), '0');
    await user.type(
      within(dialog).getByLabelText('Concept review reason'),
      'Zero amount should not pass'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).not.toHaveBeenCalled();

    // Con monto > 0 permite enviar con overtimeReview manual_concept_added.
    await user.clear(within(dialog).getByLabelText('Amount'));
    await user.type(within(dialog).getByLabelText('Amount'), '170000');
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).toHaveBeenCalledWith(
      [
        expect.objectContaining({
          overtimeReview: { status: 'manual_concept_added' },
          manualConcepts: [expect.objectContaining({ category: 'earning', amount: 170_000 })],
        }),
      ],
      'a'.repeat(64),
      true,
      'Calculated overtime reviewed revision'
    );
  });

  it('muestra motivos de asistencia no clasificable en empleados mensuales y exige motivo de 10+ caracteres en not_applicable', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    mocks.preparation.employees[0]!.payBasis = 'monthly';
    mocks.preparation.employees[0]!.requiresOvertimeReview = true;
    mocks.preparation.employees[0]!.attendanceClassification = null;
    mocks.preparation.employees[0]!.attendanceReviewReasons = ['attendance_evidence_incomplete'];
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
    expect(
      within(dialog).getByText(/Attendance contains an open, overlapping or incomplete record/)
    ).toBeInTheDocument();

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
      'Reviewed monthly employee attendance'
    );
    await user.selectOptions(
      within(dialog).getByLabelText('Overtime and night hours review'),
      'not_applicable'
    );
    await user.type(within(dialog).getByLabelText('Reason not applicable'), 'short');
    await user.click(
      within(dialog).getByLabelText(
        'I reviewed the effective policy, its sources and documented limitations for this whole period.'
      )
    );
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Calculated monthly revision after manual check'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).not.toHaveBeenCalled();

    await user.clear(within(dialog).getByLabelText('Reason not applicable'));
    await user.type(
      within(dialog).getByLabelText('Reason not applicable'),
      'Management role exempt from overtime surcharges'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).toHaveBeenCalledWith(
      [
        expect.objectContaining({
          overtimeReview: {
            status: 'not_applicable',
            reason: 'Management role exempt from overtime surcharges',
          },
        }),
      ],
      'a'.repeat(64),
      true,
      'Calculated monthly revision after manual check'
    );
  });

  it.each([
    { language: 'en', hint: '8h on holidays', reviewed: /^Holiday calendar reviewed/ },
    { language: 'es', hint: '8h en festivos', reviewed: /^Calendario de festivos revisado/ },
  ])(
    'avisa las horas en festivo junto a la casilla del calendario ($language)',
    async ({ language, hint, reviewed }) => {
      await i18next.changeLanguage(language);
      mocks.preparation.employees[0]!.attendanceClassification = {
        regularSeconds: 8 * 3_600,
        overtimeSeconds: 0,
        dayOvertimeSeconds: 0,
        nightOvertimeSeconds: 0,
        ordinaryNightSeconds: 0,
        sundaySeconds: 0,
        holidaySeconds: 8 * 3_600,
        contextAttendanceIds: [],
        contextAttendanceCorrectionVersions: {},
        overtimePolicyIds: ['CO-2026-42H'],
        firstDayOfWeek: 1,
      };
      const form = (current: PayrollRun) => (
        <PayrollRecalculationForm
          run={current}
          saving={false}
          error={null}
          onClose={vi.fn()}
          onSubmit={vi.fn()}
        />
      );
      const { unmount } = render(form(run));
      const checkbox = screen.getByRole('checkbox', { name: reviewed });
      expect(checkbox).toHaveAccessibleName(expect.stringContaining(hint));
      expect(checkbox).not.toBeChecked();
      expect(screen.getAllByText(new RegExp(hint))).toHaveLength(2);
      unmount();

      mocks.preparation.employees[0]!.attendanceClassification.holidaySeconds = 0;
      render(form(run));
      expect(screen.queryByText(new RegExp(hint.slice(3)))).not.toBeInTheDocument();
    }
  );

  it('limpia la fila de devengo vacia autoagregada al cambiar de manual_concept_added a not_applicable', async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    mocks.preparation.employees[0]!.payBasis = 'hourly';
    mocks.preparation.employees[0]!.derivedWorkedSeconds = 8 * 3_600;
    mocks.preparation.employees[0]!.requiresOvertimeReview = true;
    mocks.preparation.employees[0]!.attendanceClassification = {
      regularSeconds: 8 * 3_600,
      overtimeSeconds: 0,
      dayOvertimeSeconds: 0,
      nightOvertimeSeconds: 0,
      ordinaryNightSeconds: 8 * 3_600,
      sundaySeconds: 0,
      holidaySeconds: 0,
      contextAttendanceIds: [],
      contextAttendanceCorrectionVersions: {},
      overtimePolicyIds: ['CO-2026-42H'],
      firstDayOfWeek: 1,
    };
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
    await user.selectOptions(
      within(dialog).getByLabelText('Employee classification'),
      'private_cst'
    );
    await user.selectOptions(
      within(dialog).getByLabelText('Employer contribution exemption'),
      'does_not_apply'
    );
    await user.type(within(dialog).getByLabelText('Reviewed contribution base (COP)'), '80000');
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
      'Reviewed hourly night shift'
    );
    await user.click(
      within(dialog).getByLabelText(
        'I reviewed the effective policy, its sources and documented limitations for this whole period.'
      )
    );
    await user.type(
      within(dialog).getByLabelText('Private review reason'),
      'Recalculated after switching overtime review choice'
    );

    // Seleccionar manual_concept_added agrega fila en blanco; cambiar a not_applicable debe quitarla sin bloquear envio.
    await user.selectOptions(
      within(dialog).getByLabelText('Overtime and night hours review'),
      'manual_concept_added'
    );
    expect(within(dialog).getByLabelText('Stable code')).toBeInTheDocument();

    await user.selectOptions(
      within(dialog).getByLabelText('Overtime and night hours review'),
      'not_applicable'
    );
    expect(within(dialog).queryByLabelText('Stable code')).not.toBeInTheDocument();
    await user.type(
      within(dialog).getByLabelText('Reason not applicable'),
      'Management role exempt from overtime surcharges'
    );
    await user.click(within(dialog).getByRole('button', { name: 'Calculate new revision' }));
    expect(onSubmit).toHaveBeenCalledWith(
      [
        expect.objectContaining({
          overtimeReview: {
            status: 'not_applicable',
            reason: 'Management role exempt from overtime surcharges',
          },
          manualConcepts: [],
        }),
      ],
      'a'.repeat(64),
      true,
      'Recalculated after switching overtime review choice'
    );
  });
});
