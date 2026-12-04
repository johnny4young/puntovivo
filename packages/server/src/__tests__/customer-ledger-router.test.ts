/**
 * `customerLedger.*` tRPC router coverage.
 *
 * Pins the contract that the schema scaffold (commit e4a1294) shipped
 * but never tested directly: `list`, `getBalance`, `addPayment`,
 * `addAdjustment`. Also covers the new `creditLimit` field on
 * `customers.create` / `customers.update` (this change) so the
 * persistence layer + Zod input round-trip both sides of the V5
 * "Cuenta corriente" UI panel.
 *
 * Multi-tenant invariant: every procedure scopes by `ctx.tenantId`
 * and re-validates the customerId belongs to the caller's tenant.
 * Cross-tenant attempts must throw `CUSTOMER_NOT_FOUND`.
 *
 * Role gates:
 * - getBalance                     → cashier + manager + admin
 * - list / addPayment              → manager + admin
 * - addAdjustment                  → admin only
 *
 * Both writes are critical commands, so every mutating call needs a registered
 * device plus a command envelope. Devices claim an activeUserId, so each role
 * carries its own; a shared one would be rejected as `different_user` rather
 * than reaching the assertion under test.
 */
import { randomUUID } from 'node:crypto';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { and, desc, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashMovements,
  cashSessions,
  customers,
  customerLedgerEntries,
  sites,
  tenants,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { registerDevice } from '../services/devices/devicesService.js';
import {
  COMMAND_ENVELOPE_HEADER,
  DEVICE_ID_HEADER,
  type CommandEnvelope,
} from '../trpc/schemas/envelope.js';

let server: PuntovivoServer;
let tenantId: string;
let primarySiteId: string;
let adminUserId: string;
let managerUserId: string;
let cashierUserId: string;
let foreignTenantId: string;
let foreignCustomerId: string;
const deviceIdByUserId = new Map<string, string>();

function createCallerContext(overrides: {
  userId: string;
  role: 'admin' | 'manager' | 'cashier' | 'viewer';
  email: string;
  tenantOverride?: string;
  /** Replay the exact same envelope, to exercise the idempotency path. */
  envelope?: CommandEnvelope;
  /** Drop the envelope header, to prove the procedure demands one. */
  omitEnvelope?: boolean;
  /** Drop the device header, to prove the procedure demands one. */
  omitDevice?: boolean;
}): Context {
  const db = getDatabase();
  const effectiveTenant = overrides.tenantOverride ?? tenantId;
  // A fresh envelope per context: two calls that must both land (rather than
  // deduplicate) each get their own idempotency key, exactly as the client
  // mints one per logical input.
  const envelope: CommandEnvelope = {
    operationId: randomUUID(),
    idempotencyKey: randomUUID(),
    clientCreatedAt: new Date().toISOString(),
  };
  const deviceId = overrides.omitDevice ? undefined : deviceIdByUserId.get(overrides.userId);
  const headers: Record<string, string> = {
    ...(deviceId ? { [DEVICE_ID_HEADER]: deviceId } : {}),
    ...(overrides.omitEnvelope
      ? {}
      : { [COMMAND_ENVELOPE_HEADER]: JSON.stringify(overrides.envelope ?? envelope) }),
  };
  return {
    req: {
      server: server.app,
      headers,
      user: {
        userId: overrides.userId,
        email: overrides.email,
        role: overrides.role,
        tenantId: effectiveTenant,
      },
      jwtVerify: async () => {},
    } as unknown as Context['req'],
    res: {} as Context['res'],
    db,
    user: {
      id: overrides.userId,
      email: overrides.email,
      role: overrides.role,
      tenantId: effectiveTenant,
    },
    tenantId: effectiveTenant,
    siteId: primarySiteId,
  };
}

/** A caller with a freshly minted envelope, for one deliberate write. */
function adminCaller(envelope?: CommandEnvelope) {
  return appRouter.createCaller(
    createCallerContext({
      userId: adminUserId,
      role: 'admin',
      email: 'admin@localhost',
      ...(envelope ? { envelope } : {}),
    })
  );
}

async function seedCustomer(name: string, tenantOverride?: string): Promise<string> {
  const db = getDatabase();
  const id = nanoid();
  await db.insert(customers).values({
    id,
    tenantId: tenantOverride ?? tenantId,
    name,
  });
  return id;
}

describe('customerLedger.* router', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();

    const seededAdmin = await db
      .select()
      .from(users)
      .where(eq(users.email, 'admin@localhost'))
      .get();
    if (!seededAdmin) throw new Error('Expected seeded admin user');
    tenantId = seededAdmin.tenantId;
    adminUserId = seededAdmin.id;

    const mainSite = await db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!mainSite) throw new Error('Expected seeded site');
    primarySiteId = mainSite.id;

    // Manager + cashier users in the same tenant for the role-gate
    // assertions.
    managerUserId = nanoid();
    cashierUserId = nanoid();
    await db.insert(users).values([
      {
        id: managerUserId,
        tenantId,
        email: `manager-${managerUserId.slice(0, 6)}@localhost`,
        passwordHash: 'x',
        name: 'Manager',
        role: 'manager',
        isActive: true,
      },
      {
        id: cashierUserId,
        tenantId,
        email: `cashier-${cashierUserId.slice(0, 6)}@localhost`,
        passwordHash: 'x',
        name: 'Cashier',
        role: 'cashier',
        isActive: true,
      },
    ]);

    // A foreign tenant + customer for the cross-tenant isolation
    // assertions.
    foreignTenantId = nanoid();
    await db.insert(tenants).values({
      id: foreignTenantId,
      slug: `foreign-${foreignTenantId.slice(0, 6)}`,
      name: 'Foreign Tenant',
    });
    foreignCustomerId = await seedCustomer('Foreign Customer', foreignTenantId);

    for (const userId of [adminUserId, managerUserId, cashierUserId]) {
      const registration = await registerDevice(db, {
        tenantId,
        userId,
        kind: 'web',
        name: `ledger-test-${userId.slice(0, 6)}`,
      });
      deviceIdByUserId.set(userId, registration.deviceId);
    }
  });

  afterAll(async () => {
    await server.close();
  });

  beforeEach(async () => {
    // Keep ledger isolated per test so balance math is predictable.
    const db = getDatabase();
    await db.delete(customerLedgerEntries).where(eq(customerLedgerEntries.tenantId, tenantId));
  });

  // -------------------------------------------------------------------------
  // list
  // -------------------------------------------------------------------------

  describe('list', () => {
    it('returns rows in occurredAt DESC order, capped at the limit', async () => {
      const customerId = await seedCustomer('Cliente Lista');
      const db = getDatabase();
      // Three rows with explicit occurredAt so the ordering assertion is
      // deterministic.
      await db.insert(customerLedgerEntries).values([
        {
          id: nanoid(),
          tenantId,
          customerId,
          occurredAt: '2026-05-10T10:00:00.000Z',
          kind: 'sale',
          amount: 100,
        },
        {
          id: nanoid(),
          tenantId,
          customerId,
          occurredAt: '2026-05-15T10:00:00.000Z',
          kind: 'payment',
          amount: -50,
        },
        {
          id: nanoid(),
          tenantId,
          customerId,
          occurredAt: '2026-05-12T10:00:00.000Z',
          kind: 'adjustment',
          amount: 25,
        },
      ]);

      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const rows = await caller.customerLedger.list({ customerId, limit: 2 });
      expect(rows).toHaveLength(2);
      // Newest first.
      expect(rows[0]?.kind).toBe('payment');
      expect(rows[1]?.kind).toBe('adjustment');
    });

    it('returns an empty array for a customer with no entries', async () => {
      const customerId = await seedCustomer('Cliente Vacío');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const rows = await caller.customerLedger.list({ customerId });
      expect(rows).toEqual([]);
    });

    it('rejects cashier callers (manager+ only)', async () => {
      const customerId = await seedCustomer('Cliente Cash');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: cashierUserId,
          role: 'cashier',
          email: 'cashier@localhost',
        })
      );
      await expect(caller.customerLedger.list({ customerId })).rejects.toThrow(
        /FORBIDDEN|UNAUTHORIZED|forbidden|Only administrators/i
      );
    });

    it('does not leak rows from a foreign tenant', async () => {
      const db = getDatabase();
      // Insert a row under the foreign tenant.
      await db.insert(customerLedgerEntries).values({
        id: nanoid(),
        tenantId: foreignTenantId,
        customerId: foreignCustomerId,
        kind: 'sale',
        amount: 999,
      });
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      // Asking for the foreign customer's ledger from the caller's
      // tenant returns zero rows — the tenant filter holds even when
      // the customerId is real (in the foreign tenant).
      const rows = await caller.customerLedger.list({
        customerId: foreignCustomerId,
      });
      expect(rows).toEqual([]);
    });
  });

  // -------------------------------------------------------------------------
  // getBalance
  // -------------------------------------------------------------------------

  describe('getBalance', () => {
    it('returns the customer cupo with the balance, and 0 for another tenant', async () => {
      const customerId = await seedCustomer('Saldo Cupo');
      await getDatabase()
        .update(customers)
        .set({ creditLimit: 150_000 })
        .where(eq(customers.id, customerId));
      const caller = appRouter.createCaller(
        createCallerContext({ userId: cashierUserId, role: 'cashier', email: 'cashier@localhost' })
      );
      expect(await caller.customerLedger.getBalance({ customerId })).toEqual({
        balance: 0,
        creditLimit: 150_000,
      });
      expect(
        await caller.customerLedger.getBalance({ customerId: foreignCustomerId })
      ).toMatchObject({ creditLimit: 0 });
    });

    it('returns 0 for a customer with no entries', async () => {
      const customerId = await seedCustomer('Saldo Cero');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const result = await caller.customerLedger.getBalance({ customerId });
      expect(result.balance).toBe(0);
    });

    it('sums signed entries to the running balance', async () => {
      const customerId = await seedCustomer('Saldo Mixto');
      const db = getDatabase();
      await db.insert(customerLedgerEntries).values([
        { id: nanoid(), tenantId, customerId, kind: 'sale', amount: 1000 },
        { id: nanoid(), tenantId, customerId, kind: 'payment', amount: -300 },
        { id: nanoid(), tenantId, customerId, kind: 'adjustment', amount: 50 },
      ]);
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const result = await caller.customerLedger.getBalance({ customerId });
      expect(result.balance).toBe(750);
    });

    it('lets a cashier read the balance a credit sale projects against', async () => {
      const customerId = await seedCustomer('Saldo Cajero');
      await getDatabase()
        .insert(customerLedgerEntries)
        .values({ id: nanoid(), tenantId, customerId, kind: 'sale', amount: 400 });
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: cashierUserId,
          role: 'cashier',
          email: 'cashier@localhost',
        })
      );
      expect((await caller.customerLedger.getBalance({ customerId })).balance).toBe(400);
      expect(
        (await caller.customerLedger.getBalance({ customerId: foreignCustomerId })).balance
      ).toBe(0);
    });
  });

  // -------------------------------------------------------------------------
  // addPayment
  // -------------------------------------------------------------------------

  describe('addPayment', () => {
    it('inserts a negative-signed payment row + returns the id', async () => {
      const customerId = await seedCustomer('Pagador');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const result = await caller.customerLedger.addPayment({
        customerId,
        amount: 250,
        note: 'Abono efectivo',
      });
      expect(result.id).toBeDefined();
      const db = getDatabase();
      const [row] = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.id, result.id))
        .limit(1);
      expect(row).toBeDefined();
      expect(row?.kind).toBe('payment');
      expect(row?.amount).toBe(-250);
      expect(row?.note).toBe('Abono efectivo');
      expect(row?.createdBy).toBe(adminUserId);
    });

    it('stores the payment rounded to two decimals', async () => {
      // The input schema accepts any positive finite number, and the balance
      // is a SUM over these rows, so an unrounded entry is not a display
      // artifact a later round can absorb - it compounds into every balance
      // read from then on, including the credit-limit decision.
      const customerId = await seedCustomer('Pagador Residuo');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const result = await caller.customerLedger.addPayment({ customerId, amount: 10.005 });
      const db = getDatabase();
      const [row] = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.id, result.id))
        .limit(1);
      expect(row?.amount).toBe(-10.01);
    });

    it('rejects payments that round to zero without persisting a ledger entry', async () => {
      const customerId = await seedCustomer('Sub-cent payment');
      for (const amount of [Number.MIN_VALUE, 0.001, 0.0049]) {
        await expect(
          adminCaller().customerLedger.addPayment({ customerId, amount })
        ).rejects.toMatchObject({ code: 'BAD_REQUEST', message: 'CUSTOMER_LEDGER_INVALID_AMOUNT' });
      }
      expect(await adminCaller().customerLedger.list({ customerId })).toEqual([]);
      const result = await adminCaller().customerLedger.addPayment({ customerId, amount: 0.005 });
      expect(await adminCaller().customerLedger.list({ customerId })).toEqual([
        expect.objectContaining({ id: result.id, amount: -0.01 }),
      ]);
    });

    it('normalizes a positive input even when the caller sends a negative number', async () => {
      // The Zod refinement rejects non-positive amounts BEFORE the
      // handler runs, so the safe behavior is "always rejects ≤ 0".
      const customerId = await seedCustomer('Pagador Negativo');
      // A caller per attempt: the two payloads differ, so replaying one
      // envelope across both would be an IDEMPOTENCY_KEY_CONFLICT rather than
      // the validation error under test.
      await expect(
        adminCaller().customerLedger.addPayment({ customerId, amount: -100 })
      ).rejects.toThrow(/positive/i);
      await expect(
        adminCaller().customerLedger.addPayment({ customerId, amount: 0 })
      ).rejects.toThrow(/positive/i);
    });

    it('rejects a customerId from a foreign tenant', async () => {
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      await expect(
        caller.customerLedger.addPayment({
          customerId: foreignCustomerId,
          amount: 100,
        })
      ).rejects.toThrow(/CUSTOMER_NOT_FOUND|NOT_FOUND/i);
    });

    it('allows manager callers (manager+ gate)', async () => {
      const customerId = await seedCustomer('Pagador Manager');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: managerUserId,
          role: 'manager',
          email: 'manager@localhost',
        })
      );
      const result = await caller.customerLedger.addPayment({
        customerId,
        amount: 100,
      });
      expect(result.id).toBeDefined();
    });

    it('rejects cashier callers', async () => {
      const customerId = await seedCustomer('Pagador Cashier');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: cashierUserId,
          role: 'cashier',
          email: 'cashier@localhost',
        })
      );
      await expect(caller.customerLedger.addPayment({ customerId, amount: 100 })).rejects.toThrow(
        /FORBIDDEN|UNAUTHORIZED|forbidden|Only administrators/i
      );
    });
  });

  // -------------------------------------------------------------------------
  // addTillPayment
  // -------------------------------------------------------------------------

  describe('addTillPayment', () => {
    function cashierCaller() {
      return appRouter.createCaller(
        createCallerContext({ userId: cashierUserId, role: 'cashier', email: 'cashier@localhost' })
      );
    }

    async function openSession(cashierId = cashierUserId, openingFloat = 50_000) {
      const db = getDatabase();
      const now = new Date().toISOString();
      const id = nanoid();
      await db.insert(cashSessions).values({
        id,
        tenantId,
        siteId: primarySiteId,
        cashierId,
        registerName: `Caja ${nanoid(4)}`,
        openingFloat,
        openingCountDenominations: [],
        expectedBalance: openingFloat,
        status: 'open',
        openedAt: now,
        createdAt: now,
        updatedAt: now,
      });
      return id;
    }

    async function seedDebt(customerId: string, amount: number) {
      await getDatabase().insert(customerLedgerEntries).values({
        id: nanoid(),
        tenantId,
        customerId,
        kind: 'sale',
        amount,
      });
    }

    beforeEach(async () => {
      const db = getDatabase();
      await db.delete(cashMovements).where(eq(cashMovements.tenantId, tenantId));
      await db.delete(cashSessions).where(eq(cashSessions.tenantId, tenantId));
    });

    it('pays the debt down and puts the cash in the open drawer in one write', async () => {
      const customerId = await seedCustomer('Carmen Abono');
      await seedDebt(customerId, 84_300);
      const sessionId = await openSession();

      const result = await cashierCaller().customerLedger.addTillPayment({
        customerId,
        amount: 30_000,
        note: 'semana',
      });
      expect(result.balance).toBe(54_300);

      const db = getDatabase();
      const entry = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.id, result.ledgerEntryId))
        .get();
      expect(entry).toMatchObject({ kind: 'payment', amount: -30_000, note: 'semana' });

      expect(result.movementId).not.toBeNull();
      expect(result.residualEntryId).toBeNull();
      const movementId = result.movementId ?? '';
      const movement = await db
        .select()
        .from(cashMovements)
        .where(eq(cashMovements.id, movementId))
        .get();
      expect(movement).toMatchObject({
        sessionId,
        type: 'paid_in',
        amount: 30_000,
        referenceId: result.ledgerEntryId,
        note: 'Carmen Abono · semana',
      });
      const session = await db
        .select({ expectedBalance: cashSessions.expectedBalance })
        .from(cashSessions)
        .where(eq(cashSessions.id, sessionId))
        .get();
      expect(session?.expectedBalance).toBe(80_000);

      const audit = await db
        .select()
        .from(auditLogs)
        .where(eq(auditLogs.resourceId, movementId))
        .get();
      expect(audit?.action).toBe('cash_session.movement');
      expect(audit?.metadata).toMatchObject({ customerId, ledgerEntryId: result.ledgerEntryId });

      const balance = await cashierCaller().customerLedger.getBalance({ customerId });
      expect(balance.balance).toBe(54_300);
    });

    it('refuses more than the customer owes and writes nothing', async () => {
      const customerId = await seedCustomer('Carmen Excede');
      await seedDebt(customerId, 10_000);
      await openSession();

      await expect(
        cashierCaller().customerLedger.addTillPayment({ customerId, amount: 10_001 })
      ).rejects.toMatchObject({
        cause: { errorCode: 'CUSTOMER_TILL_PAYMENT_EXCEEDS_BALANCE' },
      });
      const db = getDatabase();
      const movements = await db
        .select()
        .from(cashMovements)
        .where(eq(cashMovements.tenantId, tenantId));
      expect(movements).toEqual([]);
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(entries).toHaveLength(1);
    });

    it('settles a whole fractional balance with whole cash plus an audited residual', async () => {
      const customerId = await seedCustomer('Carmen Fraccion');
      await seedDebt(customerId, 4_999.4);
      const sessionId = await openSession();

      const result = await cashierCaller().customerLedger.addTillPayment({
        customerId,
        amount: 4_999.4,
      });
      expect(result.balance).toBe(0);
      expect(result.residualEntryId).not.toBeNull();

      const db = getDatabase();
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(entries.find(row => row.id === result.ledgerEntryId)).toMatchObject({
        kind: 'payment',
        amount: -4_999,
      });
      expect(entries.find(row => row.id === result.residualEntryId)).toMatchObject({
        kind: 'adjustment',
        amount: -0.4,
      });
      const movement = await db
        .select()
        .from(cashMovements)
        .where(eq(cashMovements.id, result.movementId ?? ''))
        .get();
      expect(movement).toMatchObject({ type: 'paid_in', amount: 4_999 });
      const session = await db
        .select({ expectedBalance: cashSessions.expectedBalance })
        .from(cashSessions)
        .where(eq(cashSessions.id, sessionId))
        .get();
      expect(session?.expectedBalance).toBe(54_999);
      const audit = await db
        .select()
        .from(auditLogs)
        .where(
          and(eq(auditLogs.resourceId, customerId), eq(auditLogs.action, 'customer.ledger.adjust'))
        )
        .get();
      expect(audit?.after).toMatchObject({
        ledgerEntryId: result.residualEntryId,
        amount: -0.4,
      });
      expect(audit?.metadata).toMatchObject({ source: 'till_payable_rounding' });
      expect((await cashierCaller().customerLedger.getBalance({ customerId })).balance).toBe(0);
    });

    it('takes the displayed whole unit when a half-unit residual rounds up', async () => {
      const customerId = await seedCustomer('Carmen Medio');
      await seedDebt(customerId, 0.5);
      const sessionId = await openSession();

      const result = await cashierCaller().customerLedger.addTillPayment({
        customerId,
        amount: 0.5,
      });
      expect(result.balance).toBe(0);
      const db = getDatabase();
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(entries.find(row => row.id === result.ledgerEntryId)).toMatchObject({
        kind: 'payment',
        amount: -1,
      });
      expect(entries.find(row => row.id === result.residualEntryId)).toMatchObject({
        kind: 'adjustment',
        amount: 0.5,
      });
      const session = await db
        .select({ expectedBalance: cashSessions.expectedBalance })
        .from(cashSessions)
        .where(eq(cashSessions.id, sessionId))
        .get();
      expect(session?.expectedBalance).toBe(50_001);
      expect((await cashierCaller().customerLedger.getBalance({ customerId })).balance).toBe(0);
    });

    it('closes a residual below half a payable unit without moving the drawer', async () => {
      const customerId = await seedCustomer('Carmen Residuo');
      await seedDebt(customerId, 0.4);
      const sessionId = await openSession();

      const result = await cashierCaller().customerLedger.addTillPayment({
        customerId,
        amount: 0.4,
      });
      expect(result).toMatchObject({ movementId: null, balance: 0 });
      expect(result.ledgerEntryId).toBe(result.residualEntryId);

      const db = getDatabase();
      const movements = await db
        .select()
        .from(cashMovements)
        .where(eq(cashMovements.sessionId, sessionId));
      expect(movements).toEqual([]);
      const session = await db
        .select({ expectedBalance: cashSessions.expectedBalance })
        .from(cashSessions)
        .where(eq(cashSessions.id, sessionId))
        .get();
      expect(session?.expectedBalance).toBe(50_000);
      expect((await cashierCaller().customerLedger.getBalance({ customerId })).balance).toBe(0);
    });

    it('still refuses a fractional amount that does not settle the whole balance', async () => {
      const customerId = await seedCustomer('Carmen Parcial');
      await seedDebt(customerId, 4_999.5);
      await openSession();

      await expect(
        cashierCaller().customerLedger.addTillPayment({ customerId, amount: 3_000.5 })
      ).rejects.toMatchObject({ cause: { errorCode: 'SALE_TENDER_NOT_PAYABLE_UNIT' } });
      const db = getDatabase();
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(entries).toHaveLength(1);
      expect(
        await db.select().from(cashMovements).where(eq(cashMovements.tenantId, tenantId))
      ).toEqual([]);
    });

    it('needs the caller to have an open register', async () => {
      const customerId = await seedCustomer('Carmen Sin Caja');
      await seedDebt(customerId, 10_000);
      await openSession(managerUserId);

      await expect(
        cashierCaller().customerLedger.addTillPayment({ customerId, amount: 5_000 })
      ).rejects.toMatchObject({ cause: { errorCode: 'CASH_SESSION_REQUIRED' } });
    });

    it('does not reach a customer of another tenant', async () => {
      await openSession();
      await expect(
        cashierCaller().customerLedger.addTillPayment({
          customerId: foreignCustomerId,
          amount: 5_000,
        })
      ).rejects.toMatchObject({ code: 'NOT_FOUND' });
    });

    it('rejects viewers', async () => {
      const customerId = await seedCustomer('Carmen Visor');
      const viewer = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'viewer',
          email: 'viewer@localhost',
          omitDevice: true,
          omitEnvelope: true,
        })
      );
      await expect(
        viewer.customerLedger.addTillPayment({ customerId, amount: 5_000 })
      ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    });
  });

  // -------------------------------------------------------------------------
  // addPayment in cash: same payable-unit rule as the register abono
  // -------------------------------------------------------------------------

  describe('addPayment cash payable unit', () => {
    async function openAdminSession() {
      const id = nanoid();
      await getDatabase()
        .insert(cashSessions)
        .values({
          id,
          tenantId,
          siteId: primarySiteId,
          cashierId: adminUserId,
          registerName: `Caja ${nanoid(4)}`,
          openingFloat: 50_000,
          openingCountDenominations: [],
          expectedBalance: 50_000,
          status: 'open',
        });
      return id;
    }

    async function seedDebt(customerId: string, amount: number) {
      await getDatabase().insert(customerLedgerEntries).values({
        id: nanoid(),
        tenantId,
        customerId,
        kind: 'sale',
        amount,
      });
    }

    async function clearDrawers() {
      const db = getDatabase();
      await db.delete(cashMovements).where(eq(cashMovements.tenantId, tenantId));
      await db.delete(cashSessions).where(eq(cashSessions.tenantId, tenantId));
    }

    // The admin's open drawer would otherwise capture later suites' cash abonos.
    beforeEach(clearDrawers);
    afterEach(clearDrawers);

    it('refuses a fractional cash abono that does not settle the balance and writes nothing', async () => {
      const customerId = await seedCustomer('Cartera Parcial');
      await seedDebt(customerId, 4_999.5);
      const sessionId = await openAdminSession();

      await expect(
        adminCaller().customerLedger.addPayment({
          customerId,
          amount: 3_000.5,
          paymentMethod: 'cash',
        })
      ).rejects.toMatchObject({ cause: { errorCode: 'SALE_TENDER_NOT_PAYABLE_UNIT' } });

      const db = getDatabase();
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(entries).toHaveLength(1);
      expect(
        await db.select().from(cashMovements).where(eq(cashMovements.sessionId, sessionId))
      ).toEqual([]);
    });

    it('settles a whole fractional balance with whole cash plus an audited residual', async () => {
      const customerId = await seedCustomer('Cartera Fraccion');
      await seedDebt(customerId, 4_999.4);
      const sessionId = await openAdminSession();

      const result = await adminCaller().customerLedger.addPayment({
        customerId,
        amount: 4_999.4,
        paymentMethod: 'cash',
      });

      const db = getDatabase();
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      const payment = entries.find(row => row.kind === 'payment');
      const residual = entries.find(row => row.kind === 'adjustment');
      expect(payment).toMatchObject({ id: result.id, amount: -4_999 });
      expect(residual).toMatchObject({ amount: -0.4 });
      const movements = await db
        .select()
        .from(cashMovements)
        .where(eq(cashMovements.sessionId, sessionId));
      expect(movements).toEqual([
        expect.objectContaining({ type: 'paid_in', amount: 4_999, referenceId: result.id }),
      ]);
      const session = await db
        .select({ expectedBalance: cashSessions.expectedBalance })
        .from(cashSessions)
        .where(eq(cashSessions.id, sessionId))
        .get();
      expect(session?.expectedBalance).toBe(54_999);
      const audit = await db
        .select()
        .from(auditLogs)
        .where(
          and(eq(auditLogs.resourceId, customerId), eq(auditLogs.action, 'customer.ledger.adjust'))
        )
        .get();
      expect(audit?.after).toMatchObject({ ledgerEntryId: residual?.id, amount: -0.4 });
      expect(audit?.metadata).toMatchObject({
        source: 'ledger_payable_rounding',
        cashSessionId: sessionId,
        paymentEntryId: result.id,
      });
      expect((await adminCaller().customerLedger.getBalance({ customerId })).balance).toBe(0);
    });

    it('applies the rule to cash recorded without an open drawer', async () => {
      const customerId = await seedCustomer('Cartera Sin Caja');
      await seedDebt(customerId, 10_000);

      await expect(
        adminCaller().customerLedger.addPayment({
          customerId,
          amount: 2_500.25,
          paymentMethod: 'cash',
        })
      ).rejects.toMatchObject({ cause: { errorCode: 'SALE_TENDER_NOT_PAYABLE_UNIT' } });
    });

    it('keeps cents on non-cash abonos', async () => {
      const customerId = await seedCustomer('Cartera Transferencia');
      await seedDebt(customerId, 10_000);
      const sessionId = await openAdminSession();

      for (const paymentMethod of ['transfer', 'card', undefined] as const) {
        await adminCaller().customerLedger.addPayment({
          customerId,
          amount: 1_000.25,
          paymentMethod,
        });
      }

      const db = getDatabase();
      const entries = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(entries.filter(row => row.kind === 'payment').map(row => row.amount)).toEqual([
        -1_000.25, -1_000.25, -1_000.25,
      ]);
      expect(entries.some(row => row.kind === 'adjustment')).toBe(false);
      expect(
        await db.select().from(cashMovements).where(eq(cashMovements.sessionId, sessionId))
      ).toEqual([]);
    });
  });

  // -------------------------------------------------------------------------
  // addAdjustment
  // -------------------------------------------------------------------------

  describe('addAdjustment', () => {
    it('stores the adjustment rounded to two decimals', async () => {
      const db = getDatabase();
      await db
        .update(tenants)
        .set({ defaultCurrencyCode: 'USD' })
        .where(eq(tenants.id, tenantId))
        .run();
      try {
        const customerId = await seedCustomer('Ajuste Residuo');
        const caller = appRouter.createCaller(
          createCallerContext({
            userId: adminUserId,
            role: 'admin',
            email: 'admin@localhost',
          })
        );
        const result = await caller.customerLedger.addAdjustment({
          customerId,
          amount: -3.334,
          note: 'Ajuste con residuo',
        });
        const [row] = await db
          .select()
          .from(customerLedgerEntries)
          .where(eq(customerLedgerEntries.id, result.id))
          .limit(1);
        expect(row?.amount).toBe(-3.33);
      } finally {
        await db
          .update(tenants)
          .set({ defaultCurrencyCode: 'COP' })
          .where(eq(tenants.id, tenantId))
          .run();
      }
    });

    it('accepts both signs and stores the amount as-is', async () => {
      const customerId = await seedCustomer('Ajuste Dual');
      // Two deliberate, different writes: each needs its own envelope, the
      // same way the client mints one per logical input.
      const positive = await adminCaller().customerLedger.addAdjustment({
        customerId,
        amount: 75,
        note: 'Saldo anterior',
      });
      const negative = await adminCaller().customerLedger.addAdjustment({
        customerId,
        amount: -40,
        note: 'Devolución producto fuera de plazo',
      });
      const db = getDatabase();
      const rows = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId))
        .orderBy(desc(customerLedgerEntries.createdAt));
      expect(rows.find(r => r.id === positive.id)?.amount).toBe(75);
      expect(rows.find(r => r.id === negative.id)?.amount).toBe(-40);
    });

    it('rejects an empty note', async () => {
      const customerId = await seedCustomer('Sin Nota');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      await expect(
        caller.customerLedger.addAdjustment({
          customerId,
          amount: 100,
          note: '',
        })
      ).rejects.toThrow(/note/i);
    });

    it('rejects signed adjustments that round to zero and preserves half-cent signs', async () => {
      const db = getDatabase();
      await db
        .update(tenants)
        .set({ defaultCurrencyCode: 'USD' })
        .where(eq(tenants.id, tenantId))
        .run();
      try {
        const customerId = await seedCustomer('Sub-cent adjustment');
        for (const amount of [0.001, -0.001, 0.0049, -0.0049]) {
          await expect(
            adminCaller().customerLedger.addAdjustment({
              customerId,
              amount,
              note: 'Reconciliation',
            })
          ).rejects.toMatchObject({
            code: 'BAD_REQUEST',
            message: 'CUSTOMER_LEDGER_INVALID_AMOUNT',
          });
        }
        expect(await adminCaller().customerLedger.list({ customerId })).toEqual([]);
        for (const amount of [0.005, -0.005]) {
          await adminCaller().customerLedger.addAdjustment({
            customerId,
            amount,
            note: 'Reconciliation',
          });
        }
        expect(
          (await adminCaller().customerLedger.list({ customerId })).map(row => row.amount).sort()
        ).toEqual([-0.01, 0.01]);
      } finally {
        await db
          .update(tenants)
          .set({ defaultCurrencyCode: 'COP' })
          .where(eq(tenants.id, tenantId))
          .run();
      }
    });

    it('rejects a zero amount', async () => {
      const customerId = await seedCustomer('Ajuste Cero');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      await expect(
        caller.customerLedger.addAdjustment({
          customerId,
          amount: 0,
          note: 'No-op adjustment',
        })
      ).rejects.toThrow(/non-zero/i);
    });

    it('rejects manager callers (admin-only gate)', async () => {
      const customerId = await seedCustomer('Ajuste Manager');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: managerUserId,
          role: 'manager',
          email: 'manager@localhost',
        })
      );
      await expect(
        caller.customerLedger.addAdjustment({
          customerId,
          amount: 100,
          note: 'Test',
        })
      ).rejects.toThrow(/FORBIDDEN|UNAUTHORIZED|forbidden|Only administrators/i);
    });

    it('rejects a customerId from a foreign tenant', async () => {
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      await expect(
        caller.customerLedger.addAdjustment({
          customerId: foreignCustomerId,
          amount: 100,
          note: 'cross-tenant probe',
        })
      ).rejects.toThrow(/CUSTOMER_NOT_FOUND|NOT_FOUND/i);
    });
  });

  // -------------------------------------------------------------------------
  // customers.{create,update} — creditLimit round-trip ()
  // -------------------------------------------------------------------------

  describe('creditLimit on customers.{create,update}', () => {
    it('accepts and persists a zero creditLimit on create (default sentinel)', async () => {
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const created = await caller.customers.create({
        name: 'Cliente Sin Cupo',
        isActive: true,
      });
      expect((created as { creditLimit: number }).creditLimit).toBe(0);
    });

    it('persists a positive creditLimit through create', async () => {
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const created = await caller.customers.create({
        name: 'Cliente Con Cupo',
        creditLimit: 500_000,
        isActive: true,
      });
      expect((created as { creditLimit: number }).creditLimit).toBe(500_000);
    });

    it('updates the creditLimit via customers.update', async () => {
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      const created = await caller.customers.create({
        name: 'Cliente A Editar',
        isActive: true,
      });
      const updated = await caller.customers.update({
        id: (created as { id: string }).id,
        version: (created as { version: number }).version,
        creditLimit: 150_000,
      });
      expect((updated as { creditLimit: number }).creditLimit).toBe(150_000);

      // Setting back to 0 (sentinel for "no limit") must also work — the
      // first update bumped the optimistic version, so reuse the returned one.
      const cleared = await caller.customers.update({
        id: (created as { id: string }).id,
        version: (updated as { version: number }).version,
        creditLimit: 0,
      });
      expect((cleared as { creditLimit: number }).creditLimit).toBe(0);
    });

    it('rejects a negative creditLimit at the Zod input layer', async () => {
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
        })
      );
      await expect(
        caller.customers.create({
          name: 'Cliente Cupo Inválido',
          creditLimit: -100,
          isActive: true,
        })
      ).rejects.toThrow(/creditLimit|nonnegative|greater/i);
    });
  });
  // -------------------------------------------------------------------------
  // command envelope
  // -------------------------------------------------------------------------

  describe('command envelope', () => {
    /**
     * The write path the operator actually drives is a modal whose confirm
     * button sits OUTSIDE the form (the modal renders its footer as a sibling
     * of the body), so a submit event dispatched at the form -- what Enter
     * does -- never consults the button's disabled state. The client-side
     * guard closes that on the one machine that has it. The envelope is what
     * closes it for every other caller: a second delivery of the same logical
     * payment collapses onto the first write instead of halving the
     * customer's debt again.
     */
    it('replaying one envelope writes a single payment row', async () => {
      const customerId = await seedCustomer('Cliente Reintento');
      const envelope: CommandEnvelope = {
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      };

      const first = await adminCaller(envelope).customerLedger.addPayment({
        customerId,
        amount: 500,
      });
      const replay = await adminCaller(envelope).customerLedger.addPayment({
        customerId,
        amount: 500,
      });

      // The replay is served from the idempotency record, so it reports the
      // same entry rather than creating a second one.
      expect(replay).toEqual(first);

      const db = getDatabase();
      const rows = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(rows).toHaveLength(1);
      expect(rows[0]?.amount).toBe(-500);

      const balance = await adminCaller().customerLedger.getBalance({ customerId });
      expect(balance.balance).toBe(-500);
    });

    it('replaying one envelope writes a single adjustment row', async () => {
      const customerId = await seedCustomer('Cliente Ajuste Reintento');
      const envelope: CommandEnvelope = {
        operationId: randomUUID(),
        idempotencyKey: randomUUID(),
        clientCreatedAt: new Date().toISOString(),
      };
      const input = { customerId, amount: 120, note: 'Saldo inicial' };

      const first = await adminCaller(envelope).customerLedger.addAdjustment(input);
      const replay = await adminCaller(envelope).customerLedger.addAdjustment(input);
      expect(replay).toEqual(first);

      const db = getDatabase();
      const rows = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(rows).toHaveLength(1);
    });

    it('refuses a write with no envelope at all', async () => {
      // Pins the decorator itself. Reverting either procedure to a bare role
      // guard makes this pass silently, which is exactly the regression this
      // assertion exists to catch.
      const customerId = await seedCustomer('Cliente Sin Sobre');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
          omitEnvelope: true,
        })
      );
      await expect(
        caller.customerLedger.addPayment({ customerId, amount: 10 })
      ).rejects.toMatchObject({ code: 'BAD_REQUEST' });
      await expect(
        caller.customerLedger.addAdjustment({ customerId, amount: 10, note: 'x' })
      ).rejects.toMatchObject({ code: 'BAD_REQUEST' });

      const db = getDatabase();
      const rows = await db
        .select()
        .from(customerLedgerEntries)
        .where(eq(customerLedgerEntries.customerId, customerId));
      expect(rows).toHaveLength(0);
    });

    it('refuses a write from an unregistered device', async () => {
      const customerId = await seedCustomer('Cliente Sin Dispositivo');
      const caller = appRouter.createCaller(
        createCallerContext({
          userId: adminUserId,
          role: 'admin',
          email: 'admin@localhost',
          omitDevice: true,
        })
      );
      await expect(caller.customerLedger.addPayment({ customerId, amount: 10 })).rejects.toThrow(
        /x-device-id/i
      );
    });

    it('checks the role before the envelope, on both writes', async () => {
      // The documented ordering: guards chain BEFORE commandEnvelope, because
      // the envelope short-circuits on a cache hit without calling next(). A
      // cashier with no device must be refused for the ROLE, not merely for
      // the missing header -- otherwise registering a device would be enough
      // to reach an admin-only write's cached result.
      const customerId = await seedCustomer('Cliente Rol');
      const cashier = appRouter.createCaller(
        createCallerContext({
          userId: cashierUserId,
          role: 'cashier',
          email: 'cashier@localhost',
          omitDevice: true,
          omitEnvelope: true,
        })
      );
      await expect(
        cashier.customerLedger.addPayment({ customerId, amount: 10 })
      ).rejects.toMatchObject({ code: 'FORBIDDEN' });

      const manager = appRouter.createCaller(
        createCallerContext({
          userId: managerUserId,
          role: 'manager',
          email: 'manager@localhost',
          omitDevice: true,
          omitEnvelope: true,
        })
      );
      await expect(
        manager.customerLedger.addAdjustment({ customerId, amount: 10, note: 'x' })
      ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    });

    it('records a paid_in cash movement when addPayment uses cash with an open register, and skips drawer on transfer', async () => {
      const customerId = await seedCustomer('Cliente Abono Caja');
      const db = getDatabase();
      const sessionId = nanoid();
      db.insert(cashSessions)
        .values({
          id: sessionId,
          tenantId,
          siteId: primarySiteId,
          cashierId: adminUserId,
          registerName: 'Caja Abonos',
          status: 'open',
          openingFloat: 50000,
          expectedBalance: 50000,
          openingCountDenominations: [],
        })
        .run();

      await adminCaller().customerLedger.addPayment({
        customerId,
        amount: 20000,
        paymentMethod: 'cash',
        note: 'Abono efectivo',
      });
      await adminCaller().customerLedger.addPayment({
        customerId,
        amount: 15000,
        paymentMethod: 'transfer',
        note: 'Abono Nequi',
      });

      const movements = db
        .select()
        .from(cashMovements)
        .where(and(eq(cashMovements.tenantId, tenantId), eq(cashMovements.sessionId, sessionId)))
        .all();
      expect(movements).toHaveLength(1);
      expect(movements[0]).toMatchObject({
        type: 'paid_in',
        amount: 20000,
      });

      const balance = await adminCaller().customerLedger.getBalance({ customerId });
      expect(balance.balance).toBe(-35000);
    });
  });
});
