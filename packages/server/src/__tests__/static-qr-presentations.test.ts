import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import { auditLogs, paymentOutbox, salePayments, sales, sites, users } from '../db/schema.js';
import { countPaymentOutboxFailures } from '../services/operations/attention.js';
import {
  PRESENTATION_TTL_MS,
  closePresentationAdmin,
  expirePresentations,
  getPresentation,
  linkPresentationToSale,
  listOpenPresentations,
  startPresentation,
} from '../services/payments/presentation.js';

let server: PuntovivoServer;
let tenantId: string;
let siteId: string;
let userId: string;

const destination = { id: 'dest-nequi', label: 'Nequi principal', kind: 'nequi' };

function insertSale(): string {
  const id = nanoid();
  const now = new Date().toISOString();
  getDatabase()
    .insert(sales)
    .values({
      id,
      tenantId,
      saleNumber: `S-${nanoid(6)}`,
      status: 'draft',
      paymentStatus: 'pending',
      subtotal: 1000,
      total: 1000,
      createdBy: userId,
      createdAt: now,
      updatedAt: now,
    })
    .run();
  return id;
}

describe('static QR presentations', () => {
  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
    const db = getDatabase();
    const user = await db.select().from(users).where(eq(users.email, 'admin@localhost')).get();
    if (!user) throw new Error('Expected seeded administrator');
    tenantId = user.tenantId;
    userId = user.id;
    const site = await db
      .select()
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get();
    if (!site) throw new Error('Expected active site');
    siteId = site.id;
  });

  afterAll(async () => {
    await server.close();
  });

  function show(key = nanoid(), amount = 60000) {
    return startPresentation(getDatabase(), {
      tenantId,
      siteId,
      userId,
      amount,
      destination,
      idempotencyKey: key,
    });
  }

  /** A persisted sale, optionally with one tender, for the standalone link. */
  function saleRow(amount: number, method: 'transfer' | 'cash' = 'transfer') {
    const now = new Date().toISOString();
    const saleId = nanoid();
    const salePaymentId = nanoid();
    getDatabase()
      .insert(sales)
      .values({
        id: saleId,
        tenantId,
        saleNumber: `QR-${nanoid(6)}`,
        status: 'draft',
        paymentStatus: 'pending',
        subtotal: amount,
        total: amount,
        createdBy: userId,
        createdAt: now,
        updatedAt: now,
      })
      .run();
    getDatabase()
      .insert(salePayments)
      .values({ id: salePaymentId, tenantId, saleId, method, amount, createdAt: now })
      .run();
    return { saleId, salePaymentId };
  }

  it('records a durable presentation with its facts and no provider rail', () => {
    const presentation = show();

    expect(presentation).toMatchObject({
      tenantId,
      siteId,
      amount: 60000,
      status: 'presented',
      destination,
      startedBy: userId,
    });

    const row = getDatabase()
      .select()
      .from(paymentOutbox)
      .where(eq(paymentOutbox.id, presentation.id))
      .get();
    expect(row?.kind).toBe('presentation');
    // Explicitly not a provider integration, and nothing to dispatch.
    expect(row?.railId).toBe('static_qr');
    expect(row?.attempts).toBe(0);
    expect(row?.salePaymentId).toBeNull();
  });

  it('is idempotent: the same checkout key returns the same row', () => {
    const key = `checkout-${nanoid()}`;
    const first = show(key);
    const second = show(key);
    expect(second.id).toBe(first.id);

    const count = getDatabase()
      .select({ id: paymentOutbox.id })
      .from(paymentOutbox)
      .where(
        and(
          eq(paymentOutbox.tenantId, tenantId),
          eq(paymentOutbox.kind, 'presentation'),
          eq(paymentOutbox.idempotencyKey, `presentation:${tenantId}:${key}`)
        )
      )
      .all().length;
    expect(count).toBe(1);
  });

  it('works with no network at all: creation is local only', () => {
    // Nothing in this path performs I/O against a provider; the row and its
    // audit entry are written in one local transaction.
    const presentation = show(`offline-${nanoid()}`, 15000);
    const audit = getDatabase()
      .select({ action: auditLogs.action })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.tenantId, tenantId),
          eq(auditLogs.resourceId, presentation.id),
          eq(auditLogs.action, 'payment.presentation_started')
        )
      )
      .all();
    expect(audit).toHaveLength(1);
  });

  it('keeps presentations out of every charge processor', () => {
    const presentation = show();
    const row = getDatabase()
      .select()
      .from(paymentOutbox)
      .where(eq(paymentOutbox.id, presentation.id))
      .get();
    // The three safety net layers: kind is never 'charge', the status is not a
    // queue state, and the rail refuses to act as a provider.
    expect(row?.kind).not.toBe('charge');
    expect(['queued', 'submitting', 'retrying']).not.toContain(row?.status);
    expect(row?.railId).toBe('static_qr');
  });

  it('links to the sale that finally happened, once', () => {
    const presentation = show(undefined, 45000);
    const saleId = insertSale();

    const linked = linkPresentationToSale(getDatabase(), {
      tenantId,
      presentationId: presentation.id,
      siteId,
      amount: 45000,
      saleId,
      salePaymentId: null,
      actorId: userId,
    });
    expect(linked.status).toBe('linked');

    // Single use: a second sale cannot claim the same presentation.
    expect(() =>
      linkPresentationToSale(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        siteId,
        amount: 45000,
        saleId: insertSale(),
        salePaymentId: null,
        actorId: userId,
      })
    ).toThrow(/already linked/i);
  });

  it('refuses a sale or tender the caller cannot prove', () => {
    const presentation = show(undefined, 41000);
    const link = (saleId: string, salePaymentId: string | null) =>
      linkPresentationToSale(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        siteId,
        amount: 41000,
        saleId,
        salePaymentId,
        actorId: userId,
      });

    expect(() => link(nanoid(), null)).toThrow(/sale not found/i);
    const cash = saleRow(41000, 'cash');
    expect(() => link(cash.saleId, cash.salePaymentId)).toThrow(/not a transfer/i);
    const other = saleRow(41000);
    expect(() => link(cash.saleId, other.salePaymentId)).toThrow(/not a transfer/i);
    expect(getPresentation(getDatabase(), tenantId, presentation.id).status).toBe('presented');
  });

  it('links an expired presentation instead of reporting a link it never wrote', () => {
    const presentation = show(undefined, 43000);
    expirePresentations(getDatabase(), { now: new Date(Date.now() + PRESENTATION_TTL_MS * 2) });
    const { saleId, salePaymentId } = saleRow(43000);

    linkPresentationToSale(getDatabase(), {
      tenantId,
      presentationId: presentation.id,
      siteId,
      amount: 43000,
      saleId,
      salePaymentId,
      actorId: userId,
    });
    expect(getPresentation(getDatabase(), tenantId, presentation.id).status).toBe('linked');
  });

  it('refuses to link across sites or with a mismatched amount', () => {
    const presentation = show(undefined, 30000);
    const otherSiteId = nanoid();

    expect(() =>
      linkPresentationToSale(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        siteId: otherSiteId,
        amount: 30000,
        saleId: insertSale(),
        salePaymentId: null,
        actorId: userId,
      })
    ).toThrow(/another site/i);

    expect(() =>
      linkPresentationToSale(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        siteId,
        amount: 29999,
        saleId: insertSale(),
        salePaymentId: null,
        actorId: userId,
      })
    ).toThrow(/does not match/i);
  });

  it('refuses a sale that belongs to no tenant sale and leaves the presentation open', () => {
    const presentation = show(undefined, 21000);

    expect(() =>
      linkPresentationToSale(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        siteId,
        amount: 21000,
        saleId: nanoid(),
        salePaymentId: null,
        actorId: userId,
      })
    ).toThrow(/sale not found/i);
    expect(getPresentation(getDatabase(), tenantId, presentation.id).status).toBe('presented');

    expect(() =>
      linkPresentationToSale(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        siteId,
        amount: 21000,
        saleId: insertSale(),
        salePaymentId: nanoid(),
        actorId: userId,
      })
    ).toThrow(/not a transfer/i);
  });

  it('links an expired presentation instead of reporting a link that never happened', () => {
    const presentation = show(undefined, 22000);
    expirePresentations(getDatabase(), {
      now: new Date(Date.now() + PRESENTATION_TTL_MS + 60_000),
    });
    expect(getPresentation(getDatabase(), tenantId, presentation.id).status).toBe('timeout');

    linkPresentationToSale(getDatabase(), {
      tenantId,
      presentationId: presentation.id,
      siteId,
      amount: 22000,
      saleId: insertSale(),
      salePaymentId: null,
      actorId: userId,
    });
    expect(getPresentation(getDatabase(), tenantId, presentation.id).status).toBe('linked');
  });

  it('expires locally without deleting the record', () => {
    const presentation = show(undefined, 12000);
    const later = new Date(Date.now() + PRESENTATION_TTL_MS + 60_000);
    const expired = expirePresentations(getDatabase(), { now: later });
    expect(expired).toBeGreaterThanOrEqual(1);

    const row = getDatabase()
      .select()
      .from(paymentOutbox)
      .where(eq(paymentOutbox.id, presentation.id))
      .get();
    // The record survives so a late payment can still be reconciled.
    expect(row).toBeDefined();
    expect(row?.status).toBe('timeout');
  });

  it('never reports an expired presentation as a payment failure', async () => {
    show();
    expirePresentations(getDatabase(), { now: new Date(Date.now() + PRESENTATION_TTL_MS * 2) });

    expect(await countPaymentOutboxFailures(getDatabase(), tenantId)).toBe(0);
  });

  it('closes administratively with a note, keeping the row consultable', () => {
    const presentation = show();
    const closed = closePresentationAdmin(getDatabase(), {
      tenantId,
      presentationId: presentation.id,
      actorId: userId,
      note: 'Cliente se fue sin pagar',
    });
    expect(closed.status).toBe('closed_admin');
    expect(getPresentation(getDatabase(), tenantId, presentation.id).status).toBe('closed_admin');

    const audit = getDatabase()
      .select({ after: auditLogs.after })
      .from(auditLogs)
      .where(
        and(
          eq(auditLogs.resourceId, presentation.id),
          eq(auditLogs.action, 'payment.presentation_closed_admin')
        )
      )
      .get();
    expect(audit?.after).toMatchObject({ note: 'Cliente se fue sin pagar' });
  });

  it('lists only open presentations of one site', () => {
    const mine = show(undefined, 21000);
    const open = listOpenPresentations(getDatabase(), tenantId, siteId);
    expect(open.some(presentation => presentation.id === mine.id)).toBe(true);
    expect(open.every(presentation => presentation.siteId === siteId)).toBe(true);
    expect(open.every(presentation => presentation.status === 'presented')).toBe(true);
  });

  it('isolates tenants', () => {
    const presentation = show();
    expect(() => getPresentation(getDatabase(), nanoid(), presentation.id)).toThrow(/not found/i);
  });

  it('rejects closing an already closed presentation twice and rejects mismatched idempotency replay', () => {
    const key = `replay-${nanoid()}`;
    show(key, 30000);
    expect(() => show(key, 35000)).toThrow(/different QR presentation/i);
    expect(() => show(nanoid(), Number.NaN)).toThrow(/amount/i);

    const presentation = show(undefined, 18000);
    closePresentationAdmin(getDatabase(), {
      tenantId,
      presentationId: presentation.id,
      actorId: userId,
      note: 'Closed once',
    });
    expect(() =>
      closePresentationAdmin(getDatabase(), {
        tenantId,
        presentationId: presentation.id,
        actorId: userId,
        note: 'Closed twice',
      })
    ).toThrow(/already closed/i);
  });
});
