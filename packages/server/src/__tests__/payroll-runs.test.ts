/** End-to-end private pre-payroll run qualification without HTTP or external providers. */
import { randomUUID } from 'node:crypto';
import type Database from 'better-sqlite3';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  approvePayrollRun,
  createPayrollRun,
  recalculatePayrollRun,
  reviewPayrollRun,
} from '../application/payroll/runs.js';
import type { WorkforceCommandContext } from '../application/workforce/writer.js';
import { createPayrollPeriod } from '../application/payroll/periods.js';
import { closeDatabase, getDatabase, initDatabase } from '../db/index.js';
import {
  auditLogs,
  payrollConceptLines,
  payrollEmployeeResults,
  payrollResultSources,
  payrollRunEvents,
  payrollRunRevisions,
  payrollRuns,
  syncOutbox,
} from '../db/schema.js';
import type { PayrollEmployeeSettlementInput } from '../trpc/schemas/payroll.js';
import { listEmployeeAttendance } from '../services/labor/attendance-report.js';
import {
  getPayrollRunPreparation,
  prepareRegularPayrollRunAuthority,
} from '../services/payroll/preparation.js';

function sqlite() {
  return (getDatabase() as unknown as { $client: Database.Database }).$client;
}

function context(overrides: Partial<WorkforceCommandContext> = {}): WorkforceCommandContext {
  return {
    db: getDatabase(),
    tenantId: 'tenant',
    user: { id: 'admin', role: 'admin', email: 'admin@example.test', tenantId: 'tenant' },
    deviceId: 'device-1',
    envelope: {
      operationId: randomUUID(),
      idempotencyKey: randomUUID(),
      clientCreatedAt: new Date().toISOString(),
    },
    completeInTransaction: vi.fn(),
    ...overrides,
  };
}

function seedWorker(
  userId: string,
  basis: 'monthly' | 'hourly',
  amount: number,
  window: { from?: string; until?: string | null } = {}
): void {
  const effectiveFrom = window.from ?? '2026-01-01';
  const effectiveUntil = window.until ?? null;
  sqlite()
    .prepare(
      `INSERT INTO users(id,tenant_id,name,email,password_hash,role)
       VALUES (?,?,?,?,'unused','cashier')`
    )
    .run(userId, 'tenant', userId, `${userId}@example.test`);
  sqlite()
    .prepare(
      `INSERT INTO employment_contracts(
        id,tenant_id,user_id,site_id,position,effective_from,effective_until,time_zone,currency_code,
        pay_basis,pay_amount,version,created_by_user_id,updated_by_user_id
      ) VALUES (?, 'tenant', ?, 'site', 'Operator', ?, ?, 'America/Bogota',
        'COP', ?, ?, 1, 'admin', 'admin')`
    )
    .run(`contract-${userId}`, userId, effectiveFrom, effectiveUntil, basis, amount);
  sqlite()
    .prepare(
      `INSERT INTO payroll_employee_profiles(
        id,tenant_id,user_id,site_id,country_code,identification_type,
        identification_number,contributor_type,contract_kind,integral_salary,
        arl_risk_class,transport_assistance_eligible,payment_method,
        effective_from,effective_until,created_by_user_id,updated_by_user_id
      ) VALUES (?, 'tenant', ?, 'site', 'CO', 'CC', ?, '01', 'indefinite', 0,
        1, 0, 'cash', ?, ?, 'admin', 'admin')`
    )
    .run(`profile-${userId}`, userId, `1000${userId}`, effectiveFrom, effectiveUntil);
}

function settlement(
  userId: string,
  overrides: Partial<PayrollEmployeeSettlementInput> = {}
): PayrollEmployeeSettlementInput {
  return {
    userId,
    payrollDays: 30,
    ordinaryWorkedSeconds: null,
    employeeClassification: 'private_cst',
    holidayCalendarReviewed: true,
    employeeRestDayReviewed: true,
    contributionExemption: 'does_not_apply',
    contributionBaseAmount: 2_000_000,
    transportAssistance: 'does_not_apply',
    withholding: {
      status: 'complete',
      amount: 0,
      reason: 'Reviewed withholding for this payroll period',
    },
    benefitsReviewed: true,
    reviewReason: 'Reviewed against private employee payroll evidence',
    manualConcepts: [],
    ...overrides,
  };
}

async function period(fromDate = '2026-08-01', untilDate = '2026-09-01', payDate = '2026-09-05') {
  return createPayrollPeriod(context(), {
    countryCode: 'CO',
    frequency: 'monthly',
    fromDate,
    untilDate,
    payDate,
    currencyCode: 'COP',
    reason: `Reviewed payroll period ${fromDate}`,
  });
}

async function regularRun(periodId: string) {
  return createPayrollRun(context(), {
    periodId,
    kind: 'regular',
    originalRunId: null,
    reason: 'Created regular payroll run for review',
  });
}

async function authorityToken(runId: string): Promise<string> {
  return (await getPayrollRunPreparation(getDatabase(), 'tenant', runId)).authorityToken;
}

async function approveRun(
  run: Awaited<ReturnType<typeof createPayrollRun>>,
  employees: PayrollEmployeeSettlementInput[]
) {
  const calculated = await recalculatePayrollRun(context(), {
    runId: run.id,
    expectedVersion: run.version,
    authorityToken: await authorityToken(run.id),
    policyAcknowledged: true,
    employees,
    reason: 'Calculated reviewed payroll employee evidence',
  });
  const reviewed = await reviewPayrollRun(context(), {
    runId: run.id,
    expectedVersion: calculated.version,
    expectedRevision: calculated.currentRevision,
    reason: 'Reviewed exact complete payroll revision',
  });
  return approvePayrollRun(context(), {
    runId: run.id,
    expectedVersion: reviewed.version,
    expectedRevision: reviewed.currentRevision,
    reason: 'Approved exact reviewed payroll revision',
  });
}

beforeEach(async () => {
  await initDatabase({ dbPath: ':memory:', seedData: false });
  sqlite().exec(`
    INSERT INTO tenants(id,name,slug,default_currency_code) VALUES
      ('tenant','Tenant','tenant-runs','COP'),('foreign','Foreign','foreign-runs','COP');
    INSERT INTO companies(id,tenant_id,name) VALUES
      ('company','tenant','Company'),('foreign-company','foreign','Foreign');
    INSERT INTO sites(id,tenant_id,company_id,name) VALUES
      ('site','tenant','company','Central'),('foreign-site','foreign','foreign-company','Foreign');
    INSERT INTO users(id,tenant_id,name,email,password_hash,role) VALUES
      ('admin','tenant','Admin','admin@example.test','unused','admin'),
      ('manager','tenant','Manager','manager@example.test','unused','manager'),
      ('foreign-admin','foreign','Foreign','foreign@example.test','unused','admin');
    INSERT INTO tenant_locale_settings(tenant_id,country_code) VALUES
      ('tenant','CO'),('foreign','CO');
  `);
});

afterEach(() => closeDatabase());

describe('payroll run application service', () => {
  it('freezes sources, persists exact-rate concepts, and advances draft to approved', async () => {
    seedWorker('monthly-a', 'monthly', 2_000_000);
    const payrollPeriod = await period();
    const created = await regularRun(payrollPeriod.id);
    const calculated = await recalculatePayrollRun(context(), {
      runId: created.id,
      expectedVersion: created.version,
      authorityToken: await authorityToken(created.id),
      policyAcknowledged: true,
      employees: [settlement('monthly-a')],
      reason: 'Calculated reviewed payroll employee evidence',
    });
    expect(calculated).toMatchObject({ status: 'draft', currentRevision: 1, version: 2 });
    expect(getDatabase().select().from(payrollRunRevisions).get()).toMatchObject({
      status: 'complete',
      grossAmount: 2_000_000,
      deductionAmount: 160_000,
      netAmount: 1_840_000,
      employerContributionAmount: 600_440,
      blockers: [],
    });
    const employeeResult = getDatabase().select().from(payrollEmployeeResults).get()!;
    expect(employeeResult.sourceSnapshot).toMatchObject({
      employmentContractId: 'contract-monthly-a',
      settlementReview: {
        operationId: expect.any(String),
        payrollDays: 30,
        reviewReason: 'Reviewed against private employee payroll evidence',
      },
      adjustmentSource: null,
    });
    expect(
      getDatabase()
        .select()
        .from(payrollResultSources)
        .all()
        .map(row => row.kind)
        .sort()
    ).toEqual(['employment_contract', 'payroll_profile', 'policy']);
    expect(
      getDatabase()
        .select()
        .from(payrollConceptLines)
        .all()
        .find(line => line.code === 'arl')
    ).toMatchObject({ rate: 0.00522, amount: 10_440 });
    const reviewed = await reviewPayrollRun(context(), {
      runId: created.id,
      expectedVersion: calculated.version,
      expectedRevision: 1,
      reason: 'Reviewed exact complete payroll revision',
    });
    const approved = await approvePayrollRun(context(), {
      runId: created.id,
      expectedVersion: reviewed.version,
      expectedRevision: 1,
      reason: 'Approved exact reviewed payroll revision',
    });
    expect(approved).toMatchObject({ status: 'approved', approvedRevision: 1, version: 4 });
    expect(
      getDatabase()
        .select()
        .from(payrollRunEvents)
        .all()
        .map(row => row.kind)
    ).toEqual(['created', 'recalculated', 'reviewed', 'approved']);
    const publicEvidence = JSON.stringify({
      approved,
      audit: getDatabase().select().from(auditLogs).all(),
    });
    expect(publicEvidence).not.toContain('1000monthly-a');
    expect(publicEvidence).not.toContain('Reviewed exact complete payroll revision');
  });

  it('blocks the entire revision when one employee is incomplete, then appends a corrected revision', async () => {
    seedWorker('monthly-a', 'monthly', 2_000_000);
    seedWorker('monthly-b', 'monthly', 2_000_000);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const blocked = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [
        settlement('monthly-a'),
        settlement('monthly-b', { transportAssistance: 'review_required' }),
      ],
      reason: 'Attempt calculation with incomplete employee review',
    });
    expect(blocked).toMatchObject({ currentRevision: 1, version: 2 });
    expect(getDatabase().select().from(payrollRunRevisions).get()).toMatchObject({
      status: 'blocked',
      grossAmount: 0,
      netAmount: 0,
    });
    const blockedResults = getDatabase().select().from(payrollEmployeeResults).all();
    expect(blockedResults).toHaveLength(2);
    expect(blockedResults.every(row => row.status === 'blocked' && row.grossAmount === 0)).toBe(
      true
    );
    expect(blockedResults.flatMap(row => row.blockers)).toEqual(
      expect.arrayContaining([
        'run_contains_blocked_employee',
        'transport_assistance_review_required',
      ])
    );
    expect(getDatabase().select().from(payrollConceptLines).all()).toEqual([]);
    await expect(
      reviewPayrollRun(context(), {
        runId: run.id,
        expectedVersion: blocked.version,
        expectedRevision: 1,
        reason: 'Cannot review a blocked payroll revision',
      })
    ).rejects.toMatchObject({ reason: 'blocked' });
    const corrected = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: blocked.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [settlement('monthly-a'), settlement('monthly-b')],
      reason: 'Recalculated after completing every employee review',
    });
    expect(corrected).toMatchObject({ currentRevision: 2, version: 3 });
    expect(
      getDatabase()
        .select()
        .from(payrollRunRevisions)
        .all()
        .map(row => row.status)
    ).toEqual(['blocked', 'complete']);
    expect(getDatabase().select().from(payrollConceptLines).all().length).toBeGreaterThan(0);
  });

  it('rejects silent employee omission and does not depend on current active flags', async () => {
    seedWorker('monthly-a', 'monthly', 2_000_000);
    seedWorker('monthly-b', 'monthly', 2_000_000);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    await expect(
      recalculatePayrollRun(context(), {
        runId: run.id,
        expectedVersion: run.version,
        authorityToken: await authorityToken(run.id),
        policyAcknowledged: true,
        employees: [settlement('monthly-a')],
        reason: 'Attempt to omit one authoritative payroll employee',
      })
    ).rejects.toMatchObject({ reason: 'employee_set' });
    expect(getDatabase().select().from(payrollRunRevisions).all()).toEqual([]);
    sqlite().exec(`
      UPDATE users SET is_active = 0 WHERE id = 'monthly-b';
      UPDATE sites SET is_active = 0 WHERE id = 'site';
    `);
    const calculated = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [settlement('monthly-a'), settlement('monthly-b')],
      reason: 'Calculate every employee from effective historical evidence',
    });
    expect(calculated).toMatchObject({ currentRevision: 1, version: 2 });
  });

  it('includes a single partial-period employment window instead of omitting the employee', async () => {
    seedWorker('mid-period', 'monthly', 2_000_000, {
      from: '2026-08-15',
      until: '2026-08-25',
    });
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const preparation = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(preparation).toMatchObject({
      ready: true,
      employees: [
        expect.objectContaining({
          userId: 'mid-period',
          payBasis: 'monthly',
          configurationBlockers: [],
        }),
      ],
    });
    const calculated = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: preparation.authorityToken,
      policyAcknowledged: true,
      employees: [settlement('mid-period', { payrollDays: 10 })],
      reason: 'Calculate the reviewed partial employment window',
    });
    expect(calculated).toMatchObject({ currentRevision: 1, version: 2 });
    expect(getDatabase().select().from(payrollRunRevisions).get()).toMatchObject({
      status: 'complete',
    });
  });

  it('rejects a stale preparation token before writing a revision', async () => {
    seedWorker('monthly-a', 'monthly', 2_000_000);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const staleToken = await authorityToken(run.id);
    sqlite()
      .prepare(
        `UPDATE employment_contracts
         SET pay_amount = 2100000, version = 2, updated_at = '2026-08-20T00:00:00.000Z'
         WHERE id = 'contract-monthly-a'`
      )
      .run();
    expect(await authorityToken(run.id)).not.toBe(staleToken);
    await expect(
      recalculatePayrollRun(context(), {
        runId: run.id,
        expectedVersion: run.version,
        authorityToken: staleToken,
        policyAcknowledged: true,
        employees: [settlement('monthly-a')],
        reason: 'Reject calculation against superseded payroll evidence',
      })
    ).rejects.toMatchObject({ reason: 'authority_changed' });
    expect(getDatabase().select().from(payrollRunRevisions).all()).toEqual([]);
  });

  it('derives hourly evidence through the latest correction and rejects mismatched seconds', async () => {
    seedWorker('hourly-a', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(
        id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at
      ) VALUES (
        'shift-hourly','tenant','hourly-a','site',
        '2026-08-03T13:00:00.000Z','2026-08-03T22:00:00.000Z'
      );
      INSERT INTO employee_shift_breaks(
        id,tenant_id,employee_shift_id,user_id,started_at,ended_at,
        started_by_user_id,ended_by_user_id
      ) VALUES (
        'break-hourly','tenant','shift-hourly','hourly-a',
        '2026-08-03T17:00:00.000Z','2026-08-03T18:00:00.000Z','hourly-a','hourly-a'
      );
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const wrong = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [
        settlement('hourly-a', {
          payrollDays: null,
          ordinaryWorkedSeconds: 7 * 3_600,
          contributionBaseAmount: 70_000,
        }),
      ],
      reason: 'Attempt with attendance seconds that do not reconcile',
    });
    expect(getDatabase().select().from(payrollEmployeeResults).get()).toMatchObject({
      status: 'blocked',
      blockers: ['attendance_seconds_mismatch'],
    });
    sqlite().exec(`
      INSERT INTO employee_shift_corrections(
        id,tenant_id,employee_shift_id,version,clocked_in_at,clocked_out_at,breaks_json,
        reason,created_by_user_id
      ) VALUES (
        'correction-hourly','tenant','shift-hourly',1,
        '2026-08-03T13:00:00.000Z','2026-08-03T21:00:00.000Z',
        '[{"id":"corrected-break","startedAt":"2026-08-03T17:00:00.000Z","endedAt":"2026-08-03T18:00:00.000Z"}]',
        'Manager corrected the clock-out evidence','admin'
      );
    `);
    const corrected = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: wrong.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [
        settlement('hourly-a', {
          payrollDays: null,
          ordinaryWorkedSeconds: 7 * 3_600,
          contributionBaseAmount: 70_000,
        }),
      ],
      reason: 'Recalculate with corrected exact attendance evidence',
    });
    expect(corrected).toMatchObject({ currentRevision: 2, version: 3 });
    const revisions = getDatabase().select().from(payrollRunRevisions).all();
    expect(revisions.map(row => row.status)).toEqual(['blocked', 'complete']);
    expect(revisions[1]).toMatchObject({ grossAmount: 70_000, netAmount: 64_400 });
    expect(
      getDatabase()
        .select()
        .from(payrollResultSources)
        .all()
        .map(row => row.kind)
    ).toContain('attendance_correction');
  });

  it('fails closed when effective attendance intervals overlap', async () => {
    seedWorker('hourly-a', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(
        id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at
      ) VALUES
        ('shift-overlap-a','tenant','hourly-a','site',
          '2026-08-03T13:00:00.000Z','2026-08-03T17:00:00.000Z'),
        ('shift-overlap-b','tenant','hourly-a','site',
          '2026-08-03T16:00:00.000Z','2026-08-03T20:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const preparation = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(preparation.employees[0]).toMatchObject({
      userId: 'hourly-a',
      derivedWorkedSeconds: 8 * 3_600,
      attendanceBlockers: ['attendance_evidence_overlaps'],
    });
    await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: preparation.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-a', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
        }),
      ],
      reason: 'Retain blocked evidence for overlapping attendance',
    });
    expect(getDatabase().select().from(payrollRunRevisions).get()).toMatchObject({
      status: 'blocked',
      blockers: ['attendance_evidence_overlaps'],
    });
  });

  it('prepares multiple hourly employees from the same bounded attendance snapshot', async () => {
    seedWorker('hourly-a', 'hourly', 10_000);
    seedWorker('hourly-b', 'hourly', 12_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(
        id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at
      ) VALUES
        ('shift-batch-a','tenant','hourly-a','site',
          '2026-08-04T13:00:00.000Z','2026-08-04T17:00:00.000Z'),
        ('shift-batch-b','tenant','hourly-b','site',
          '2026-08-04T14:00:00.000Z','2026-08-04T20:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const preparation = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(
      Object.fromEntries(
        preparation.employees.map(employee => [employee.userId, employee.derivedWorkedSeconds])
      )
    ).toEqual({ 'hourly-a': 4 * 3_600, 'hourly-b': 6 * 3_600 });
    const calculated = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: preparation.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-a', {
          payrollDays: null,
          ordinaryWorkedSeconds: 4 * 3_600,
          contributionBaseAmount: 40_000,
        }),
        settlement('hourly-b', {
          payrollDays: null,
          ordinaryWorkedSeconds: 6 * 3_600,
          contributionBaseAmount: 72_000,
        }),
      ],
      reason: 'Calculate multiple employees from one attendance snapshot',
    });
    expect(calculated).toMatchObject({ currentRevision: 1, version: 2 });
    expect(getDatabase().select().from(payrollEmployeeResults).all()).toHaveLength(2);
  });

  it('rolls back every revision row when transactional command completion fails', async () => {
    seedWorker('monthly-a', 'monthly', 2_000_000);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const before = {
      run: getDatabase().select().from(payrollRuns).get(),
      revisions: getDatabase().select().from(payrollRunRevisions).all(),
      results: getDatabase().select().from(payrollEmployeeResults).all(),
      sources: getDatabase().select().from(payrollResultSources).all(),
      concepts: getDatabase().select().from(payrollConceptLines).all(),
      events: getDatabase().select().from(payrollRunEvents).all(),
      audit: getDatabase().select().from(auditLogs).all(),
    };
    await expect(
      recalculatePayrollRun(
        context({
          completeInTransaction: vi.fn(() => {
            throw new Error('Injected completion fault');
          }),
        }),
        {
          runId: run.id,
          expectedVersion: run.version,
          authorityToken: await authorityToken(run.id),
          policyAcknowledged: true,
          employees: [settlement('monthly-a')],
          reason: 'Calculation that must roll back atomically',
        }
      )
    ).rejects.toThrow('Injected completion fault');
    expect({
      run: getDatabase().select().from(payrollRuns).get(),
      revisions: getDatabase().select().from(payrollRunRevisions).all(),
      results: getDatabase().select().from(payrollEmployeeResults).all(),
      sources: getDatabase().select().from(payrollResultSources).all(),
      concepts: getDatabase().select().from(payrollConceptLines).all(),
      events: getDatabase().select().from(payrollRunEvents).all(),
      audit: getDatabase().select().from(auditLogs).all(),
    }).toEqual(before);
  });

  it('keeps adjustments append-only and prevents a second automatic salary', async () => {
    seedWorker('monthly-a', 'monthly', 2_000_000);
    const originalPeriod = await period();
    const original = await regularRun(originalPeriod.id);
    const approvedOriginal = await approveRun(original, [settlement('monthly-a')]);
    const adjustmentPeriod = await period('2026-09-01', '2026-10-01', '2026-10-05');
    const adjustment = await createPayrollRun(context(), {
      periodId: adjustmentPeriod.id,
      kind: 'adjustment',
      originalRunId: approvedOriginal.id,
      reason: 'Created an adjustment against the approved source run',
    });
    sqlite().exec(`
      UPDATE users SET is_active = 0 WHERE id = 'monthly-a';
      UPDATE employment_contracts
      SET pay_basis = 'hourly', pay_amount = 999999, version = 2,
          updated_at = '2026-09-02T00:00:00.000Z'
      WHERE id = 'contract-monthly-a';
    `);
    const preparation = await getPayrollRunPreparation(getDatabase(), 'tenant', adjustment.id);
    expect(preparation).toMatchObject({
      kind: 'adjustment',
      ready: true,
      employees: [
        expect.objectContaining({ userId: 'monthly-a', userActive: false, payBasis: 'monthly' }),
      ],
    });
    const unsafe = await recalculatePayrollRun(context(), {
      runId: adjustment.id,
      expectedVersion: adjustment.version,
      authorityToken: await authorityToken(adjustment.id),
      policyAcknowledged: true,
      employees: [settlement('monthly-a')],
      reason: 'Attempt an unsafe full salary adjustment',
    });
    expect(getDatabase().select().from(payrollRunRevisions).all().at(-1)).toMatchObject({
      status: 'blocked',
      blockers: expect.arrayContaining([
        'adjustment_manual_concept_required',
        'adjustment_requires_zero_automatic_base',
      ]),
    });
    const safe = await recalculatePayrollRun(context(), {
      runId: adjustment.id,
      expectedVersion: unsafe.version,
      authorityToken: await authorityToken(adjustment.id),
      policyAcknowledged: true,
      employees: [
        settlement('monthly-a', {
          payrollDays: 0,
          contributionBaseAmount: 0,
          manualConcepts: [
            {
              category: 'earning',
              code: 'approved_bonus_correction',
              label: 'Approved bonus correction',
              amount: 100_000,
              reason: 'Correct omitted approved variable compensation',
            },
          ],
        }),
      ],
      reason: 'Calculate manual-only approved adjustment evidence',
    });
    expect(safe).toMatchObject({ currentRevision: 2, version: 3 });
    const latestRevision = getDatabase().select().from(payrollRunRevisions).all().at(-1)!;
    expect(latestRevision).toMatchObject({
      status: 'complete',
      grossAmount: 100_000,
      netAmount: 100_000,
    });
    const latestResult = getDatabase()
      .select()
      .from(payrollEmployeeResults)
      .all()
      .find(row => row.revisionId === latestRevision.id)!;
    expect(latestResult.sourceSnapshot.adjustmentSource).toEqual({
      runId: approvedOriginal.id,
      revision: 1,
      employeeResultId: expect.any(String),
    });
    expect(
      getDatabase()
        .select()
        .from(payrollConceptLines)
        .all()
        .filter(row => row.employeeResultId === latestResult.id)
        .map(row => row.code)
    ).toEqual(['approved_bonus_correction']);
    const reviewed = await reviewPayrollRun(context(), {
      runId: adjustment.id,
      expectedVersion: safe.version,
      expectedRevision: 2,
      reason: 'Reviewed exact adjustment revision',
    });
    await expect(
      approvePayrollRun(context(), {
        runId: adjustment.id,
        expectedVersion: reviewed.version - 1,
        expectedRevision: 2,
        reason: 'Reject stale adjustment approval attempt',
      })
    ).rejects.toMatchObject({ reason: 'version' });
  });

  it('rejects duplicate regular runs, foreign rows, and non-administrator actors', async () => {
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    await expect(regularRun(payrollPeriod.id)).rejects.toMatchObject({
      reason: 'regular_run_exists',
    });
    await expect(
      recalculatePayrollRun(
        context({
          tenantId: 'foreign',
          user: {
            id: 'foreign-admin',
            role: 'admin',
            email: 'foreign@example.test',
            tenantId: 'foreign',
          },
        }),
        {
          runId: run.id,
          expectedVersion: run.version,
          authorityToken: await authorityToken(run.id),
          policyAcknowledged: true,
          employees: [settlement('monthly-a')],
          reason: 'Attempt to calculate a foreign payroll run',
        }
      )
    ).rejects.toMatchObject({ reason: 'not_found' });
    await expect(
      createPayrollRun(context({ user: { ...context().user, id: 'manager', role: 'manager' } }), {
        periodId: payrollPeriod.id,
        kind: 'adjustment',
        originalRunId: run.id,
        reason: 'Manager must not mutate private payroll',
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'AUTH_IDENTITY_CHANGED' } });
  });

  it('bloquea la corrida de siete turnos nocturnos hasta resolver recargos y coincide con asistencia', async () => {
    seedWorker('hourly-ot', 'hourly', 10_000);
    const shiftPairs = [
      ['ot-1', '2026-08-03T23:00:00.000Z', '2026-08-04T09:00:00.000Z'],
      ['ot-2', '2026-08-04T23:00:00.000Z', '2026-08-05T09:00:00.000Z'],
      ['ot-3', '2026-08-05T23:00:00.000Z', '2026-08-06T09:00:00.000Z'],
      ['ot-4', '2026-08-06T23:00:00.000Z', '2026-08-07T09:00:00.000Z'],
      ['ot-5', '2026-08-07T23:00:00.000Z', '2026-08-08T09:00:00.000Z'],
      ['ot-6', '2026-08-08T23:00:00.000Z', '2026-08-09T09:00:00.000Z'],
      ['ot-7', '2026-08-09T23:00:00.000Z', '2026-08-10T09:00:00.000Z'],
    ] as const;
    for (const [id, start, end] of shiftPairs) {
      sqlite()
        .prepare(
          `INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
           VALUES (?,?,?,?,?,?)`
        )
        .run(id, 'tenant', 'hourly-ot', 'site', start, end);
    }

    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const preparation = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    const attendanceReport = await listEmployeeAttendance(getDatabase(), 'tenant', 'admin', {
      userId: 'hourly-ot',
      fromDate: '2026-08-01',
      toDate: '2026-08-31',
      page: 1,
      perPage: 50,
    });
    const reportRegular = attendanceReport.rows.reduce(
      (sum, item) => sum + (item.overtime?.regularSeconds ?? 0),
      0
    );
    const reportOvertime = attendanceReport.rows.reduce(
      (sum, item) => sum + (item.overtime?.overtimeSeconds ?? 0),
      0
    );

    const preparedEmployee = preparation.employees.find(e => e.userId === 'hourly-ot')!;
    expect(preparedEmployee).toMatchObject({
      derivedWorkedSeconds: 70 * 3_600,
      attendanceBlockers: [],
      requiresOvertimeReview: true,
      attendanceReviewReasons: [],
      attendanceClassification: {
        regularSeconds: reportRegular,
        overtimeSeconds: reportOvertime,
        dayOvertimeSeconds: 2 * 3_600,
        nightOvertimeSeconds: 22 * 3_600,
        ordinaryNightSeconds: 41 * 3_600,
        sundaySeconds: 10 * 3_600,
        holidaySeconds: 10 * 3_600,
        overtimePolicyIds: ['CO-2026-42H'],
      },
    });

    // Sin revision de recargos debe quedar bloqueada y no avanzar a reviewed ni approved.
    const blocked = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: preparation.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-ot', {
          payrollDays: null,
          ordinaryWorkedSeconds: 70 * 3_600,
          contributionBaseAmount: 700_000,
        }),
      ],
      reason: 'Intento sin revision de horas extra y nocturnas',
    });
    expect(getDatabase().select().from(payrollRunRevisions).all().at(-1)).toMatchObject({
      status: 'blocked',
      blockers: ['overtime_review_required'],
    });
    await expect(
      reviewPayrollRun(context(), {
        runId: run.id,
        expectedVersion: blocked.version,
        expectedRevision: blocked.currentRevision,
        reason: 'Intento de revisar corrida bloqueada por recargos',
      })
    ).rejects.toMatchObject({ reason: 'blocked' });

    // manual_concept_added con solo deduccion sigue bloqueado y no sella actor.
    const deductionOnly = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: blocked.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [
        settlement('hourly-ot', {
          payrollDays: null,
          ordinaryWorkedSeconds: 70 * 3_600,
          contributionBaseAmount: 700_000,
          overtimeReview: { status: 'manual_concept_added' },
          manualConcepts: [
            {
              category: 'deduction',
              code: 'descuento_uniforme',
              label: 'Descuento uniforme',
              amount: 20_000,
              reason: 'Descuento autorizado que no cubre recargos',
            },
          ],
        }),
      ],
      reason: 'Intento con solo deduccion para recargos',
    });
    const deductionRev = getDatabase().select().from(payrollRunRevisions).all().at(-1)!;
    expect(deductionRev).toMatchObject({
      status: 'blocked',
      blockers: ['overtime_review_required'],
    });
    const deductionResult = getDatabase()
      .select()
      .from(payrollEmployeeResults)
      .all()
      .find(row => row.revisionId === deductionRev.id)!;
    expect(deductionResult.sourceSnapshot.settlementReview.overtimeReview).toEqual({
      status: 'review_required',
    });

    // Con devengo manual de $170,000 + manual_concept_added completa y aprueba con $870,000.
    const resolved = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: deductionOnly.version,
      authorityToken: await authorityToken(run.id),
      policyAcknowledged: true,
      employees: [
        settlement('hourly-ot', {
          payrollDays: null,
          ordinaryWorkedSeconds: 70 * 3_600,
          contributionBaseAmount: 870_000,
          overtimeReview: { status: 'manual_concept_added' },
          manualConcepts: [
            {
              category: 'earning',
              code: 'recargos_extras',
              label: 'Recargos horas extra',
              amount: 170_000,
              reason: '22h extra nocturna y 2h extra diurna revisadas',
            },
          ],
        }),
      ],
      reason: 'Recalcular corrida con recargos manuales revisados',
    });
    const completeRev = getDatabase().select().from(payrollRunRevisions).all().at(-1)!;
    expect(completeRev).toMatchObject({ status: 'complete', grossAmount: 870_000 });
    const completeResult = getDatabase()
      .select()
      .from(payrollEmployeeResults)
      .all()
      .find(row => row.revisionId === completeRev.id)!;
    expect(completeResult.sourceSnapshot.settlementReview.overtimeReview).toMatchObject({
      status: 'manual_concept_added',
      reviewedByUserId: 'admin',
      reviewedAt: expect.any(String),
    });

    const reviewed = await reviewPayrollRun(context(), {
      runId: run.id,
      expectedVersion: resolved.version,
      expectedRevision: resolved.currentRevision,
      reason: 'Revision aprobable tras registrar recargos manuales',
    });
    const approved = await approvePayrollRun(context(), {
      runId: run.id,
      expectedVersion: reviewed.version,
      expectedRevision: reviewed.currentRevision,
      reason: 'Aprobacion de corrida con recargos revisados',
    });
    expect(approved.status).toBe('approved');
  });

  it('guarda responsable y motivo privado en not_applicable sin filtrarlo a audit_logs ni sync_outbox', async () => {
    seedWorker('hourly-na', 'hourly', 10_000);
    // 5 turnos nocturnos 20:00-04:00 (40h ordinarias nocturnas, 0h extra)
    for (const day of [3, 4, 5, 6, 7]) {
      sqlite()
        .prepare(
          `INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
           VALUES (?,?,?,?,?,?)`
        )
        .run(
          `na-${day}`,
          'tenant',
          'hourly-na',
          'site',
          `2026-08-0${day + 1}T01:00:00.000Z`,
          `2026-08-0${day + 1}T09:00:00.000Z`
        );
    }
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(prep.employees[0]).toMatchObject({
      requiresOvertimeReview: true,
      attendanceClassification: {
        overtimeSeconds: 0,
        ordinaryNightSeconds: 40 * 3_600,
      },
    });

    const privateReason = 'Exención por cargo de dirección y confianza revisada en nómina';
    await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-na', {
          payrollDays: null,
          ordinaryWorkedSeconds: 40 * 3_600,
          contributionBaseAmount: 400_000,
          overtimeReview: { status: 'not_applicable', reason: privateReason },
        }),
      ],
      reason: 'Liquidacion con motivo privado de no aplica recargos',
    });

    const result = getDatabase().select().from(payrollEmployeeResults).get()!;
    expect(result.status).toBe('complete');
    expect(result.sourceSnapshot.settlementReview.overtimeReview).toEqual({
      status: 'not_applicable',
      reason: privateReason,
      reviewedByUserId: 'admin',
      reviewedAt: expect.any(String),
    });

    const auditDump = JSON.stringify(getDatabase().select().from(auditLogs).all());
    const outboxDump = JSON.stringify(getDatabase().select().from(syncOutbox).all());
    expect(auditDump).not.toContain(privateReason);
    expect(outboxDump).not.toContain(privateReason);
  });

  it('clasifica el cruce de semana laboral al iniciar en sabado e invalida el token si corrigen la semana previa', async () => {
    seedWorker('hourly-ctx', 'hourly', 10_000);
    for (const day of [27, 28, 29, 30, 31]) {
      sqlite()
        .prepare(
          `INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
           VALUES (?,?,?,?,?,?)`
        )
        .run(
          `jul-${day}`,
          'tenant',
          'hourly-ctx',
          'site',
          `2026-07-${day}T13:00:00.000Z`,
          `2026-07-${day}T21:00:00.000Z`
        );
    }
    sqlite()
      .prepare(
        `INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
         VALUES (?,?,?,?,?,?)`
      )
      .run(
        'aug-01',
        'tenant',
        'hourly-ctx',
        'site',
        '2026-08-01T13:00:00.000Z',
        '2026-08-01T21:00:00.000Z'
      );

    const payrollPeriod = await period('2026-08-01', '2026-09-01', '2026-09-05');
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(prep.employees[0]).toMatchObject({
      derivedWorkedSeconds: 8 * 3_600,
      requiresOvertimeReview: true,
      attendanceClassification: {
        regularSeconds: 2 * 3_600,
        overtimeSeconds: 6 * 3_600,
        dayOvertimeSeconds: 6 * 3_600,
        contextAttendanceIds: ['jul-27', 'jul-28', 'jul-29', 'jul-30', 'jul-31'],
        overtimePolicyIds: ['CO-2026-42H'],
      },
    });

    // Corregir un turno de la semana previa debe invalidar authorityToken.
    sqlite().exec(`
      INSERT INTO employee_shift_corrections(
        id,tenant_id,employee_shift_id,version,clocked_in_at,clocked_out_at,breaks_json,
        reason,created_by_user_id
      ) VALUES (
        'corr-jul-31','tenant','jul-31',1,
        '2026-07-31T13:00:00.000Z','2026-07-31T20:00:00.000Z','[]',
        'Ajuste de salida del turno previo al periodo','admin'
      );
    `);
    await expect(
      recalculatePayrollRun(context(), {
        runId: run.id,
        expectedVersion: run.version,
        authorityToken: prep.authorityToken,
        policyAcknowledged: true,
        employees: [
          settlement('hourly-ctx', {
            payrollDays: null,
            ordinaryWorkedSeconds: 8 * 3_600,
            contributionBaseAmount: 80_000,
            overtimeReview: {
              status: 'not_applicable',
              reason: 'Revision de turno de sabado sin recargo aplicable',
            },
          }),
        ],
        reason: 'Intento con token obsoleto tras corregir semana previa',
      })
    ).rejects.toMatchObject({ reason: 'authority_changed' });

    const refreshed = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: refreshed.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-ctx', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
          overtimeReview: {
            status: 'not_applicable',
            reason: 'Revision de turno de sabado con recargo descartado',
          },
        }),
      ],
      reason: 'Recalculo con contexto de semana laboral actualizado',
    });
    const saved = getDatabase().select().from(payrollEmployeeResults).get()!;
    expect(saved.sourceSnapshot.attendanceClassification).toMatchObject({
      regularSeconds: 3 * 3_600,
      overtimeSeconds: 5 * 3_600,
      contextAttendanceIds: ['jul-27', 'jul-28', 'jul-29', 'jul-30', 'jul-31'],
      contextAttendanceCorrectionVersions: { 'jul-31': 1 },
      overtimePolicyIds: ['CO-2026-42H'],
    });
  });

  it('mantiene el bloqueo por turno abierto previo y valida descansos y cruces en contexto previo', async () => {
    seedWorker('hourly-open', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('open-prev','tenant','hourly-open','site','2026-07-31T20:00:00.000Z',NULL);
    `);
    const p1 = await period('2026-08-01', '2026-09-01', '2026-09-05');
    const r1 = await regularRun(p1.id);
    const prep1 = await getPayrollRunPreparation(getDatabase(), 'tenant', r1.id);
    expect(prep1.employees[0]).toMatchObject({
      attendanceBlockers: ['attendance_evidence_incomplete'],
      attendanceClassification: null,
    });

    // Cerrar el turno que cruza el inicio del periodo y registrar descansos superpuestos en la porcion previa.
    sqlite().exec(`
      UPDATE employee_shifts SET clocked_out_at = '2026-08-01T08:00:00.000Z' WHERE id = 'open-prev';
      INSERT INTO employee_shift_breaks(
        id,tenant_id,employee_shift_id,user_id,started_at,ended_at,started_by_user_id,ended_by_user_id
      ) VALUES
        ('overlap-break-1','tenant','open-prev','hourly-open',
         '2026-07-31T21:00:00.000Z','2026-07-31T23:00:00.000Z','hourly-open','hourly-open'),
        ('overlap-break-2','tenant','open-prev','hourly-open',
         '2026-07-31T22:00:00.000Z','2026-07-31T23:30:00.000Z','hourly-open','hourly-open');
    `);
    const prep2 = await getPayrollRunPreparation(getDatabase(), 'tenant', r1.id);
    expect(prep2.employees[0]).toMatchObject({
      attendanceBlockers: ['attendance_evidence_incomplete'],
      attendanceClassification: null,
    });

    // Limpiar el descanso superpuesto y superponer un turno solo de contexto contra el turno que cruza.
    sqlite().exec(`
      DELETE FROM employee_shift_breaks WHERE id = 'overlap-break-2';
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('ctx-overlap','tenant','hourly-open','site','2026-07-31T18:00:00.000Z','2026-07-31T22:00:00.000Z');
    `);
    const prep3 = await getPayrollRunPreparation(getDatabase(), 'tenant', r1.id);
    expect(prep3.employees[0]).toMatchObject({
      attendanceBlockers: ['attendance_evidence_overlaps'],
      attendanceClassification: null,
    });
  });

  it('mantiene el flujo actual en turno dominical diurno sin extras ni nocturnas y muestra sundaySeconds', async () => {
    seedWorker('hourly-sun', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('sun-day','tenant','hourly-sun','site','2026-08-09T13:00:00.000Z','2026-08-09T21:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(prep.employees[0]).toMatchObject({
      requiresOvertimeReview: false,
      attendanceClassification: {
        regularSeconds: 8 * 3_600,
        overtimeSeconds: 0,
        ordinaryNightSeconds: 0,
        sundaySeconds: 8 * 3_600,
      },
    });
    const calculated = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-sun', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
        }),
      ],
      reason: 'Liquidacion dominical diurna sin recargos nocturnos ni extras',
    });
    expect(calculated.currentRevision).toBe(1);
    expect(getDatabase().select().from(payrollRunRevisions).get()).toMatchObject({
      status: 'complete',
      blockers: [],
    });
  });

  it('informa las horas en festivo por hora y mensual, sin bloquear, y las congela en la revision', async () => {
    seedWorker('hourly-fest', 'hourly', 10_000);
    seedWorker('monthly-fest', 'monthly', 2_000_000);
    // Viernes 7 de agosto, festivo, de 08:00 a 16:00.
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES
        ('fest-h','tenant','hourly-fest','site','2026-08-07T13:00:00.000Z','2026-08-07T21:00:00.000Z'),
        ('fest-m','tenant','monthly-fest','site','2026-08-07T13:00:00.000Z','2026-08-07T21:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    for (const userId of ['hourly-fest', 'monthly-fest']) {
      expect(prep.employees.find(employee => employee.userId === userId)).toMatchObject({
        requiresOvertimeReview: false,
        attendanceClassification: {
          regularSeconds: 8 * 3_600,
          overtimeSeconds: 0,
          ordinaryNightSeconds: 0,
          sundaySeconds: 0,
          holidaySeconds: 8 * 3_600,
        },
      });
    }
    await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-fest', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
        }),
        settlement('monthly-fest'),
      ],
      reason: 'Liquidacion con turnos diurnos en festivo',
    });
    expect(getDatabase().select().from(payrollRunRevisions).get()).toMatchObject({
      status: 'complete',
      blockers: [],
    });
    const frozen = getDatabase().select().from(payrollEmployeeResults).all();
    expect(frozen.map(row => row.sourceSnapshot.attendanceClassification?.holidaySeconds)).toEqual([
      8 * 3_600,
      8 * 3_600,
    ]);
  });

  it('evalua empleados mensuales con asistencia nocturna o abierta sin bloquear toda la corrida por asistencia', async () => {
    seedWorker('monthly-night', 'monthly', 2_000_000);
    seedWorker('monthly-open', 'monthly', 2_000_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES
        ('mn-1','tenant','monthly-night','site','2026-08-04T01:00:00.000Z','2026-08-04T09:00:00.000Z'),
        ('mo-1','tenant','monthly-open','site','2026-08-04T13:00:00.000Z',NULL);
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    const nightEmp = prep.employees.find(e => e.userId === 'monthly-night')!;
    const openEmp = prep.employees.find(e => e.userId === 'monthly-open')!;

    expect(nightEmp).toMatchObject({
      derivedWorkedSeconds: null,
      attendanceBlockers: [],
      requiresOvertimeReview: true,
      attendanceReviewReasons: [],
      attendanceClassification: { ordinaryNightSeconds: 8 * 3_600 },
    });
    expect(openEmp).toMatchObject({
      derivedWorkedSeconds: null,
      attendanceBlockers: [],
      requiresOvertimeReview: true,
      attendanceClassification: null,
      attendanceReviewReasons: ['attendance_evidence_incomplete'],
    });

    // Ambos pueden resolverse sin bloqueo duro de asistencia.
    await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('monthly-night', {
          overtimeReview: {
            status: 'not_applicable',
            reason: 'Turno nocturno mensual compensado por acuerdo revisado',
          },
        }),
        settlement('monthly-open', {
          overtimeReview: {
            status: 'not_applicable',
            reason: 'Registro abierto revisado sin recargo aplicable en mensual',
          },
        }),
      ],
      reason: 'Liquidacion mensual tras revisar asistencia nocturna y abierta',
    });
    const rev = getDatabase().select().from(payrollRunRevisions).get()!;
    expect(rev.status).toBe('complete');
    const openResult = getDatabase()
      .select()
      .from(payrollEmployeeResults)
      .all()
      .find(row => row.userId === 'monthly-open')!;
    expect(openResult.sourceSnapshot.attendanceClassification).toBeNull();
    expect(openResult.sourceSnapshot.attendanceReviewReasons).toEqual([
      'attendance_evidence_incomplete',
    ]);
  });

  it('impide avanzar a reviewed un borrador legado sin attendanceClassification cuando hay recargos pendientes', async () => {
    seedWorker('hourly-legacy', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('leg-1','tenant','hourly-legacy','site','2026-08-04T01:00:00.000Z','2026-08-04T09:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    // Calcular una revision valida primero para copiar policySnapshot y perfil exacto.
    const calc = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-legacy', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
          overtimeReview: {
            status: 'not_applicable',
            reason: 'Revision base para capturar politica vigente',
          },
        }),
      ],
      reason: 'Revision inicial para clonar borrador legado',
    });
    const existingRev = getDatabase().select().from(payrollRunRevisions).get()!;
    const existingRes = getDatabase().select().from(payrollEmployeeResults).get()!;
    const legacySnapshot = { ...existingRes.sourceSnapshot };
    delete legacySnapshot.attendanceClassification;

    // Insertar revision 2 simulando borrador pre-actualizacion sin attendanceClassification.
    sqlite()
      .prepare(
        `INSERT INTO payroll_run_revisions(
          id,tenant_id,run_id,revision,status,policy_version,policy_snapshot_json,
          source_cutoff,currency_code,gross_amount,deduction_amount,net_amount,
          employer_contribution_amount,blockers_json,generated_by_user_id,created_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`
      )
      .run(
        'rev-legacy-2',
        'tenant',
        run.id,
        2,
        'complete',
        existingRev.policyVersion,
        JSON.stringify(existingRev.policySnapshot),
        existingRev.sourceCutoff,
        'COP',
        existingRev.grossAmount,
        existingRev.deductionAmount,
        existingRev.netAmount,
        existingRev.employerContributionAmount,
        '[]',
        'admin',
        existingRev.createdAt
      );
    sqlite()
      .prepare(
        `INSERT INTO payroll_employee_results(
          id,tenant_id,revision_id,user_id,payroll_profile_id,employment_contract_id,
          source_snapshot_json,status,currency_code,gross_amount,deduction_amount,
          net_amount,employer_contribution_amount,blockers_json,created_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`
      )
      .run(
        'res-legacy-2',
        'tenant',
        'rev-legacy-2',
        'hourly-legacy',
        existingRes.payrollProfileId,
        existingRes.employmentContractId,
        JSON.stringify(legacySnapshot),
        'complete',
        'COP',
        existingRes.grossAmount,
        existingRes.deductionAmount,
        existingRes.netAmount,
        existingRes.employerContributionAmount,
        '[]',
        existingRes.createdAt
      );
    sqlite()
      .prepare(`UPDATE payroll_runs SET current_revision = 2, version = ? WHERE id = ?`)
      .run(calc.version + 1, run.id);

    await expect(
      reviewPayrollRun(context(), {
        runId: run.id,
        expectedVersion: calc.version + 1,
        expectedRevision: 2,
        reason: 'Intento de revisar borrador legado con turno nocturno sin revisar',
      })
    ).rejects.toMatchObject({ reason: 'authority_changed' });
  });

  it('impide avanzar a reviewed un borrador legado cuando se agrega un empleado nuevo elegible', async () => {
    seedWorker('hourly-legacy-clean', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('leg-clean-1','tenant','hourly-legacy-clean','site','2026-08-04T13:00:00.000Z','2026-08-04T21:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    const calc = await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('hourly-legacy-clean', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
        }),
      ],
      reason: 'Revision base limpia para clonar borrador legado',
    });
    const existingRev = getDatabase().select().from(payrollRunRevisions).get()!;
    const existingRes = getDatabase().select().from(payrollEmployeeResults).get()!;
    const legacySnapshot = { ...existingRes.sourceSnapshot };
    delete legacySnapshot.attendanceClassification;

    sqlite()
      .prepare(
        `INSERT INTO payroll_run_revisions(
          id,tenant_id,run_id,revision,status,policy_version,policy_snapshot_json,
          source_cutoff,currency_code,gross_amount,deduction_amount,net_amount,
          employer_contribution_amount,blockers_json,generated_by_user_id,created_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`
      )
      .run(
        'rev-legacy-added',
        'tenant',
        run.id,
        2,
        'complete',
        existingRev.policyVersion,
        JSON.stringify(existingRev.policySnapshot),
        existingRev.sourceCutoff,
        'COP',
        existingRev.grossAmount,
        existingRev.deductionAmount,
        existingRev.netAmount,
        existingRev.employerContributionAmount,
        '[]',
        'admin',
        existingRev.createdAt
      );
    sqlite()
      .prepare(
        `INSERT INTO payroll_employee_results(
          id,tenant_id,revision_id,user_id,payroll_profile_id,employment_contract_id,
          source_snapshot_json,status,currency_code,gross_amount,deduction_amount,
          net_amount,employer_contribution_amount,blockers_json,created_at
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`
      )
      .run(
        'res-legacy-added',
        'tenant',
        'rev-legacy-added',
        'hourly-legacy-clean',
        existingRes.payrollProfileId,
        existingRes.employmentContractId,
        JSON.stringify(legacySnapshot),
        'complete',
        'COP',
        existingRes.grossAmount,
        existingRes.deductionAmount,
        existingRes.netAmount,
        existingRes.employerContributionAmount,
        '[]',
        existingRes.createdAt
      );
    sqlite()
      .prepare(`UPDATE payroll_runs SET current_revision = 2, version = ? WHERE id = ?`)
      .run(calc.version + 1, run.id);

    // Agregar segundo empleado valido con turno nocturno despues del borrador legado.
    seedWorker('hourly-added-night', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('added-night-1','tenant','hourly-added-night','site','2026-08-04T01:00:00.000Z','2026-08-04T09:00:00.000Z');
    `);

    await expect(
      reviewPayrollRun(context(), {
        runId: run.id,
        expectedVersion: calc.version + 1,
        expectedRevision: 2,
        reason: 'Intento de revisar borrador legado omitiendo empleado recien agregado',
      })
    ).rejects.toMatchObject({ reason: 'authority_changed' });
  });

  it('invalida authorityToken al corregir un turno de contexto superpuesto en empleado mensual no clasificable', async () => {
    seedWorker('monthly-ctx-overlap', 'monthly', 2_000_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES
        ('m-jul-27a','tenant','monthly-ctx-overlap','site','2026-07-27T13:00:00.000Z','2026-07-27T21:00:00.000Z'),
        ('m-jul-27b','tenant','monthly-ctx-overlap','site','2026-07-27T17:00:00.000Z','2026-07-28T01:00:00.000Z'),
        ('m-aug-01','tenant','monthly-ctx-overlap','site','2026-08-01T13:00:00.000Z','2026-08-01T21:00:00.000Z');
    `);
    const payrollPeriod = await period('2026-08-01', '2026-09-01', '2026-09-05');
    const run = await regularRun(payrollPeriod.id);
    const prepBefore = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(prepBefore.employees[0]).toMatchObject({
      attendanceClassification: null,
      requiresOvertimeReview: true,
      attendanceReviewReasons: ['attendance_evidence_overlaps'],
    });

    // Corregir el turno de contexto manteniendo superposicion: sigue sin clasificar, pero cambia la evidencia de contexto.
    sqlite().exec(`
      INSERT INTO employee_shift_corrections(
        id,tenant_id,employee_shift_id,version,clocked_in_at,clocked_out_at,breaks_json,
        reason,created_by_user_id
      ) VALUES (
        'corr-m-jul-27b','tenant','m-jul-27b',1,
        '2026-07-27T18:00:00.000Z','2026-07-28T01:00:00.000Z','[]',
        'Ajuste parcial sobre turno previo superpuesto','admin'
      );
    `);

    const prepAfter = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    expect(prepAfter.authorityToken).not.toBe(prepBefore.authorityToken);
    await expect(
      recalculatePayrollRun(context(), {
        runId: run.id,
        expectedVersion: run.version,
        authorityToken: prepBefore.authorityToken,
        policyAcknowledged: true,
        employees: [
          settlement('monthly-ctx-overlap', {
            overtimeReview: {
              status: 'not_applicable',
              reason: 'Revision manual mensual sobre contexto previo modificado',
            },
          }),
        ],
        reason: 'Intento con token obsoleto tras corregir contexto superpuesto',
      })
    ).rejects.toMatchObject({ reason: 'authority_changed' });
  });

  it('bloquea toda la corrida multiempleado cuando uno tiene recargos sin revisar', async () => {
    seedWorker('monthly-clean', 'monthly', 2_000_000);
    seedWorker('hourly-unreviewed', 'hourly', 10_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES ('multi-night','tenant','hourly-unreviewed','site','2026-08-04T01:00:00.000Z','2026-08-04T09:00:00.000Z');
    `);
    const payrollPeriod = await period();
    const run = await regularRun(payrollPeriod.id);
    const prep = await getPayrollRunPreparation(getDatabase(), 'tenant', run.id);
    await recalculatePayrollRun(context(), {
      runId: run.id,
      expectedVersion: run.version,
      authorityToken: prep.authorityToken,
      policyAcknowledged: true,
      employees: [
        settlement('monthly-clean'),
        settlement('hourly-unreviewed', {
          payrollDays: null,
          ordinaryWorkedSeconds: 8 * 3_600,
          contributionBaseAmount: 80_000,
        }),
      ],
      reason: 'Corrida multiempleado con un empleado pendiente de recargos',
    });
    const rev = getDatabase().select().from(payrollRunRevisions).get()!;
    expect(rev).toMatchObject({
      status: 'blocked',
      blockers: ['overtime_review_required', 'run_contains_blocked_employee'],
    });
  });

  it('descarta fuentes truncadas y mantiene authorityToken determinista cuando un mensual excede el limite de evidencia', async () => {
    seedWorker('monthly-cap', 'monthly', 2_000_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES
        ('m-cap-1','tenant','monthly-cap','site','2026-08-03T13:00:00.000Z','2026-08-03T21:00:00.000Z'),
        ('m-cap-2','tenant','monthly-cap','site','2026-08-04T13:00:00.000Z','2026-08-04T21:00:00.000Z'),
        ('m-cap-3','tenant','monthly-cap','site','2026-08-05T13:00:00.000Z','2026-08-05T21:00:00.000Z');
    `);
    const payrollPeriod = await period();
    await regularRun(payrollPeriod.id);
    const runRow = getDatabase().select().from(payrollRuns).get()!;

    const periodWindow = { fromDate: '2026-08-01', untilDate: '2026-09-01', currencyCode: 'COP' };
    const first = prepareRegularPayrollRunAuthority(
      getDatabase(),
      'tenant',
      runRow,
      periodWindow,
      'America/Bogota',
      1,
      { maxEvidenceRows: 2 }
    );
    const second = prepareRegularPayrollRunAuthority(
      getDatabase(),
      'tenant',
      runRow,
      periodWindow,
      'America/Bogota',
      1,
      { maxEvidenceRows: 2 }
    );

    const empAuthority = first.employeesByUser.get('monthly-cap')!;
    expect(empAuthority.attendance).toMatchObject({
      sources: [],
      attendanceIds: [],
      correctionVersions: {},
      contextAttendanceIds: [],
      contextAttendanceCorrectionVersions: {},
      reconciliationIds: [],
      blockers: [],
      classification: null,
      requiresOvertimeReview: true,
      attendanceReviewReasons: ['attendance_evidence_limit_exceeded'],
    });
    expect(first.preparation.authorityToken).toBe(second.preparation.authorityToken);
  });

  it('no filtra bloqueos espurios en attendanceReviewReasons cuando se truncan correcciones de un mensual', async () => {
    seedWorker('monthly-cap-corr', 'monthly', 2_000_000);
    sqlite().exec(`
      INSERT INTO employee_shifts(id,tenant_id,user_id,site_id,clocked_in_at,clocked_out_at)
      VALUES
        ('m-cc-1','tenant','monthly-cap-corr','site','2026-08-03T13:00:00.000Z','2026-08-03T21:00:00.000Z'),
        ('m-cc-2','tenant','monthly-cap-corr','site','2026-08-03T15:00:00.000Z','2026-08-03T23:00:00.000Z');
      INSERT INTO employee_shift_corrections(
        id,tenant_id,employee_shift_id,version,clocked_in_at,clocked_out_at,breaks_json,
        reason,created_by_user_id
      ) VALUES
        ('corr-cc-1a','tenant','m-cc-1',1,'2026-08-03T13:00:00.000Z','2026-08-03T21:00:00.000Z','[]','Ajuste inicial verificado','admin'),
        ('corr-cc-1b','tenant','m-cc-1',2,'2026-08-03T13:00:00.000Z','2026-08-03T21:30:00.000Z','[]','Segundo ajuste verificado','admin'),
        ('corr-cc-2a','tenant','m-cc-2',1,'2026-08-04T13:00:00.000Z','2026-08-04T21:00:00.000Z','[]','Correccion que separa el solapamiento','admin');
    `);
    const payrollPeriod = await period();
    await regularRun(payrollPeriod.id);
    const runRow = getDatabase().select().from(payrollRuns).get()!;

    const authority = prepareRegularPayrollRunAuthority(
      getDatabase(),
      'tenant',
      runRow,
      { fromDate: '2026-08-01', untilDate: '2026-09-01', currencyCode: 'COP' },
      'America/Bogota',
      1,
      { maxEvidenceRows: 2 }
    );

    const empAuthority = authority.employeesByUser.get('monthly-cap-corr')!;
    expect(empAuthority.attendance.attendanceReviewReasons).toEqual([
      'attendance_evidence_limit_exceeded',
    ]);
  });
});
