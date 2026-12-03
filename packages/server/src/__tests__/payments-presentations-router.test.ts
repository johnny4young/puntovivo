import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import { getDatabase } from '../db/index.js';
import { salePayments, sales, sites, users } from '../db/schema.js';
import { createServer, type PuntovivoServer } from '../index.js';
import type { Context } from '../trpc/context.js';
import { appRouter } from '../trpc/router.js';

let server: PuntovivoServer;
let tenantId: string;
let userId: string;
let siteId: string;
let destinationId: string;

type Role = 'admin' | 'manager' | 'cashier' | 'viewer';

function ctxFor(role: Role, tenant = tenantId): Context {
  const user = { id: userId, email: 'admin@localhost', role, tenantId: tenant };
  return {
    req: { server: server.app, headers: {}, user: { userId, ...user } } as never,
    res: {} as Context['res'],
    db: getDatabase(),
    user,
    tenantId: tenant,
    siteId,
  } as Context;
}

const as = (role: Role, tenant?: string) => appRouter.createCaller(ctxFor(role, tenant));

const errorCodeOf = (err: unknown) => (err as { cause?: { errorCode?: string } }).cause?.errorCode;

function show(amount = 30_000) {
  return as('cashier').payments.startPresentation({
    siteId,
    destinationId,
    amount,
    idempotencyKey: nanoid(),
  });
}

function transferSale(amount: number) {
  const now = new Date().toISOString();
  const saleId = nanoid();
  const salePaymentId = nanoid();
  const db = getDatabase();
  db.insert(sales)
    .values({
      id: saleId,
      tenantId,
      saleNumber: `PR-${nanoid(6)}`,
      status: 'draft',
      paymentStatus: 'pending',
      subtotal: amount,
      total: amount,
      createdBy: userId,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  db.insert(salePayments)
    .values({ id: salePaymentId, tenantId, saleId, method: 'transfer', amount, createdAt: now })
    .run();
  return { saleId, salePaymentId };
}

describe('payments presentation procedures', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const user = db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!user) throw new Error('Expected seeded administrator');
    tenantId = user.tenantId;
    userId = user.id;
    const site = db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!site) throw new Error('Expected active site');
    siteId = site.id;
    const destinations = await as('admin').transferDestinations.set({
      siteId,
      kind: 'nequi',
      account: '+57 310 555 0142',
    });
    destinationId = destinations[0]!.id;
  });

  afterAll(async () => {
    await server.close();
  });

  it('lets a cashier show, read and list a presentation of a configured destination', async () => {
    const presentation = await show();

    expect(presentation).toMatchObject({
      tenantId,
      siteId,
      amount: 30_000,
      status: 'presented',
      destination: { id: destinationId, kind: 'nequi' },
    });
    await expect(
      as('cashier').payments.presentation({ presentationId: presentation.id })
    ).resolves.toMatchObject({ id: presentation.id });
    const open = await as('cashier').payments.openPresentations({ siteId });
    expect(open.map(row => row.id)).toContain(presentation.id);
  });

  it('refuses viewers, and cashiers on the administrative close', async () => {
    const presentation = await show();
    const viewer = as('viewer');

    await expect(
      viewer.payments.startPresentation({
        siteId,
        destinationId,
        amount: 1_000,
        idempotencyKey: nanoid(),
      })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      viewer.payments.presentation({ presentationId: presentation.id })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(viewer.payments.openPresentations({ siteId })).rejects.toMatchObject({
      code: 'FORBIDDEN',
    });
    await expect(
      as('cashier').payments.closePresentation({ presentationId: presentation.id, note: 'x' })
    ).rejects.toMatchObject({ code: 'FORBIDDEN' });
    await expect(
      as('manager').payments.closePresentation({ presentationId: presentation.id, note: 'gone' })
    ).resolves.toMatchObject({ status: 'closed_admin' });
  });

  it('never reaches another tenant, site or destination', async () => {
    const presentation = await show();
    const outsider = as('admin', 'other-tenant');

    try {
      await outsider.payments.presentation({ presentationId: presentation.id });
      expect.unreachable();
    } catch (err) {
      expect(err).toMatchObject({ code: 'NOT_FOUND' });
      expect(errorCodeOf(err)).toBe('PAYMENT_PRESENTATION_NOT_FOUND');
    }
    await expect(
      outsider.payments.closePresentation({ presentationId: presentation.id, note: 'x' })
    ).rejects.toMatchObject({ code: 'NOT_FOUND' });
    await expect(
      as('cashier').payments.openPresentations({ siteId: 'site-of-someone-else' })
    ).rejects.toBeTruthy();
    try {
      await as('cashier').payments.startPresentation({
        siteId,
        destinationId: 'not-a-destination',
        amount: 1_000,
        idempotencyKey: nanoid(),
      });
      expect.unreachable();
    } catch (err) {
      expect(err).toMatchObject({ code: 'NOT_FOUND' });
      expect(errorCodeOf(err)).toBe('TRANSFER_DESTINATION_NOT_FOUND');
    }
  });

  it('links once, at the amount shown, and reports conflicts with stable codes', async () => {
    const presentation = await show(45_000);
    const sale = transferSale(45_000);
    const link = (amount: number, target = sale) =>
      as('cashier').payments.linkPresentation({
        presentationId: presentation.id,
        siteId,
        amount,
        saleId: target.saleId,
        salePaymentId: target.salePaymentId,
      });

    try {
      await link(44_000);
      expect.unreachable();
    } catch (err) {
      expect(err).toMatchObject({ code: 'CONFLICT' });
      expect(errorCodeOf(err)).toBe('PAYMENT_PRESENTATION_AMOUNT_MISMATCH');
    }
    await expect(link(45_000)).resolves.toMatchObject({ status: 'linked' });
    try {
      await link(45_000, transferSale(45_000));
      expect.unreachable();
    } catch (err) {
      expect(err).toMatchObject({ code: 'CONFLICT' });
      expect(errorCodeOf(err)).toBe('PAYMENT_PRESENTATION_UNAVAILABLE');
    }
    try {
      await as('manager').payments.closePresentation({
        presentationId: presentation.id,
        note: 'late',
      });
      expect.unreachable();
    } catch (err) {
      expect(errorCodeOf(err)).toBe('PAYMENT_PRESENTATION_LINKED');
    }
  });
});
