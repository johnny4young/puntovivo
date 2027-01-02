import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import i18next from '@/i18n';
import { cleanup, render, screen, within } from '@/test/utils';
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
        payableDays: {
          periodDays: 30,
          maxPayrollDays: 30,
          maxTransportDays: 30,
          proposedTransportDays: null as number | null,
        },
        attendanceBlockers: [] as string[],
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
  mocks.preparation.employees[0]!.payableDays = {
    periodDays: 30,
    maxPayrollDays: 30,
    maxTransportDays: 30,
    proposedTransportDays: null,
  };
  mocks.preparation.employees[0]!.attendanceBlockers = [];
  mocks.preparation.employees[0]!.configurationBlockers = [];
});

function mountForm() {
  const onSubmit = vi.fn().mockResolvedValue(undefined);
  const form = () => (
    <PayrollRecalculationForm
      run={run}
      saving={false}
      error={null}
      onClose={vi.fn()}
      onSubmit={onSubmit}
    />
  );
  const { rerender } = render(form());
  return { onSubmit, refetched: () => rerender(form()) };
}

const renderForm = () => mountForm().onSubmit;

/** Complete every review except the day counts and the transport decision. */
async function completeReview(user: ReturnType<typeof userEvent.setup>) {
  await user.selectOptions(screen.getByLabelText('Employee classification'), 'private_cst');
  await user.selectOptions(
    screen.getByLabelText('Employer contribution exemption'),
    'does_not_apply'
  );
  await user.type(screen.getByLabelText('Reviewed contribution base (COP)'), '1000000');
  await user.selectOptions(screen.getByLabelText('Withholding review'), 'complete');
  await user.type(screen.getByLabelText('Withholding amount (COP)'), '0');
  await user.click(screen.getByLabelText('Holiday calendar reviewed'));
  await user.click(screen.getByLabelText('Employee rest day reviewed'));
  await user.click(screen.getByLabelText('Benefits and provisions reviewed'));
  await user.type(screen.getByLabelText('Employee review reason'), 'Reviewed payroll evidence');
  await user.click(screen.getByLabelText(/I reviewed the effective policy/));
  await user.type(screen.getByLabelText('Private review reason'), 'Reviewed payroll period');
}

const calculate = (user: ReturnType<typeof userEvent.setup>) =>
  user.click(screen.getByRole('button', { name: 'Calculate new revision' }));

describe('PayrollRecalculationForm', () => {
  it('propone los días del servidor y rechaza uno más con un mensaje específico', async () => {
    const user = userEvent.setup();
    mocks.preparation.employees[0]!.payableDays = {
      periodDays: 15,
      maxPayrollDays: 15,
      maxTransportDays: 15,
      proposedTransportDays: null,
    };
    const onSubmit = renderForm();
    const days = screen.getByLabelText('Payroll days (0–15)');
    expect(days).toHaveValue('15');
    expect(screen.queryByText(/already cover/)).not.toBeInTheDocument();
    await completeReview(user);
    await user.selectOptions(screen.getByLabelText('Transport assistance'), 'applies');
    await user.clear(days);
    await user.type(days, '16');
    await calculate(user);
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Ana Worker: payroll days exceed the available maximum (15).'
    );
    expect(onSubmit).not.toHaveBeenCalled();
    await user.clear(days);
    await user.type(days, '15');
    await calculate(user);
    expect(onSubmit.mock.calls[0]![0]).toEqual([
      expect.objectContaining({
        payrollDays: 15,
        transportAssistance: 'applies',
        transportAssistanceDays: null,
      }),
    ]);
  });

  it('pide los días de transporte solo por hora y los descarta si el auxilio no aplica', async () => {
    const user = userEvent.setup();
    const employee = mocks.preparation.employees[0]!;
    employee.payBasis = 'hourly';
    employee.derivedWorkedSeconds = 28_800;
    employee.payableDays = {
      periodDays: 15,
      maxPayrollDays: 15,
      maxTransportDays: 15,
      proposedTransportDays: 4,
    };
    const onSubmit = renderForm();
    expect(screen.queryByLabelText(/Transport days/)).not.toBeInTheDocument();
    await completeReview(user);
    await user.selectOptions(screen.getByLabelText('Transport assistance'), 'applies');
    const days = screen.getByLabelText('Transport days (0–15)');
    expect(days).toHaveValue('4');
    await user.clear(days);
    await user.type(days, '16');
    await calculate(user);
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Ana Worker: transport assistance days exceed the available maximum (15).'
    );
    await user.clear(days);
    await user.type(days, '5');
    await calculate(user);
    await user.selectOptions(screen.getByLabelText('Transport assistance'), 'does_not_apply');
    await calculate(user);
    expect(onSubmit.mock.calls.map(call => call[0][0].transportAssistanceDays)).toEqual([5, null]);
  });

  it.each([
    ['hourly', /Transport days/, '4', '3', 'transportAssistanceDays'],
    ['monthly', /Payroll days/, '15', '14', 'payrollDays'],
  ] as const)(
    'actualiza los días propuestos (%s) y borra la base, la retención y los días escritos solo si cambia la propuesta',
    async (payBasis, label, before, after, field) => {
      const user = userEvent.setup();
      const original = mocks.preparation;
      const prepare = (days: string, authorityToken: string) => {
        mocks.preparation = {
          ...original,
          authorityToken,
          employees: [
            {
              ...original.employees[0]!,
              payBasis,
              derivedWorkedSeconds: payBasis === 'hourly' ? Number(days) * 28_800 : null,
              payableDays: {
                periodDays: 15,
                maxPayrollDays: payBasis === 'monthly' ? Number(days) : 15,
                maxTransportDays: 15,
                proposedTransportDays: payBasis === 'hourly' ? Number(days) : null,
              },
            },
          ],
        };
      };
      try {
        prepare(before, 'a'.repeat(64));
        const { onSubmit, refetched } = mountForm();
        await completeReview(user);
        await user.selectOptions(screen.getByLabelText('Transport assistance'), 'applies');
        expect(screen.getByLabelText(label)).toHaveValue(before);
        prepare(after, 'b'.repeat(64));
        refetched();
        expect(screen.getByLabelText(label)).toHaveValue(after);
        // Both amounts were reviewed for the previous days, so they must be entered again.
        const base = screen.getByLabelText('Reviewed contribution base (COP)');
        const withholding = screen.getByLabelText('Withholding amount (COP)');
        expect(base).toHaveValue('');
        expect(withholding).toHaveValue('');
        await user.type(withholding, '0');
        await calculate(user);
        expect(onSubmit).not.toHaveBeenCalled();
        expect(screen.getByText(/complete every displayed value/)).toBeInTheDocument();
        await user.type(base, '900000');
        await calculate(user);
        expect(onSubmit.mock.calls[0]![0][0]).toMatchObject({
          [field]: Number(after),
          contributionBaseAmount: 900_000,
        });
        expect(onSubmit.mock.calls[0]![1]).toBe('b'.repeat(64));
        // A typed count is never replaced by a later proposal: it is asked for again.
        await user.clear(screen.getByLabelText(label));
        await user.type(screen.getByLabelText(label), '2');
        prepare(after, 'c'.repeat(64));
        refetched();
        expect(screen.getByLabelText(label)).toHaveValue('2');
        expect(base).toHaveValue('900000');
        prepare(before, 'd'.repeat(64));
        refetched();
        expect(screen.getByLabelText(label)).toHaveValue('');
        await user.type(base, '800000');
        await user.type(withholding, '0');
        await calculate(user);
        expect(onSubmit).toHaveBeenCalledTimes(1);
      } finally {
        mocks.preparation = original;
      }
    }
  );

  it('avisa cuando otras corridas ya cubren días del mes y no por un ingreso a mitad de periodo', () => {
    const employee = mocks.preparation.employees[0]!;
    employee.payableDays = {
      periodDays: 6,
      maxPayrollDays: 6,
      maxTransportDays: 6,
      proposedTransportDays: null,
    };
    renderForm();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    cleanup();
    employee.payBasis = 'hourly';
    employee.derivedWorkedSeconds = 28_800;
    employee.payableDays = {
      periodDays: 15,
      maxPayrollDays: 15,
      maxTransportDays: 0,
      proposedTransportDays: 0,
    };
    renderForm();
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Other reviewed or approved runs this month already cover some of these days.'
    );
  });

  it('rechaza el auxilio mensual cuando otra corrida ya pagó el transporte del mes', async () => {
    const user = userEvent.setup();
    mocks.preparation.employees[0]!.payableDays = {
      periodDays: 15,
      maxPayrollDays: 15,
      maxTransportDays: 0,
      proposedTransportDays: null,
    };
    const onSubmit = renderForm();
    await completeReview(user);
    await user.selectOptions(screen.getByLabelText('Transport assistance'), 'applies');
    expect(screen.getByRole('alert')).toHaveTextContent(/already cover some of these days/);
    await calculate(user);
    expect(
      screen.getByText('Ana Worker: transport assistance days exceed the available maximum (0).')
    ).toBeInTheDocument();
    expect(onSubmit).not.toHaveBeenCalled();
  });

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
});
