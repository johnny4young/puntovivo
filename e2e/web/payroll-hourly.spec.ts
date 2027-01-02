import path from 'node:path';
import Database from 'better-sqlite3';
import { expect, test } from '@playwright/test';
import { attachClientIssueTracker, ensureLanguage, login } from './support/app';
import { seedHourlyPayrollScenario } from './support/db';

test('submits authoritative hourly attendance without decimal precision loss', async ({
  page,
}, info) => {
  const scenario = seedHourlyPayrollScenario(`payroll-hourly-${info.parallelIndex}-${Date.now()}`);
  const tracker = attachClientIssueTracker(page);
  await login(page, { ...scenario.admin, defaultPath: '/company' });
  await ensureLanguage(page, 'en');
  await page.goto('/schedule');

  await page.getByRole('button', { name: 'Pre-payroll', exact: true }).click();
  const payroll = page.getByTestId('payroll-panel');
  await payroll.getByRole('button', { name: 'Create period', exact: true }).click();
  let dialog = page.getByRole('dialog', { name: 'Create period', exact: true });
  await dialog.getByLabel('First covered date', { exact: true }).fill('2026-08-01');
  await dialog.getByLabel('Exclusive end date', { exact: true }).fill('2026-09-01');
  await dialog.getByLabel('Pay date', { exact: true }).fill('2026-09-05');
  await dialog
    .getByLabel('Private review reason', { exact: true })
    .fill('Reviewed exact hourly payroll period');
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog).toBeHidden();

  await payroll.getByRole('button', { name: 'Open runs', exact: true }).click();
  await payroll.getByRole('button', { name: 'Create run', exact: true }).click();
  dialog = page.getByRole('dialog', { name: 'Create run', exact: true });
  await dialog
    .getByLabel('Private review reason', { exact: true })
    .fill('Created exact hourly payroll run');
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog).toBeHidden();

  await payroll.getByRole('button', { name: 'Calculate new revision', exact: true }).click();
  dialog = page.getByRole('dialog', { name: 'Calculate immutable revision', exact: true });
  await expect(dialog).toContainText(scenario.workerName);
  await expect(dialog).toContainText('This authoritative value is locked');
  const hours = dialog.getByLabel('Reviewed worked hours', { exact: true });
  await expect(hours).toBeDisabled();
  await expect(hours).toHaveValue(String(scenario.expectedWorkedSeconds / 3600));
  await dialog
    .getByRole('combobox', { name: 'Employee classification', exact: true })
    .selectOption('private_cst');
  await dialog
    .getByRole('combobox', { name: 'Employer contribution exemption', exact: true })
    .selectOption('does_not_apply');
  await dialog.getByLabel('Reviewed contribution base (COP)', { exact: true }).fill('10');
  await dialog
    .getByRole('combobox', { name: 'Transport assistance', exact: true })
    .selectOption('does_not_apply');
  await dialog
    .getByRole('combobox', { name: 'Withholding review', exact: true })
    .selectOption('complete');
  await dialog.getByLabel('Withholding amount (COP)', { exact: true }).fill('0');
  await dialog.getByLabel('Holiday calendar reviewed', { exact: true }).check();
  await dialog.getByLabel('Employee rest day reviewed', { exact: true }).check();
  await dialog.getByLabel('Benefits and provisions reviewed', { exact: true }).check();
  await dialog
    .getByLabel('Employee review reason', { exact: true })
    .fill('Reviewed exact one-second attendance evidence');
  await dialog
    .getByLabel(
      'I reviewed the effective policy, its sources and documented limitations for this whole period.',
      { exact: true }
    )
    .check();
  await dialog
    .getByLabel('Private review reason', { exact: true })
    .fill('Calculated exact one-second payroll revision');
  await page.screenshot({
    path: info.outputPath('hourly-authoritative-input.png'),
    fullPage: true,
  });
  await dialog.getByRole('button', { name: 'Calculate new revision', exact: true }).click();
  await expect(dialog).toBeHidden();
  await expect(payroll).toContainText('Current revision 1');
  await page.screenshot({
    path: info.outputPath('hourly-authoritative-seconds.png'),
    fullPage: true,
  });

  const db = new Database(path.join(process.cwd(), 'packages/server/data/local.db'), {
    readonly: true,
  });
  try {
    const row = db
      .prepare(
        `select result.source_snapshot_json as sourceSnapshot,
                result.gross_amount as grossAmount,
                result.net_amount as netAmount
           from payroll_employee_results result
           join users employee
             on employee.id = result.user_id and employee.tenant_id = result.tenant_id
          where result.tenant_id = ? and employee.id = ?
          order by result.created_at desc, result.id desc
          limit 1`
      )
      .get(scenario.tenantId, scenario.worker.id) as
      { sourceSnapshot: string; grossAmount: number; netAmount: number } | undefined;
    expect(row).toBeDefined();
    const snapshot = JSON.parse(row!.sourceSnapshot) as {
      settlementReview: { ordinaryWorkedSeconds: number };
    };
    expect(snapshot.settlementReview.ordinaryWorkedSeconds).toBe(1);
    expect(row).toMatchObject({ grossAmount: 10, netAmount: 9.2 });
  } finally {
    db.close();
  }
  expect(tracker.getIssues()).toEqual([]);
});

test('bloquea siete turnos nocturnos hasta revisar horas extra y persiste el desglose congelado', async ({
  page,
}, info) => {
  const scenario = seedHourlyPayrollScenario(
    `payroll-overtime-${info.parallelIndex}-${Date.now()}`,
    {
      payAmount: 10000,
      shifts: [
        { clockedInAt: '2026-08-03T23:00:00.000Z', clockedOutAt: '2026-08-04T09:00:00.000Z' },
        { clockedInAt: '2026-08-04T23:00:00.000Z', clockedOutAt: '2026-08-05T09:00:00.000Z' },
        { clockedInAt: '2026-08-05T23:00:00.000Z', clockedOutAt: '2026-08-06T09:00:00.000Z' },
        { clockedInAt: '2026-08-06T23:00:00.000Z', clockedOutAt: '2026-08-07T09:00:00.000Z' },
        { clockedInAt: '2026-08-07T23:00:00.000Z', clockedOutAt: '2026-08-08T09:00:00.000Z' },
        { clockedInAt: '2026-08-08T23:00:00.000Z', clockedOutAt: '2026-08-09T09:00:00.000Z' },
        { clockedInAt: '2026-08-09T23:00:00.000Z', clockedOutAt: '2026-08-10T09:00:00.000Z' },
      ],
    }
  );
  const tracker = attachClientIssueTracker(page);
  await login(page, { ...scenario.admin, defaultPath: '/company' });
  await ensureLanguage(page, 'en');
  await page.goto('/schedule');

  await page.getByRole('button', { name: 'Pre-payroll', exact: true }).click();
  const payroll = page.getByTestId('payroll-panel');
  await payroll.getByRole('button', { name: 'Create period', exact: true }).click();
  let dialog = page.getByRole('dialog', { name: 'Create period', exact: true });
  await dialog.getByLabel('First covered date', { exact: true }).fill('2026-08-01');
  await dialog.getByLabel('Exclusive end date', { exact: true }).fill('2026-09-01');
  await dialog.getByLabel('Pay date', { exact: true }).fill('2026-09-05');
  await dialog
    .getByLabel('Private review reason', { exact: true })
    .fill('Reviewed overtime payroll period');
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog).toBeHidden();

  await payroll.getByRole('button', { name: 'Open runs', exact: true }).click();
  await payroll.getByRole('button', { name: 'Create run', exact: true }).click();
  dialog = page.getByRole('dialog', { name: 'Create run', exact: true });
  await dialog
    .getByLabel('Private review reason', { exact: true })
    .fill('Created overtime payroll run');
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog).toBeHidden();

  await payroll.getByRole('button', { name: 'Calculate new revision', exact: true }).click();
  dialog = page.getByRole('dialog', { name: 'Calculate immutable revision', exact: true });
  await expect(dialog).toContainText('Breakdown: 46h regular · 24h overtime (2h day, 22h night)');
  await expect(dialog).toContainText(
    'Included in total: 41h ordinary night · 10h Sunday · 10h on holidays'
  );

  await dialog
    .getByRole('combobox', { name: 'Employee classification', exact: true })
    .selectOption('private_cst');
  await dialog
    .getByRole('combobox', { name: 'Employer contribution exemption', exact: true })
    .selectOption('does_not_apply');
  await dialog.getByLabel('Reviewed contribution base (COP)', { exact: true }).fill('870000');
  await dialog
    .getByRole('combobox', { name: 'Transport assistance', exact: true })
    .selectOption('does_not_apply');
  await dialog
    .getByRole('combobox', { name: 'Withholding review', exact: true })
    .selectOption('complete');
  await dialog.getByLabel('Withholding amount (COP)', { exact: true }).fill('0');
  await dialog.getByLabel(/Holiday calendar reviewed/).check();
  await dialog.getByLabel(/Employee rest day reviewed/).check();
  await dialog.getByLabel('Benefits and provisions reviewed', { exact: true }).check();
  await dialog
    .getByLabel('Employee review reason', { exact: true })
    .fill('Reviewed seven night shifts and overtime hours');
  await dialog
    .getByLabel(
      'I reviewed the effective policy, its sources and documented limitations for this whole period.',
      { exact: true }
    )
    .check();
  await dialog
    .getByLabel('Private review reason', { exact: true })
    .fill('Calculated overtime payroll revision');

  // Sin resolver la revision de recargos el envio queda bloqueado en validacion.
  await dialog.getByRole('button', { name: 'Calculate new revision', exact: true }).click();
  await expect(dialog.getByRole('alert')).toBeVisible();

  await dialog
    .getByRole('combobox', { name: 'Overtime and night hours review', exact: true })
    .selectOption('manual_concept_added');
  await dialog.getByLabel('Stable code', { exact: true }).fill('overtime_surcharge');
  await dialog.getByLabel('Label', { exact: true }).fill('Overtime surcharges');
  await dialog.getByLabel('Amount', { exact: true }).fill('170000');
  await dialog
    .getByLabel('Concept review reason', { exact: true })
    .fill('22h night overtime and 2h day overtime surcharges');
  await dialog.getByRole('button', { name: 'Calculate new revision', exact: true }).click();
  await expect(dialog).toBeHidden();

  await payroll.getByRole('button', { name: 'View evidence', exact: true }).click();
  dialog = page.getByRole('dialog', { name: 'Immutable pre-payroll evidence', exact: true });
  await expect(dialog).toContainText('Breakdown: 46h regular · 24h overtime (2h day, 22h night)');
  await expect(dialog).toContainText('Manual concept added');

  const db = new Database(path.join(process.cwd(), 'packages/server/data/local.db'), {
    readonly: true,
  });
  try {
    const row = db
      .prepare(
        `select result.source_snapshot_json as sourceSnapshot,
                result.gross_amount as grossAmount
           from payroll_employee_results result
          where result.tenant_id = ? and result.user_id = ?
          order by result.created_at desc, result.id desc
          limit 1`
      )
      .get(scenario.tenantId, scenario.worker.id) as
      { sourceSnapshot: string; grossAmount: number } | undefined;
    expect(row).toBeDefined();
    expect(row?.grossAmount).toBe(870000);
    const snapshot = JSON.parse(row!.sourceSnapshot) as {
      attendanceClassification: {
        regularSeconds: number;
        overtimeSeconds: number;
        ordinaryNightSeconds: number;
        sundaySeconds: number;
        holidaySeconds: number;
      };
      settlementReview: {
        overtimeReview: { status: string; reviewedByUserId: string; reviewedAt: string };
      };
    };
    expect(snapshot.attendanceClassification).toMatchObject({
      regularSeconds: 46 * 3600,
      overtimeSeconds: 24 * 3600,
      ordinaryNightSeconds: 41 * 3600,
      sundaySeconds: 10 * 3600,
      holidaySeconds: 10 * 3600,
    });
    expect(snapshot.settlementReview.overtimeReview).toMatchObject({
      status: 'manual_concept_added',
      reviewedByUserId: scenario.admin.id,
    });
  } finally {
    db.close();
  }
  expect(tracker.getIssues()).toEqual([]);
});
