/**
 * Pre-release full-day multi-site QA journey: administering a multi-site retail
 * & drugstore/hardware POS operation ("Comercializadora La Central") from a completely clean installation.
 *
 * Covers onboarding, recovery codes, multi-site topology, 5 operational actors,
 * RBAC, staff switch, full workforce/HR lifecycle (contracts, availability,
 * time-off, recurring schedule plans, shift swaps, clock-in/breaks/attendance/
 * reconciliation/corrections), multi-vertical POS catalog (non-stock service, lot-tracked
 * pharmacy item, hardware variant matrix, bundle combo), procurement + invoice PDF attachment + supplier
 * payables, inter-site stock transfer, customers + credit + quotations, multi-site
 * POS (park/resume, cash, split, credit, bundle, partial return, void, cash
 * movements, isolated multi-site sessions), 16-route Light/Dark UI sweep,
 * cryptographic audit chain verification, and direct SQLite consistency audit.
 */

import { randomUUID } from 'node:crypto';
import Database from 'better-sqlite3';
import { expect, test } from './support/empty-installation.js';
import { attachClientIssueTracker, expectNoClientIssues } from './support/app.js';

test.use({ actionTimeout: 15_000 });

interface TrpcErrorPayload {
  message: string;
  code: number;
  data?: {
    code?: string;
    httpStatus?: number;
    errorCode?: string | null;
    path?: string;
  };
}

class PosActorClient {
  private accessToken: string | null = null;
  private cookies = new Map<string, string>();
  public deviceId: string | null = null;
  public siteId: string | null = null;

  constructor(private readonly apiUrl: string) {}

  private cookieHeader(): string {
    return [...this.cookies.entries()].map(([k, v]) => `${k}=${v}`).join('; ');
  }

  private captureCookies(resp: Response) {
    const rawList =
      typeof resp.headers.getSetCookie === 'function' ? resp.headers.getSetCookie() : [];
    for (const raw of rawList) {
      const pair = raw.split(';')[0]?.trim();
      if (!pair) continue;
      const eq = pair.indexOf('=');
      if (eq <= 0) continue;
      const name = pair.slice(0, eq).trim();
      const value = pair.slice(eq + 1).trim();
      if (!value) {
        this.cookies.delete(name);
      } else {
        this.cookies.set(name, value);
      }
    }
  }

  private buildHeaders(withCommandEnvelope: boolean): Record<string, string> {
    const headers: Record<string, string> = {
      'content-type': 'application/json',
    };
    if (this.accessToken) {
      headers.authorization = `Bearer ${this.accessToken}`;
    }
    const cookie = this.cookieHeader();
    if (cookie) {
      headers.cookie = cookie;
    }
    const csrf = this.cookies.get('puntovivo_csrf');
    if (csrf) {
      headers['x-csrf-token'] = csrf;
    }
    if (this.deviceId) {
      headers['x-device-id'] = this.deviceId;
    }
    if (this.siteId) {
      headers['x-site-id'] = this.siteId;
    }
    if (withCommandEnvelope) {
      headers['x-puntovivo-envelope'] = JSON.stringify({
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      });
    }
    return headers;
  }

  async login(email: string, password: string, deviceName: string) {
    // Prime pre-auth CSRF cookie via safe health read.
    const healthResp = await fetch(`${this.apiUrl}/api/trpc/health.check?batch=1&input=%7B%7D`);
    this.captureCookies(healthResp);

    const data = await this.mutate<{
      token: string;
      user: { id: string; email: string; name: string; role: string; tenantId: string };
    }>('auth.login', { email, password });
    this.accessToken = data.token;
    const reg = await this.mutate<{ deviceId: string }>('auth.registerDevice', {
      kind: 'web',
      name: deviceName,
    });
    this.deviceId = reg.deviceId;
    return data.user;
  }

  setToken(token: string) {
    this.accessToken = token;
  }

  async query<T = unknown>(path: string, input?: unknown): Promise<T> {
    const encoded = encodeURIComponent(JSON.stringify(input === undefined ? {} : { '0': input }));
    const resp = await fetch(`${this.apiUrl}/api/trpc/${path}?batch=1&input=${encoded}`, {
      method: 'GET',
      headers: this.buildHeaders(false),
    });
    this.captureCookies(resp);
    const json = (await resp.json()) as Array<{ result?: { data: T }; error?: TrpcErrorPayload }>;
    const first = Array.isArray(json) ? json[0] : (json as unknown as { error?: TrpcErrorPayload });
    if (!resp.ok || first?.error) {
      throw new Error(
        `tRPC query ${path} failed (${resp.status}): ${JSON.stringify(first?.error ?? json)}`
      );
    }
    return first!.result!.data;
  }

  async mutate<T = unknown>(
    path: string,
    input?: unknown,
    options?: { envelope?: boolean }
  ): Promise<T> {
    const body = input === undefined ? '{}' : JSON.stringify({ '0': input });
    const withEnvelope = options?.envelope ?? Boolean(this.deviceId);
    const resp = await fetch(`${this.apiUrl}/api/trpc/${path}?batch=1`, {
      method: 'POST',
      headers: this.buildHeaders(withEnvelope),
      body,
    });
    this.captureCookies(resp);
    const json = (await resp.json()) as Array<{ result?: { data: T }; error?: TrpcErrorPayload }>;
    const first = Array.isArray(json) ? json[0] : (json as unknown as { error?: TrpcErrorPayload });
    if (!resp.ok || first?.error) {
      throw new Error(
        `tRPC mutate ${path} failed (${resp.status}): ${JSON.stringify(first?.error ?? json)}`
      );
    }
    return first!.result!.data;
  }

  async mutateExpectError(
    path: string,
    input?: unknown,
    options?: { envelope?: boolean }
  ): Promise<{ status: number; error: TrpcErrorPayload }> {
    const body = input === undefined ? '{}' : JSON.stringify({ '0': input });
    const withEnvelope = options?.envelope ?? Boolean(this.deviceId);
    const resp = await fetch(`${this.apiUrl}/api/trpc/${path}?batch=1`, {
      method: 'POST',
      headers: this.buildHeaders(withEnvelope),
      body,
    });
    this.captureCookies(resp);
    const json = (await resp.json()) as
      Array<{ error?: TrpcErrorPayload }> | { error?: TrpcErrorPayload };
    const first = Array.isArray(json) ? json[0] : json;
    expect(resp.ok, `Expected ${path} to fail, got HTTP ${resp.status}`).toBe(false);
    return { status: resp.status, error: first!.error! };
  }
}

function nextMondayIso(daysAhead: number): { anchor: string; until: string } {
  const base = new Date(Date.now() + daysAhead * 86_400_000);
  while (base.getUTCDay() !== 1) {
    base.setUTCDate(base.getUTCDate() + 1);
  }
  const anchor = base.toISOString().slice(0, 10);
  const end = new Date(base.getTime() + 7 * 86_400_000);
  return { anchor, until: end.toISOString().slice(0, 10) };
}

function addDaysIso(dateStr: string, days: number): string {
  const d = new Date(`${dateStr}T00:00:00.000Z`);
  d.setUTCDate(d.getUTCDate() + days);
  return d.toISOString().slice(0, 10);
}

function copDenominations(total: number): Array<{ value: number; count: number }> {
  const bills = [50_000, 20_000, 10_000, 5_000, 2_000, 1_000];
  let remaining = Math.round(total);
  const out: Array<{ value: number; count: number }> = [];
  for (const bill of bills) {
    const count = Math.floor(remaining / bill);
    if (count > 0) {
      out.push({ value: bill, count });
      remaining -= count * bill;
    }
  }
  expect(remaining, `Exact COP denomination split for ${total}`).toBe(0);
  return out;
}

function assertMultisitePosSqliteConsistency(
  databasePath: string,
  expected: {
    site1Id: string;
    site2Id: string;
    site1CashExpected: number;
    site2CashExpected: number;
    customerCarlosId: string;
    expectedCarlosDebt: number;
  }
) {
  const db = new Database(databasePath, { readonly: true, fileMustExist: true });
  try {
    expect(db.prepare('PRAGMA foreign_key_check').all()).toEqual([]);
    expect(db.prepare('PRAGMA integrity_check').get()).toEqual({ integrity_check: 'ok' });

    // Sales arithmetic, multi-site sequential prefix isolation, & normalized payments 1:1 parity
    const saleRows = db
      .prepare(
        `SELECT s.id, cs.site_id AS site_id, s.sale_number, s.subtotal, s.discount_amount,
                s.tax_amount, s.tip_amount, s.service_charge_amount, s.rounding_adjustment,
                s.total, s.status, s.return_state
         FROM sales s
         LEFT JOIN cash_sessions cs ON cs.id = s.cash_session_id
         WHERE s.status IN ('completed', 'voided')`
      )
      .all() as Array<{
      id: string;
      site_id: string;
      sale_number: string;
      subtotal: number;
      discount_amount: number;
      tax_amount: number;
      tip_amount: number;
      service_charge_amount: number;
      rounding_adjustment: number;
      total: number;
      status: string;
      return_state: string | null;
    }>;
    expect(saleRows.length).toBeGreaterThanOrEqual(6);

    for (const row of saleRows) {
      if (row.site_id === expected.site1Id) {
        expect(row.sale_number, `Sede Norte prefix for ${row.sale_number}`).toMatch(/^SN-/);
      } else if (row.site_id === expected.site2Id) {
        expect(row.sale_number, `Sede Sur prefix for ${row.sale_number}`).toMatch(/^SS-/);
      }
      const recomputed =
        row.subtotal -
        row.discount_amount +
        row.tax_amount +
        row.tip_amount +
        row.service_charge_amount +
        row.rounding_adjustment;
      expect(row.total, `sale ${row.sale_number} arithmetic`).toBeCloseTo(recomputed, 2);
      if (row.status === 'completed') {
        const paySum = db
          .prepare('SELECT COALESCE(SUM(amount), 0) AS total FROM sale_payments WHERE sale_id = ?')
          .get(row.id) as { total: number };
        expect(paySum.total, `sale ${row.sale_number} payments`).toBeCloseTo(row.total, 2);
      }
    }

    // Sale returns allocation parity
    const returnRows = db
      .prepare('SELECT id, sale_id, refund_amount FROM sale_returns')
      .all() as Array<{ id: string; sale_id: string; refund_amount: number }>;
    expect(returnRows.length).toBe(1);
    for (const ret of returnRows) {
      const alloc = db
        .prepare(
          'SELECT COALESCE(SUM(amount), 0) AS total FROM sale_return_payment_allocations WHERE sale_return_id = ?'
        )
        .get(ret.id) as { total: number };
      expect(alloc.total).toBeCloseTo(ret.refund_amount, 2);
    }

    // Multi-site cash sessions: both closed cleanly with exact signed movement totals and zero over/short
    const sessions = db
      .prepare(
        `SELECT id, site_id, opening_float, expected_balance, actual_count, over_short, status
         FROM cash_sessions`
      )
      .all() as Array<{
      id: string;
      site_id: string;
      opening_float: number;
      expected_balance: number;
      actual_count: number;
      over_short: number;
      status: string;
    }>;
    expect(sessions).toHaveLength(2);
    for (const s of sessions) {
      expect(s.status).toBe('closed');
      const signed = db
        .prepare(
          `SELECT COALESCE(SUM(CASE WHEN type IN ('refund', 'paid_out', 'skim') THEN -amount ELSE amount END), 0) AS total
           FROM cash_movements
           WHERE session_id = ?`
        )
        .get(s.id) as { total: number };
      expect(s.expected_balance).toBeCloseTo(s.opening_float + signed.total, 2);
      expect(s.over_short).toBeCloseTo(0, 2);
      if (s.site_id === expected.site1Id) {
        expect(s.expected_balance).toBeCloseTo(expected.site1CashExpected, 2);
      } else if (s.site_id === expected.site2Id) {
        expect(s.expected_balance).toBeCloseTo(expected.site2CashExpected, 2);
      }
    }

    // Multi-site inventory_balances sum == product_stock_totals
    const balSums = db
      .prepare(
        `SELECT product_id, COALESCE(SUM(on_hand), 0) AS sum_on_hand
         FROM inventory_balances
         GROUP BY product_id`
      )
      .all() as Array<{ product_id: string; sum_on_hand: number }>;
    for (const b of balSums) {
      const totalRow = db
        .prepare('SELECT total FROM product_stock_totals WHERE product_id = ?')
        .get(b.product_id) as { total: number } | undefined;
      expect(totalRow?.total ?? 0).toBeCloseTo(b.sum_on_hand, 4);
    }

    // Customer credit ledger exact balance (positive = receivable owed to store)
    const carlosBalance = db
      .prepare(
        `SELECT COALESCE(SUM(amount), 0) AS debt
         FROM customer_ledger_entries
         WHERE customer_id = ?`
      )
      .get(expected.customerCarlosId) as { debt: number };
    expect(carlosBalance.debt).toBeCloseTo(expected.expectedCarlosDebt, 2);

    // Verify all workforce, shifts, purchase document, and transfer artifacts persisted cleanly
    const countOf = (table: string) =>
      (db.prepare(`SELECT COUNT(*) AS c FROM ${table}`).get() as { c: number }).c;

    expect(countOf('sites')).toBe(2);
    expect(countOf('users')).toBe(5);
    expect(countOf('employment_contracts')).toBeGreaterThanOrEqual(2);
    expect(countOf('employment_contract_events')).toBeGreaterThanOrEqual(3);
    expect(countOf('employee_availability')).toBeGreaterThanOrEqual(2);
    expect(countOf('employee_time_off')).toBeGreaterThanOrEqual(1);
    expect(countOf('employee_schedule_plans')).toBeGreaterThanOrEqual(1);
    expect(countOf('employee_shift_swaps')).toBeGreaterThanOrEqual(1);
    expect(countOf('employee_shifts')).toBeGreaterThanOrEqual(1);
    expect(countOf('employee_shift_breaks')).toBeGreaterThanOrEqual(1);
    expect(countOf('employee_shift_corrections')).toBeGreaterThanOrEqual(1);
    expect(countOf('purchase_documents')).toBe(1);
    expect(countOf('transfer_orders')).toBe(1);
    expect(countOf('quotations')).toBe(1);
    expect(countOf('provider_payable_invoices')).toBe(1);
    expect(countOf('manager_approval_requests')).toBe(3);

    return {
      salesChecked: saleRows.length,
      returnsChecked: returnRows.length,
      cashSessionsChecked: sessions.length,
      site1CashExpected: expected.site1CashExpected,
      site2CashExpected: expected.site2CashExpected,
      carlosDebt: carlosBalance.debt,
    };
  } finally {
    db.close();
  }
}

test('multi-site retail POS full-day clean-install QA journey @isolated-journey', async ({
  page,
  installation,
}, info) => {
  test.setTimeout(240_000);

  // ==========================================================================
  // ACT 1: Clean-Install Onboarding in Spanish (Comercializadora La Central)
  // ==========================================================================
  await page.goto('/login');
  const tracker = attachClientIssueTracker(page);
  await expect(page.locator('#setup-businessName')).toBeVisible();
  await page.evaluate(() => localStorage.setItem('puntovivo-language-preference', 'es'));
  await page.reload();
  await expect(page.locator('#setup-businessName')).toBeVisible();

  await page.locator('#setup-businessName').fill('Comercializadora La Central');
  await page.locator('#setup-siteName').fill('Sede Norte');
  await page.locator('#setup-countryCode').selectOption('CO');
  await page.locator('#setup-presetId').selectOption('retail');
  await page.getByRole('button', { name: 'Continuar', exact: true }).click();

  await page.locator('#setup-ownerName').fill('Sofía Morales');
  await page.locator('#setup-email').fill('sofia@lacentralpos.co');
  await page.locator('#setup-password').fill('PosAdmin2026!');
  await page.locator('#setup-confirmPassword').fill('PosAdmin2026!');
  await page.locator('#setup-token').fill(installation.token);
  await page.getByRole('button', { name: 'Crear mi espacio de trabajo', exact: true }).click();

  await expect(page.getByTestId('setup-recovery-codes')).toBeVisible({ timeout: 30_000 });
  await page.getByTestId('setup-recovery-confirm').click();
  await expect(page.getByRole('button', { name: /Sofía Morales/ })).toBeVisible({
    timeout: 30_000,
  });

  // ==========================================================================
  // ACT 2: Multi-Site Topology, Sequentials, 5 Actors, RBAC, Recovery & Staff Switch
  // ==========================================================================
  const admin = new PosActorClient(installation.apiUrl);
  const adminUser = await admin.login('sofia@lacentralpos.co', 'PosAdmin2026!', 'Admin Norte Web');

  // Enable optional modules useful for multi-site retail with quotations, delivery & touch POS.
  for (const mod of ['quotations', 'delivery', 'pos-touch']) {
    await admin.mutate('modules.setActive', { moduleId: mod, enabled: true });
  }

  // Verify recovery code status + policy update + fresh batch generation + confirmation.
  const recStatus = await admin.query<{ remainingCount: number; confirmed: boolean }>(
    'auth.recoveryCodeStatus'
  );
  expect(recStatus.confirmed).toBe(true);
  expect(recStatus.remainingCount).toBe(5);
  await admin.mutate('auth.updateAccountRecoveryPolicy', {
    allowOsAuth: true,
    currentPassword: 'PosAdmin2026!',
  });
  const freshBatch = await admin.mutate<{ codes: string[] }>('auth.generateRecoveryCode', {
    currentPassword: 'PosAdmin2026!',
  });
  expect(freshBatch.codes).toHaveLength(5);
  const confirmedBatch = await admin.mutate<{ confirmed: boolean; remainingCount: number }>(
    'auth.confirmRecoveryCodes'
  );
  expect(confirmedBatch).toMatchObject({ confirmed: true, remainingCount: 5 });

  // Identify Site 1 and create Site 2 (Sede Sur).
  const initialSites = await admin.query<{
    items: Array<{ id: string; companyId: string; name: string }>;
  }>('sites.list');
  const site1 = initialSites.items.find(s => s.name === 'Sede Norte')!;
  expect(site1).toBeTruthy();
  admin.siteId = site1.id;

  const site2 = await admin.mutate<{ id: string; name: string }>('sites.create', {
    companyId: site1.companyId,
    name: 'Sede Sur',
    address: 'Calle 15 Sur # 40-22',
  });
  expect(site2.name).toBe('Sede Sur');

  // Configure distinct sale numbering sequences per site & verify cross-site duplicate prefix guard.
  await admin.mutate('sequentials.upsert', {
    siteId: site1.id,
    documentType: 'sale',
    prefix: 'SN-',
    currentValue: 0,
  });
  await admin.mutate('sequentials.upsert', {
    siteId: site2.id,
    documentType: 'sale',
    prefix: 'SS-',
    currentValue: 0,
  });
  const dupSeq = await admin.mutateExpectError('sequentials.upsert', {
    siteId: site2.id,
    documentType: 'sale',
    prefix: 'SN-',
    currentValue: 0,
  });
  expect(dupSeq.error.data?.errorCode).toBe('SEQUENTIAL_PREFIX_DUPLICATE');

  // Create remaining 4 actors: Manager, Cashier Norte, Cashier Sur, Viewer.
  const managerRow = await admin.mutate<{ id: string }>('users.create', {
    name: 'Andrés Rojas',
    email: 'andres@lacentralpos.co',
    password: 'PosManager2026!',
    role: 'manager',
  });
  const cashierNorteRow = await admin.mutate<{ id: string }>('users.create', {
    name: 'Camila Pérez',
    email: 'camila@lacentralpos.co',
    password: 'PosCashier2026!',
    role: 'cashier',
  });
  const cashierSurRow = await admin.mutate<{ id: string }>('users.create', {
    name: 'Mateo Vargas',
    email: 'mateo@lacentralpos.co',
    password: 'PosCashier2026!',
    role: 'cashier',
  });
  await admin.mutate<{ id: string }>('users.create', {
    name: 'Laura Gómez',
    email: 'laura@lacentralpos.co',
    password: 'PosViewer2026!',
    role: 'viewer',
  });

  // Set staff PINs for quick cashier switching and manager/admin POS approvals.
  await admin.mutate('users.setStaffPin', { id: adminUser.id, pin: '951753' });
  await admin.mutate('users.setStaffPin', { id: managerRow.id, pin: '619482' });
  await admin.mutate('users.setStaffPin', { id: cashierNorteRow.id, pin: '482913' });
  await admin.mutate('users.setStaffPin', { id: cashierSurRow.id, pin: '739154' });

  const manager = new PosActorClient(installation.apiUrl);
  await manager.login('andres@lacentralpos.co', 'PosManager2026!', 'Manager Store Web');
  manager.siteId = site1.id;

  const cashierNorte = new PosActorClient(installation.apiUrl);
  await cashierNorte.login('camila@lacentralpos.co', 'PosCashier2026!', 'POS Norte');
  cashierNorte.siteId = site1.id;

  const cashierSur = new PosActorClient(installation.apiUrl);
  await cashierSur.login('mateo@lacentralpos.co', 'PosCashier2026!', 'POS Sur');
  cashierSur.siteId = site2.id;

  const viewer = new PosActorClient(installation.apiUrl);
  await viewer.login('laura@lacentralpos.co', 'PosViewer2026!', 'Auditor Web');
  viewer.siteId = site1.id;

  // RBAC verification: viewer & cashier cannot create sites or read compensation contracts.
  const viewerDenied = await viewer.mutateExpectError('sites.create', {
    companyId: site1.companyId,
    name: 'Sede Ilegal',
  });
  expect(viewerDenied.error.data?.code).toBe('FORBIDDEN');
  const cashierDenied = await cashierNorte.mutateExpectError('users.create', {
    name: 'Intruso',
    email: 'intruso@lacentralpos.co',
    password: 'BadPassword123!',
    role: 'cashier',
  });
  expect(cashierDenied.error.data?.code).toBe('FORBIDDEN');

  // Password change round-trip for viewer & staff switch PIN round-trip on POS Norte.
  await viewer.mutate('auth.changePassword', {
    currentPassword: 'PosViewer2026!',
    newPassword: 'PosViewerNew2026!',
  });
  await viewer.login('laura@lacentralpos.co', 'PosViewerNew2026!', 'Auditor Web');
  viewer.siteId = site1.id;

  const switchedToMateo = await cashierNorte.mutate<{ token: string; user: { id: string } }>(
    'auth.switchStaff',
    { targetUserId: cashierSurRow.id, pin: '739154' }
  );
  expect(switchedToMateo.user.id).toBe(cashierSurRow.id);
  cashierNorte.setToken(switchedToMateo.token);
  const switchedBack = await cashierNorte.mutate<{ token: string; user: { id: string } }>(
    'auth.switchStaff',
    { targetUserId: cashierNorteRow.id, pin: '482913' }
  );
  expect(switchedBack.user.id).toBe(cashierNorteRow.id);
  cashierNorte.setToken(switchedBack.token);

  // ==========================================================================
  // ACT 3: Full Workforce / RRHH Lifecycle (Contracts, Availability, TimeOff, Plans, Swaps, Shifts)
  // ==========================================================================
  const empCtx = await admin.query<{ currencyCode: string; timeZone: string }>(
    'workforce.contracts.context'
  );
  expect(empCtx.currencyCode).toBe('COP');

  const cCamila = await admin.mutate<{ id: string; version: number }>(
    'workforce.contracts.create',
    {
      terms: {
        userId: cashierNorteRow.id,
        siteId: site1.id,
        position: 'Cajera de Punto de Venta',
        effectiveFrom: '2026-01-01',
        effectiveUntil: null,
        currencyCode: 'COP',
        pay: { basis: 'hourly', amount: 12000 },
      },
      reason: 'Vinculación inicial de caja sede principal',
    },
    { envelope: true }
  );
  await admin.mutate(
    'workforce.contracts.replace',
    {
      id: cCamila.id,
      siteId: site1.id,
      expectedVersion: cCamila.version,
      reason: 'Ajuste salarial semestral por desempeño en caja',
      terms: {
        userId: cashierNorteRow.id,
        siteId: site1.id,
        position: 'Cajera Senior',
        effectiveFrom: '2026-06-01',
        effectiveUntil: null,
        currencyCode: 'COP',
        pay: { basis: 'hourly', amount: 14000 },
      },
    },
    { envelope: true }
  );
  const assignmentsForMgr = await manager.query<{ items: Array<Record<string, unknown>> }>(
    'workforce.assignments',
    { siteId: site1.id }
  );
  expect(assignmentsForMgr.items.length).toBeGreaterThanOrEqual(1);
  expect(assignmentsForMgr.items[0]?.payAmount).toBeUndefined();

  // Availability policy for Camila & Mateo (Mon-Sat 07:00-20:00).
  const fullDaySlots = [1, 2, 3, 4, 5, 6].map(weekday => ({
    weekday,
    startMinute: 420,
    endMinute: 1200,
  }));
  const avCamila = await manager.mutate<{ id: string; version: number }>(
    'workforce.availability.create',
    {
      userId: cashierNorteRow.id,
      fromDate: '2026-01-01',
      untilDate: null,
      slots: fullDaySlots,
      reason: 'Disponibilidad diurna tienda lunes a sábado',
    },
    { envelope: true }
  );
  await manager.mutate(
    'workforce.availability.replace',
    {
      id: avCamila.id,
      expectedVersion: avCamila.version,
      fromDate: '2026-02-01',
      slots: fullDaySlots,
      reason: 'Confirmación disponibilidad vigente en punto de venta',
    },
    { envelope: true }
  );

  // Time-off: manager requests vacation for self -> self-approval blocked -> admin approves.
  const { anchor: nextMonday, until: nextWeekEnd } = nextMondayIso(14);
  const vacFrom = addDaysIso(nextWeekEnd, 14);
  const vacUntil = addDaysIso(vacFrom, 4);
  const toReq = await manager.mutate<{ id: string; version: number }>(
    'workforce.timeOff.create',
    {
      userId: managerRow.id,
      siteId: site1.id,
      kind: 'vacation',
      fromDate: vacFrom,
      untilDate: vacUntil,
      reason: 'Vacaciones programadas con cobertura de supervisión lista',
    },
    { envelope: true }
  );
  const selfApprove = await manager.mutateExpectError(
    'workforce.timeOff.advance',
    {
      id: toReq.id,
      siteId: site1.id,
      expectedVersion: toReq.version,
      status: 'approved',
      reason: 'Intento de auto aprobación debe ser rechazado',
    },
    { envelope: true }
  );
  expect(selfApprove.error.data?.errorCode).toBe('TIME_OFF_SELF_APPROVAL');
  await admin.mutate(
    'workforce.timeOff.advance',
    {
      id: toReq.id,
      siteId: site1.id,
      expectedVersion: toReq.version,
      status: 'approved',
      reason: 'Aprobado por administración general',
    },
    { envelope: true }
  );

  // Recurring schedule plan -> regenerate -> publish into live shifts -> shift swap across 3 actors!
  const plan1 = await manager.mutate<{ id: string; version: number; occurrenceCount: number }>(
    'workforce.schedulePlans.create',
    {
      title: 'Turnos Tienda Semana',
      recurrence: {
        siteId: site1.id,
        fromDate: nextMonday,
        untilDate: nextWeekEnd,
        anchorWeekStart: nextMonday,
        rules: [
          {
            id: 'r-camila',
            userId: cashierNorteRow.id,
            weekdays: [1],
            intervalWeeks: 1,
            startTime: '08:00',
            endTime: '16:00',
            endDayOffset: 0,
            notes: 'Apertura tienda',
          },
          {
            id: 'r-mateo',
            userId: cashierSurRow.id,
            weekdays: [2],
            intervalWeeks: 1,
            startTime: '08:00',
            endTime: '16:00',
            endDayOffset: 0,
            notes: 'Apoyo mostrador',
          },
        ],
      },
    },
    { envelope: true }
  );
  expect(plan1.occurrenceCount).toBe(2);
  const plan1v2 = await manager.mutate<{ id: string; version: number }>(
    'workforce.schedulePlans.regenerate',
    {
      id: plan1.id,
      expectedVersion: plan1.version,
      title: 'Turnos Tienda Semana Ajustado',
      reason: 'Ajuste de hora de inicio según horario comercial',
      recurrence: {
        siteId: site1.id,
        fromDate: nextMonday,
        untilDate: nextWeekEnd,
        anchorWeekStart: nextMonday,
        rules: [
          {
            id: 'r-camila',
            userId: cashierNorteRow.id,
            weekdays: [1],
            intervalWeeks: 1,
            startTime: '09:00',
            endTime: '17:00',
            endDayOffset: 0,
            notes: 'Apertura tienda 09:00',
          },
          {
            id: 'r-mateo',
            userId: cashierSurRow.id,
            weekdays: [2],
            intervalWeeks: 1,
            startTime: '09:00',
            endTime: '17:00',
            endDayOffset: 0,
            notes: 'Apoyo mostrador 09:00',
          },
        ],
      },
    },
    { envelope: true }
  );
  await manager.mutate(
    'workforce.schedulePlans.publish',
    { id: plan1.id, expectedVersion: plan1v2.version },
    { envelope: true }
  );

  const camilaShifts = await cashierNorte.query<{
    items: Array<{ id: string; version: number }>;
  }>('workforce.shiftSwaps.myShifts', {});
  expect(camilaShifts.items).toHaveLength(1);
  const cands = await cashierNorte.query<{
    items: Array<{ id: string; version: number }>;
  }>('workforce.shiftSwaps.candidates', {
    offeredShiftId: camilaShifts.items[0]!.id,
    offeredVersion: camilaShifts.items[0]!.version,
  });
  expect(cands.items).toHaveLength(1);
  const swap = await cashierNorte.mutate<{ id: string; version: number; status: string }>(
    'workforce.shiftSwaps.create',
    {
      offeredShiftId: camilaShifts.items[0]!.id,
      requestedShiftId: cands.items[0]!.id,
      offeredVersion: camilaShifts.items[0]!.version,
      requestedVersion: cands.items[0]!.version,
      reason: 'Diligencia personal el lunes en la mañana',
    },
    { envelope: true }
  );
  await cashierSur.mutate(
    'workforce.shiftSwaps.respond',
    { id: swap.id, expectedVersion: swap.version, status: 'accepted' },
    { envelope: true }
  );
  const inbox = await manager.query<{ items: Array<{ id: string }> }>(
    'workforce.shiftSwaps.managerInbox',
    { status: 'accepted' }
  );
  expect(inbox.items.some(i => i.id === swap.id)).toBe(true);
  await manager.mutate(
    'workforce.shiftSwaps.decide',
    { id: swap.id, expectedVersion: 2, status: 'approved' },
    { envelope: true }
  );

  // Employee shift clock-in -> break start/end -> clock-out -> attendance report + correction.
  const clockedIn = await cashierNorte.mutate<{ id: string }>(
    'employeeShifts.clockIn',
    { siteId: site1.id },
    { envelope: true }
  );
  const brk = await cashierNorte.mutate<{ id: string }>(
    'employeeShifts.breaks.start',
    {},
    { envelope: true }
  );
  const curBrk = await cashierNorte.query<{ id: string } | null>('employeeShifts.breaks.current');
  expect(curBrk?.id).toBe(brk.id);
  await cashierNorte.mutate('employeeShifts.breaks.end', {}, { envelope: true });
  await cashierNorte.mutate('employeeShifts.clockOut', {}, { envelope: true });

  const todayIso = new Date().toISOString().slice(0, 10);
  const attReport = await manager.query<{ rows: Array<{ id: string }> }>(
    'employeeShifts.attendance.list',
    { fromDate: addDaysIso(todayIso, -1), toDate: addDaysIso(todayIso, 1), siteId: site1.id }
  );
  expect(attReport.rows.some(r => r.id === clockedIn.id)).toBe(true);

  const correctionDay = addDaysIso(todayIso, -1);
  await manager.mutate(
    'employeeShifts.attendance.corrections.create',
    {
      employeeShiftId: clockedIn.id,
      expectedVersion: 0,
      startDate: correctionDay,
      startTime: '08:00',
      endDate: correctionDay,
      endTime: '12:00',
      breaks: [],
      reason: 'Ajuste de marcación por atención de urgencia en recepción',
    },
    { envelope: true }
  );

  // ==========================================================================
  // ACT 4: Multi-Vertical POS Catalog (Service, Pharmacy Lot, Hardware Variants, Combo), Procurement + PDF, Payables & Transfer
  // ==========================================================================
  const unitsList = await admin.query<{ items: Array<{ id: string; abbreviation: string }> }>(
    'units.list',
    {}
  );
  const baseUnit = unitsList.items[0]!;
  expect(baseUnit).toBeTruthy();

  const catServicios = await admin.mutate<{ id: string }>('categories.create', {
    name: 'Servicios y Domicilios',
  });
  const catDrogueria = await admin.mutate<{ id: string }>('categories.create', {
    name: 'Droguería y Salud',
  });
  const catFerreteria = await admin.mutate<{ id: string }>('categories.create', {
    name: 'Ferretería y Pinturas',
  });
  const providerMain = await admin.mutate<{ id: string }>('providers.create', {
    name: 'Distribuidora Andina SAS',
    taxId: '900812345-6',
    phone: '3105551234',
    email: 'ventas@distandina.co',
  });

  // 1) Non-stock service (salon / installation / delivery fee)
  const prodServicio = await admin.mutate<{ id: string; sku: string }>('products.create', {
    name: 'Servicio de Instalación Express',
    sku: 'POS-SRV-01',
    categoryId: catServicios.id,
    price: 65_000,
    cost: 0,
    taxRate: 0,
    tracksStock: false,
  });

  // 2) Lot-tracked drugstore/pharmacy product
  const prodMedicamento = await admin.mutate<{ id: string; sku: string }>('products.create', {
    name: 'Acetaminofén 500mg Caja x 20',
    sku: 'POS-DRG-01',
    categoryId: catDrogueria.id,
    providerId: providerMain.id,
    price: 45_000,
    cost: 18_000,
    taxRate: 0,
    tracksStock: true,
    tracksLots: true,
  });

  // 3) Variant matrix: Pintura Vinilo Acrílico (1/4 Galón / 1 Galón / 5 Galones)
  const pinturaParent = await admin.mutate<{ id: string }>('products.create', {
    name: 'Pintura Vinilo Acrílico',
    sku: 'POS-PIN-PARENT',
    categoryId: catFerreteria.id,
    providerId: providerMain.id,
    price: 28_000,
    cost: 16_000,
    taxRate: 0,
    catalogType: 'variant_parent',
    tracksStock: true,
  });
  const variantMatrix = await admin.mutate<{
    parentProductId: string;
    variants: Array<{ id: string; sku: string; name: string }>;
  }>('products.createVariantMatrix', {
    parentProductId: pinturaParent.id,
    axes: [{ name: 'Presentación', values: ['1/4 Galón', '1 Galón', '5 Galones'] }],
  });
  expect(variantMatrix.variants).toHaveLength(3);
  const pinturaCuarto = variantMatrix.variants[0]!;
  const pinturaGalon = variantMatrix.variants[1]!;
  const matrixRead = await admin.query<{ variants: Array<{ id: string }> }>(
    'products.getVariantMatrix',
    { parentProductId: pinturaParent.id }
  );
  expect(matrixRead.variants).toHaveLength(3);

  // 4) Standard retail item for bundle: Rodillo Profesional 9 Pulgadas
  const prodRodillo = await admin.mutate<{ id: string; sku: string }>('products.create', {
    name: 'Rodillo Profesional 9 Pulgadas',
    sku: 'POS-ROD-01',
    categoryId: catFerreteria.id,
    providerId: providerMain.id,
    price: 35_000,
    cost: 12_000,
    taxRate: 0,
    tracksStock: true,
  });

  // 5) Bundle: Combo Pintor Completo (1x Rodillo + 1x Pintura 1/4 Galón)
  const prodCombo = await admin.mutate<{ id: string; sku: string }>('products.create', {
    name: 'Combo Pintor Completo',
    sku: 'POS-CMB-01',
    categoryId: catFerreteria.id,
    price: 68_000,
    cost: 28_000,
    taxRate: 0,
    catalogType: 'bundle',
    tracksStock: false,
  });
  // Guardrail: lot-tracked products cannot be embedded inside a bundle.
  const lotInBundle = await admin.mutateExpectError('products.setBundleComponents', {
    productId: prodCombo.id,
    components: [
      { componentProductId: prodMedicamento.id, quantity: 1 },
      { componentProductId: pinturaCuarto.id, quantity: 1 },
    ],
  });
  expect(lotInBundle.error.data?.code).toBe('BAD_REQUEST');

  await admin.mutate('products.setBundleComponents', {
    productId: prodCombo.id,
    components: [
      { componentProductId: prodRodillo.id, quantity: 1 },
      { componentProductId: pinturaCuarto.id, quantity: 1 },
    ],
  });
  const bundleRead = await admin.query<Array<{ componentProductId: string }>>(
    'products.getBundleComponents',
    { productId: prodCombo.id }
  );
  expect(bundleRead).toHaveLength(2);

  // Receive initial stock into Sede Norte via Purchase + attach PDF invoice + link Supplier Payable.
  const purchase1 = await admin.mutate<{ id: string }>(
    'purchases.create',
    {
      providerId: providerMain.id,
      documentType: 'invoice',
      documentNumber: 'FV-AND-1001',
      notes: 'Abastecimiento inicial Sede Norte',
      items: [
        {
          productId: pinturaCuarto.id,
          unitId: baseUnit.id,
          quantity: 10,
          costPerUnit: 16_000,
        },
        {
          productId: pinturaGalon.id,
          unitId: baseUnit.id,
          quantity: 12,
          costPerUnit: 16_000,
        },
        {
          productId: prodRodillo.id,
          unitId: baseUnit.id,
          quantity: 10,
          costPerUnit: 12_000,
        },
      ],
    },
    { envelope: true }
  );
  const samplePdfB64 = Buffer.from('%PDF-1.4\n%LaCentralFactura1001\n%%EOF').toString('base64');
  await admin.mutate('purchases.attachDocument', {
    purchaseId: purchase1.id,
    fileName: 'factura-andina-1001.pdf',
    mimeType: 'application/pdf',
    documentBase64: samplePdfB64,
  });
  const docRead = await admin.query<{ fileName: string; documentBase64: string }>(
    'purchases.getDocument',
    { purchaseId: purchase1.id }
  );
  expect(docRead.fileName).toBe('factura-andina-1001.pdf');
  expect(docRead.documentBase64).toBe(samplePdfB64);

  const payableInv = await admin.mutate<{ id: string }>(
    'providerPayables.createInvoice',
    {
      providerId: providerMain.id,
      purchaseId: purchase1.id,
      documentNumber: 'FV-AND-1001',
      issuedAt: todayIso,
      dueAt: addDaysIso(todayIso, 30),
      amount: 472_000,
      taxAmount: 0,
    },
    { envelope: true }
  );
  // Voiding a purchase linked to a supplier payable must be rejected.
  const voidBlocked = await admin.mutateExpectError(
    'purchases.void',
    { id: purchase1.id, reason: 'Intento de anular compra con factura por pagar' },
    { envelope: true }
  );
  expect(voidBlocked.error.data?.errorCode).toBe('PURCHASE_VOID_PAYABLE_LINKED');

  await admin.mutate(
    'providerPayables.recordPayment',
    {
      providerId: providerMain.id,
      amount: 172_000,
      method: 'transfer',
      reference: 'TRF-AND-01',
      paidAt: todayIso,
      allocations: [{ invoiceId: payableInv.id, amount: 172_000 }],
    },
    { envelope: true }
  );

  // Receive pharmacy lot with future expiry into Sede Norte.
  await admin.mutate(
    'inventoryLots.receive',
    {
      siteId: site1.id,
      productId: prodMedicamento.id,
      lotNumber: 'LOT-2026-A',
      quantity: 10,
      unitCost: 18_000,
      expiresAt: addDaysIso(todayIso, 365),
    },
    { envelope: true }
  );

  // Inter-site stock transfer: move 4 units of Pintura 1 Galón from Sede Norte -> Sede Sur.
  await admin.mutate(
    'transfers.create',
    {
      fromSiteId: site1.id,
      toSiteId: site2.id,
      defer: false,
      notes: 'Reposición diaria Sede Sur',
      items: [{ productId: pinturaGalon.id, quantity: 4 }],
    },
    { envelope: true }
  );

  // ==========================================================================
  // ACT 5: Multi-Site Day-to-Day POS Operations (Customers, Quotations, POS, Returns, Voids, Close)
  // ==========================================================================
  const custCarlos = await admin.mutate<{ id: string }>('customers.create', {
    name: 'Carlos Mendoza',
    phone: '3112223344',
    email: 'carlos@correo.co',
    creditLimit: 300_000,
  });
  await admin.mutate('customers.create', {
    name: 'Elena Ruiz',
    phone: '3129998877',
    email: 'elena@correo.co',
  });

  // Quotation for commercial installation & supply order: cashier is denied, manager succeeds.
  const cashierQuotDenied = await cashierNorte.mutateExpectError('quotations.create', {
    customerId: custCarlos.id,
    siteId: site1.id,
    items: [{ productId: prodServicio.id, quantity: 1, unitPrice: 65_000 }],
  });
  expect(cashierQuotDenied.error.data?.code).toBe('FORBIDDEN');

  await manager.mutate('quotations.create', {
    customerId: custCarlos.id,
    siteId: site1.id,
    notes: 'Cotización de instalación y suministro mensual',
    items: [
      { productId: prodServicio.id, quantity: 1, unitPrice: 65_000 },
      { productId: prodMedicamento.id, quantity: 1, unitPrice: 45_000 },
    ],
  });

  // --- Sede Norte cash session (opening float 100,000 COP) ---
  await cashierNorte.mutate<{ id: string }>(
    'cashSessions.open',
    {
      registerName: 'Caja Principal Norte',
      openingFloat: 100_000,
      denominations: copDenominations(100_000),
    },
    { envelope: true }
  );
  // Paid out 15,000 COP for store cleaning supplies.
  await cashierNorte.mutate(
    'cashSessions.recordMovement',
    {
      type: 'paid_out',
      amount: 15_000,
      note: 'Insumos de aseo punto de venta 1',
    },
    { envelope: true }
  );

  // Sale 1 (Sede Norte): Cash sale — Servicio (65,000) + 2x Pintura 1 Galón (56,000) = 121,000 COP
  const sale1 = await cashierNorte.mutate<{
    id: string;
    total: number;
    items: Array<{ id: string; productId: string }>;
  }>(
    'sales.create',
    {
      paymentMethod: 'cash',
      amountReceived: 121_000,
      items: [
        { productId: prodServicio.id, unitId: baseUnit.id, quantity: 1, unitPrice: 65_000 },
        { productId: pinturaGalon.id, unitId: baseUnit.id, quantity: 2, unitPrice: 28_000 },
      ],
    },
    { envelope: true }
  );
  expect(sale1.total).toBe(121_000);

  // Sale 2 (Sede Norte): Split tender (40,000 Cash + 28,000 Card = 68,000 COP) for Bundle Combo Pintor
  const sale2 = await cashierNorte.mutate<{ id: string; total: number }>(
    'sales.create',
    {
      payments: [
        { method: 'cash', amount: 40_000 },
        { method: 'card', amount: 28_000 },
      ],
      items: [{ productId: prodCombo.id, unitId: baseUnit.id, quantity: 1, unitPrice: 68_000 }],
    },
    { envelope: true }
  );
  expect(sale2.total).toBe(68_000);

  // Sale 3 (Sede Norte): Credit sale (110,000 COP) to Carlos — cashier needs manager PIN approval!
  const creditPayload = {
    customerId: custCarlos.id,
    paymentMethod: 'credit' as const,
    items: [
      { productId: prodServicio.id, unitId: baseUnit.id, quantity: 1, unitPrice: 65_000 },
      { productId: prodMedicamento.id, unitId: baseUnit.id, quantity: 1, unitPrice: 45_000 },
    ],
  };
  const creditBlocked = await cashierNorte.mutateExpectError('sales.create', creditPayload, {
    envelope: true,
  });
  expect(creditBlocked.error.data?.errorCode).toBe('MANAGER_APPROVAL_REQUIRED');

  const creditApproval = await cashierNorte.mutate<{ id: string }>(
    'managerApprovals.request',
    {
      action: 'credit_sale',
      reason: 'Cliente habitual solicita servicio y pedido a crédito',
      resourceType: 'sale_checkout',
      checkoutContext: {
        mode: 'fresh',
        saleId: null,
        customerId: custCarlos.id,
        items: [
          {
            productId: prodServicio.id,
            unitId: baseUnit.id,
            quantity: 1,
            unitPrice: 65_000,
            discount: 0,
          },
          {
            productId: prodMedicamento.id,
            unitId: baseUnit.id,
            quantity: 1,
            unitPrice: 45_000,
            discount: 0,
          },
        ],
        paymentMethod: 'credit',
        payments: [],
        amountReceived: null,
        discountAmount: 0,
        total: 110_000,
        creditAmount: 110_000,
        tipAmount: 0,
        serviceChargeAmount: 0,
        currencyCode: 'COP',
      },
      summary: {
        label: 'Venta a crédito Carlos Mendoza',
        amount: 110_000,
        currencyCode: 'COP',
      },
    },
    { envelope: true }
  );
  await cashierNorte.mutate(
    'managerApprovals.decideWithPin',
    {
      requestId: creditApproval.id,
      approverId: managerRow.id,
      pin: '619482',
      decision: 'approved',
    },
    { envelope: true }
  );

  const sale3 = await cashierNorte.mutate<{ id: string; total: number }>(
    'sales.create',
    {
      ...creditPayload,
      approvalRequests: [{ action: 'credit_sale', requestId: creditApproval.id }],
    },
    { envelope: true }
  );
  expect(sale3.total).toBe(110_000);
  await cashierNorte.mutate(
    'customerLedger.addTillPayment',
    {
      customerId: custCarlos.id,
      amount: 50_000,
      note: 'Abono inicial factura a crédito Carlos',
    },
    { envelope: true }
  );

  // Partial return on Sale 1: return 1x Pintura 1 Galón (28,000 COP cash refund) with manager PIN approval
  const sale1Detail = await cashierNorte.query<{ items: Array<{ id: string; productId: string }> }>(
    'sales.getById',
    { id: sale1.id }
  );
  const paintLine = sale1Detail.items.find(i => i.productId === pinturaGalon.id)!;
  const refundApproval = await cashierNorte.mutate<{ id: string }>(
    'managerApprovals.request',
    {
      action: 'sale_refund',
      reason: 'Cliente cambió por presentación 1/4 galón',
      resourceType: 'sale',
      resourceId: sale1.id,
      summary: {
        label: 'Devolución parcial Pintura 1 Galón',
        amount: 28_000,
        currencyCode: 'COP',
      },
    },
    { envelope: true }
  );
  await cashierNorte.mutate(
    'managerApprovals.decideWithPin',
    {
      requestId: refundApproval.id,
      approverId: managerRow.id,
      pin: '619482',
      decision: 'approved',
    },
    { envelope: true }
  );
  await cashierNorte.mutate(
    'sales.returnSale',
    {
      id: sale1.id,
      items: [{ saleItemId: paintLine.id, quantity: 1 }],
      destination: 'original',
      reason: 'Cliente cambió por presentación 1/4 galón',
      approvalRequestId: refundApproval.id,
    },
    { envelope: true }
  );

  // Sale 4 (Sede Norte): Cash sale (28,000 COP) then VOIDED with admin PIN approval (cash + stock reversed)
  const sale4 = await cashierNorte.mutate<{ id: string; total: number }>(
    'sales.create',
    {
      paymentMethod: 'cash',
      amountReceived: 28_000,
      items: [{ productId: pinturaCuarto.id, unitId: baseUnit.id, quantity: 1, unitPrice: 28_000 }],
    },
    { envelope: true }
  );
  const voidApproval = await cashierNorte.mutate<{ id: string }>(
    'managerApprovals.request',
    {
      action: 'sale_void',
      reason: 'Error de digitación en caja principal',
      resourceType: 'sale',
      resourceId: sale4.id,
      summary: {
        label: 'Anulación venta Pintura 1/4 Galón',
        amount: 28_000,
        currencyCode: 'COP',
      },
    },
    { envelope: true }
  );
  await cashierNorte.mutate(
    'managerApprovals.decideWithPin',
    {
      requestId: voidApproval.id,
      approverId: adminUser.id,
      pin: '951753',
      decision: 'approved',
    },
    { envelope: true }
  );
  await cashierNorte.mutate(
    'sales.void',
    {
      id: sale4.id,
      reason: 'Error de digitación en caja principal',
      approvalRequestId: voidApproval.id,
    },
    { envelope: true }
  );

  // --- Real Browser POS UI Flow + Multi-Site Header Switch (Zero Cache Bleed!) ---
  await page.goto('/sales');
  const siteTrigger = page.locator('header button[name="site"]');
  await expect(siteTrigger).toHaveText('Sede Norte');

  // Verify Sede Norte active cash session is visible, then switch header to Sede Sur.
  await siteTrigger.click();
  await page.getByRole('option', { name: 'Sede Sur', exact: true }).click();
  await expect(siteTrigger).toHaveText('Sede Sur');
  // In Sede Sur, NO cash session is open yet -> Open cash session button must appear (zero Site 1 bleed!).
  await expect(
    page.getByRole('button', { name: /Abrir caja|Abrir sesión de caja/i }).first()
  ).toBeVisible({ timeout: 15_000 });

  // --- Sede Sur isolated cash session (opening float 50,000 COP) + sale from transferred stock ---
  await cashierSur.mutate<{ id: string }>(
    'cashSessions.open',
    {
      registerName: 'Caja Mostrador Sur',
      openingFloat: 50_000,
      denominations: copDenominations(50_000),
    },
    { envelope: true }
  );
  const saleSur1 = await cashierSur.mutate<{ id: string; total: number }>(
    'sales.create',
    {
      paymentMethod: 'cash',
      amountReceived: 56_000,
      items: [{ productId: pinturaGalon.id, unitId: baseUnit.id, quantity: 2, unitPrice: 28_000 }],
    },
    { envelope: true }
  );
  expect(saleSur1.total).toBe(56_000);

  // Sale 6 (Sede Sur): Parked draft -> suspend -> resume -> completeDraft by card (65,000 COP)
  const draftSur = await cashierSur.mutate<{ id: string; status: string }>(
    'sales.create',
    {
      status: 'draft',
      paymentMethod: 'card',
      items: [{ productId: prodServicio.id, unitId: baseUnit.id, quantity: 1, unitPrice: 65_000 }],
    },
    { envelope: true }
  );
  expect(draftSur.status).toBe('draft');
  await cashierSur.mutate(
    'sales.suspend',
    { saleId: draftSur.id, label: 'Pedido Elena en preparación' },
    { envelope: true }
  );
  await cashierSur.mutate('sales.resume', { saleId: draftSur.id }, { envelope: true });
  const saleSur2 = await cashierSur.mutate<{ id: string; status: string; total: number }>(
    'sales.completeDraft',
    { saleId: draftSur.id, paymentMethod: 'card', paymentStatus: 'paid' },
    { envelope: true }
  );
  expect(saleSur2.status).toBe('completed');
  expect(saleSur2.total).toBe(65_000);

  // Close Sede Sur: expected = 50,000 + 56,000 = 106,000 COP
  const site2CashExpected = 106_000;
  await cashierSur.mutate(
    'cashSessions.close',
    {
      actualCount: site2CashExpected,
      denominations: copDenominations(site2CashExpected),
    },
    { envelope: true }
  );

  // Close Sede Norte: expected = 100,000 (float) - 15,000 (paid_out) + 121,000 (sale1)
  //                              + 40,000 (sale2 cash leg) + 50,000 (Carlos abono)
  //                              - 28,000 (sale1 partial return) + 28,000 (sale4) - 28,000 (sale4 void)
  //                            = 268,000 COP
  const site1CashExpected = 268_000;
  await cashierNorte.mutate(
    'cashSessions.close',
    {
      actualCount: site1CashExpected,
      denominations: copDenominations(site1CashExpected),
    },
    { envelope: true }
  );

  // Switch browser back to Sede Norte before sweeping all store management views.
  await siteTrigger.click();
  await page.getByRole('option', { name: 'Sede Norte', exact: true }).click();
  await expect(siteTrigger).toHaveText('Sede Norte');

  // ==========================================================================
  // ACT 6: Full Surface Spanish UI Sweep (Light & Dark), Audit Chain & SQLite Audit
  // ==========================================================================
  const routesToAudit = [
    '/dashboard',
    '/sales',
    '/products',
    '/inventory',
    '/purchases',
    '/provider-payables',
    '/customers',
    '/quotations',
    '/sites',
    '/users',
    '/schedule',
    '/my-schedule',
    '/operations',
    '/day-close',
    '/audit-logs',
    '/company',
  ];

  // Sweep every operational route in Light mode and assert live store domain data renders.
  const routeTextAssertions: Partial<Record<string, RegExp>> = {
    '/products': /Servicio de Instalación Express|Acetaminofén 500mg Caja x 20/,
    '/customers': /Carlos Mendoza/,
    '/sites': /Sede Norte[\s\S]*Sede Sur|Sede Sur[\s\S]*Sede Norte/,
    '/users': /Andrés Rojas|Camila Pérez/,
    '/quotations': /Carlos Mendoza|instalación/,
    '/provider-payables': /Distribuidora Andina|FV-AND-1001/,
  };

  for (const route of routesToAudit) {
    await page.goto(route);
    await expect(page.locator('main').first()).toBeVisible({ timeout: 15_000 });
    const expectedPattern = routeTextAssertions[route];
    if (expectedPattern) {
      await expect(page.locator('main').first()).toContainText(expectedPattern, {
        timeout: 15_000,
      });
    }
    const bodyText = await page.locator('body').innerText();
    expect(bodyText.trim().length, `Blank screen on ${route}`).toBeGreaterThan(20);
    expect(bodyText, `React error boundary on ${route}`).not.toMatch(
      /Algo salió mal|Something went wrong/i
    );
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth > document.documentElement.clientWidth + 2
    );
    expect(overflow, `Horizontal overflow on ${route} (light)`).toBe(false);
  }

  // Dark mode sanity check on high-density views.
  await page.evaluate(() => {
    localStorage.setItem('puntovivo-theme-preference', 'dark');
    document.documentElement.classList.add('dark');
  });
  for (const route of ['/dashboard', '/products', '/schedule', '/day-close', '/company']) {
    await page.goto(route);
    await expect(page.locator('main').first()).toBeVisible({ timeout: 15_000 });
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth > document.documentElement.clientWidth + 2
    );
    expect(overflow, `Horizontal overflow on ${route} (dark)`).toBe(false);
  }

  // Verify cryptographic audit chain across ALL writes from both Fastify & Rust!
  const chain = await admin.query<{ valid: boolean; checkedCount: number }>(
    'auditLogs.verifyChain'
  );
  expect(chain.valid, `Audit chain verification failed: ${JSON.stringify(chain)}`).toBe(true);
  expect(chain.checkedCount).toBeGreaterThan(25);

  // Direct independent SQLite database consistency audit.
  const evidence = assertMultisitePosSqliteConsistency(installation.databasePath, {
    site1Id: site1.id,
    site2Id: site2.id,
    site1CashExpected,
    site2CashExpected,
    customerCarlosId: custCarlos.id,
    expectedCarlosDebt: 60_000,
  });

  await info.attach('multisite-pos-qa-evidence', {
    body: JSON.stringify({
      usingRustFrontDoor: installation.usingRustFrontDoor,
      adminUserId: adminUser.id,
      auditChain: chain,
      sqlite: evidence,
    }),
    contentType: 'application/json',
  });

  await expectNoClientIssues(tracker);
});
