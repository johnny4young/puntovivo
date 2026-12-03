/**
 * Static QR presentations.
 *
 * A static store QR is shown to the customer before any sale exists. The bank
 * never tells Puntovivo anything about it, so the durable record of "this QR,
 * for this amount, at this site, was shown at this time" has to live locally.
 *
 * `payment_outbox` already models exactly that shape for live rails — a
 * pre-sale row with tenant, site, amount, actor and a lifecycle — so the
 * presentation rides there under `kind = 'presentation'`. Two rules follow and
 * are enforced below rather than documented:
 *
 *   1. A presentation is never dispatched, polled or settled against a
 *      provider. Every charge processor filters `kind = 'charge'`.
 *   2. A presentation never counts as money. It becomes revenue only when it
 *      is linked to the sale that actually happened, and even then the money
 *      is confirmed separately.
 *
 * @module services/payments/presentation
 */
import { and, eq, lt, ne, sql } from 'drizzle-orm';
import { TRPCError } from '@trpc/server';
import { nanoid } from 'nanoid';

import type { DatabaseInstance } from '../../db/index.js';
import { cashSessions, paymentOutbox, salePayments, sales, sites } from '../../db/schema.js';
import { resolveTenantCurrency } from '../../lib/currency.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../audit-logs.js';

/** Presentations older than this without a sale are expired locally. */
export const PRESENTATION_TTL_MS = 24 * 60 * 60 * 1000;

export interface PresentationDestination {
  id: string;
  label: string;
  kind: string;
}

export interface StartPresentationInput {
  tenantId: string;
  siteId: string;
  userId: string;
  amount: number;
  destination: PresentationDestination;
  /** Stable per checkout attempt: a re-render or an offline retry reuses it. */
  idempotencyKey: string;
  operationId?: string | undefined;
}

export interface Presentation {
  id: string;
  tenantId: string;
  siteId: string;
  amount: number;
  currencyCode: string;
  destination: PresentationDestination;
  status: string;
  startedBy: string | null;
  createdAt: string;
}

function readDestination(value: unknown): PresentationDestination {
  if (typeof value === 'object' && value !== null) {
    const candidate = value as Record<string, unknown>;
    if (
      typeof candidate.id === 'string' &&
      typeof candidate.label === 'string' &&
      typeof candidate.kind === 'string'
    ) {
      return { id: candidate.id, label: candidate.label, kind: candidate.kind };
    }
  }
  return { id: '', label: '', kind: '' };
}

function sameCents(left: number, right: number): boolean {
  if (!Number.isFinite(left) || !Number.isFinite(right)) return false;
  return Math.round(roundMoney(left) * 100) === Math.round(roundMoney(right) * 100);
}

function toPresentation(row: {
  id: string;
  tenantId: string;
  amount: number;
  currencyCode: string;
  status: string;
  payload: Record<string, unknown> | null;
  createdAt: string;
}): Presentation {
  const payload = row.payload ?? {};
  return {
    id: row.id,
    tenantId: row.tenantId,
    siteId: typeof payload.siteId === 'string' ? payload.siteId : '',
    amount: row.amount,
    currencyCode: row.currencyCode,
    destination: readDestination(payload.destination),
    status: row.status,
    startedBy: typeof payload.startedBy === 'string' ? payload.startedBy : null,
    createdAt: row.createdAt,
  };
}

/**
 * Record a presentation, or return the one this key already created.
 *
 * Idempotent by the outbox's own unique idempotency key: a duplicate render, a
 * React double effect or an offline retry that finally reaches the server
 * resolves to the same row instead of piling up presentations.
 */
export function startPresentation(
  db: DatabaseInstance,
  input: StartPresentationInput
): Presentation {
  const idempotencyKey = input.idempotencyKey.trim();
  if (idempotencyKey.length === 0) {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'A presentation needs an idempotency key',
    });
  }
  const siteId = input.siteId.trim();
  if (siteId.length === 0) {
    throw new TRPCError({ code: 'BAD_REQUEST', message: 'A presentation needs a site' });
  }
  const amount = roundMoney(input.amount);
  if (!Number.isFinite(amount) || amount <= 0) {
    throw new TRPCError({ code: 'BAD_REQUEST', message: 'A presentation needs an amount' });
  }
  const scope = `presentation:${input.tenantId}:${idempotencyKey}`;

  return db.transaction(
    tx => {
      const site = tx
        .select({ id: sites.id })
        .from(sites)
        .where(and(eq(sites.id, siteId), eq(sites.tenantId, input.tenantId)))
        .get();
      if (!site) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Site not found for this tenant' });
      }

      const existing = tx
        .select()
        .from(paymentOutbox)
        .where(
          and(
            eq(paymentOutbox.tenantId, input.tenantId),
            eq(paymentOutbox.kind, 'presentation'),
            eq(paymentOutbox.idempotencyKey, scope)
          )
        )
        .get();
      if (existing) {
        const stored = toPresentation(existing);
        if (
          stored.siteId !== siteId ||
          !sameCents(stored.amount, amount) ||
          stored.destination.id !== input.destination.id
        ) {
          throw new TRPCError({
            code: 'CONFLICT',
            message: 'This idempotency key already belongs to a different QR presentation',
          });
        }
        return stored;
      }

      const id = nanoid();
      const now = new Date().toISOString();
      const currencyCode = resolveTenantCurrency(tx, input.tenantId);

      tx.insert(paymentOutbox)
        .values({
          id,
          tenantId: input.tenantId,
          // No rail: a static QR is shown, never charged through a provider.
          railId: 'static_qr',
          kind: 'presentation',
          status: 'presented',
          amount,
          currencyCode,
          reference: idempotencyKey,
          payload: {
            source: 'register',
            siteId,
            startedBy: input.userId,
            destination: input.destination,
          },
          attempts: 0,
          idempotencyKey: scope,
          createdAt: now,
          updatedAt: now,
        })
        .run();
      writeAuditLog({
        tx,
        tenantId: input.tenantId,
        actorId: input.userId,
        action: 'payment.presentation_started',
        resourceType: 'payment_outbox',
        resourceId: id,
        before: null,
        after: {
          amount,
          currencyCode,
          siteId,
          destination: input.destination,
        },
        ...(input.operationId !== undefined ? { operationId: input.operationId } : {}),
      });

      return {
        id,
        tenantId: input.tenantId,
        siteId,
        amount,
        currencyCode,
        destination: input.destination,
        status: 'presented',
        startedBy: input.userId,
        createdAt: now,
      };
    },
    { behavior: 'immediate' }
  );
}

/** Read one presentation inside its tenant. */
export function getPresentation(
  db: DatabaseInstance,
  tenantId: string,
  presentationId: string
): Presentation {
  const row = db
    .select()
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.id, presentationId),
        eq(paymentOutbox.tenantId, tenantId),
        eq(paymentOutbox.kind, 'presentation')
      )
    )
    .get();
  if (!row) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'PAYMENT_PRESENTATION_NOT_FOUND',
      message: 'Presentation not found',
    });
  }
  return toPresentation(row);
}

/**
 * Attach a presentation to the sale that finally happened.
 *
 * Cheap to get wrong in a way nobody notices, so every fact is re-checked
 * server-side: same tenant, same site, and an amount that still matches what
 * the customer was shown. A presentation is a single-use record: linking twice
 * is refused rather than silently re-pointed at a second sale.
 */
export function linkPresentationToSale(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    presentationId: string;
    siteId: string;
    amount: number;
    saleId: string;
    salePaymentId: string | null;
    actorId: string;
    operationId?: string | undefined;
  }
): Presentation {
  const now = new Date().toISOString();
  return db.transaction(
    tx => {
      const row = tx
        .select()
        .from(paymentOutbox)
        .where(
          and(
            eq(paymentOutbox.id, args.presentationId),
            eq(paymentOutbox.tenantId, args.tenantId),
            eq(paymentOutbox.kind, 'presentation')
          )
        )
        .get();
      if (!row) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'PAYMENT_PRESENTATION_NOT_FOUND',
          message: 'Presentation not found',
        });
      }
      const presentation = toPresentation(row);

      if (presentation.status === 'linked') {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_UNAVAILABLE',
          message: 'This presentation is already linked to a sale',
        });
      }
      if (presentation.status === 'closed_admin') {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_UNAVAILABLE',
          message: 'This presentation was closed administratively',
        });
      }
      if (presentation.siteId !== args.siteId) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_OTHER_SITE',
          message: 'The presentation belongs to another site',
        });
      }
      if (!sameCents(presentation.amount, args.amount)) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_AMOUNT_MISMATCH',
          message: 'The sale amount does not match the amount the customer was shown',
        });
      }

      const sale = tx
        .select({ id: sales.id, cashSessionId: sales.cashSessionId, status: sales.status })
        .from(sales)
        .where(and(eq(sales.id, args.saleId), eq(sales.tenantId, args.tenantId)))
        .get();
      if (!sale) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'SALE_NOT_FOUND',
          message: 'Sale not found for this tenant',
        });
      }
      if (sale.status === 'voided' || sale.status === 'cancelled') {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'SALE_UPDATE_VOIDED_FORBIDDEN',
          message: 'Cannot link a presentation to a voided or cancelled sale',
        });
      }
      if (sale.cashSessionId) {
        const saleSiteId =
          tx
            .select({ siteId: cashSessions.siteId })
            .from(cashSessions)
            .where(
              and(eq(cashSessions.id, sale.cashSessionId), eq(cashSessions.tenantId, args.tenantId))
            )
            .get()?.siteId ?? null;
        if (saleSiteId !== null && saleSiteId !== args.siteId) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'PAYMENT_PRESENTATION_OTHER_SITE',
            message: 'The sale belongs to another site',
          });
        }
      }

      if (args.salePaymentId !== null) {
        const tender = tx
          .select({
            id: salePayments.id,
            method: salePayments.method,
            amount: salePayments.amount,
          })
          .from(salePayments)
          .where(
            and(
              eq(salePayments.id, args.salePaymentId),
              eq(salePayments.tenantId, args.tenantId),
              eq(salePayments.saleId, args.saleId)
            )
          )
          .get();
        if (tender?.method !== 'transfer') {
          throwServerError({
            trpcCode: 'BAD_REQUEST',
            errorCode: 'PAYMENT_PRESENTATION_TENDER_INVALID',
            message: 'The tender is not a transfer of this sale',
          });
        }
        if (!sameCents(presentation.amount, tender.amount)) {
          throwServerError({
            trpcCode: 'CONFLICT',
            errorCode: 'PAYMENT_PRESENTATION_AMOUNT_MISMATCH',
            message: 'The tender amount does not match the amount the customer was shown',
          });
        }
        const alreadyLinked = tx
          .select({ id: paymentOutbox.id })
          .from(paymentOutbox)
          .where(
            and(
              eq(paymentOutbox.tenantId, args.tenantId),
              eq(paymentOutbox.kind, 'presentation'),
              eq(paymentOutbox.salePaymentId, args.salePaymentId),
              ne(paymentOutbox.id, args.presentationId)
            )
          )
          .get();
        if (alreadyLinked) {
          throw new TRPCError({
            code: 'CONFLICT',
            message: 'This tender already has a linked QR presentation',
          });
        }
      }

      const result = tx
        .update(paymentOutbox)
        .set({
          status: 'linked',
          salePaymentId: args.salePaymentId,
          payload: {
            ...(row.payload ?? {}),
            saleId: args.saleId,
          },
          updatedAt: now,
        })
        .where(
          and(
            eq(paymentOutbox.id, args.presentationId),
            eq(paymentOutbox.tenantId, args.tenantId),
            eq(paymentOutbox.kind, 'presentation'),
            sql`${paymentOutbox.status} IN ('presented', 'timeout')`
          )
        )
        .run();
      if (Number(result.changes) !== 1) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_UNAVAILABLE',
          message: 'This presentation was already linked or closed',
        });
      }

      if (args.salePaymentId !== null) {
        const destination = readDestination(row.payload?.destination);
        const tenderUpdate = tx
          .update(salePayments)
          .set({
            destinationSnapshot: destination.id ? destination : null,
            transferDestinationId: destination.id || null,
          })
          .where(
            and(
              eq(salePayments.id, args.salePaymentId),
              eq(salePayments.tenantId, args.tenantId),
              eq(salePayments.saleId, args.saleId)
            )
          )
          .run();
        if (Number(tenderUpdate.changes) !== 1) {
          throw new TRPCError({ code: 'CONFLICT', message: 'Tender could not be linked' });
        }
      }

      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'payment.presentation_linked',
        resourceType: 'payment_outbox',
        resourceId: args.presentationId,
        before: { status: presentation.status },
        after: { status: 'linked', saleId: args.saleId, salePaymentId: args.salePaymentId },
        ...(args.operationId !== undefined ? { operationId: args.operationId } : {}),
      });

      return { ...presentation, status: 'linked' };
    },
    { behavior: 'immediate' }
  );
}

/**
 * Close a presentation administratively, with a note.
 *
 * The record is never deleted: an expired presentation might still have been
 * paid, so it stays visible and reconcilable for as long as anyone cares to
 * look.
 */
export function closePresentationAdmin(
  db: DatabaseInstance,
  args: {
    tenantId: string;
    presentationId: string;
    actorId: string;
    note: string;
    operationId?: string | undefined;
  }
): Presentation {
  const now = new Date().toISOString();
  return db.transaction(
    tx => {
      const presentation = getPresentation(tx, args.tenantId, args.presentationId);
      if (presentation.status === 'linked') {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_LINKED',
          message: 'A linked presentation cannot be closed administratively',
        });
      }
      if (presentation.status === 'closed_admin') {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_UNAVAILABLE',
          message: 'This presentation was already closed administratively',
        });
      }

      const result = tx
        .update(paymentOutbox)
        .set({ status: 'closed_admin', updatedAt: now })
        .where(
          and(
            eq(paymentOutbox.id, args.presentationId),
            eq(paymentOutbox.tenantId, args.tenantId),
            eq(paymentOutbox.kind, 'presentation'),
            sql`${paymentOutbox.status} IN ('presented', 'timeout')`
          )
        )
        .run();
      if (Number(result.changes) !== 1) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PAYMENT_PRESENTATION_UNAVAILABLE',
          message: 'This presentation was already linked or closed',
        });
      }
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'payment.presentation_closed_admin',
        resourceType: 'payment_outbox',
        resourceId: args.presentationId,
        before: { status: presentation.status },
        after: { status: 'closed_admin', note: args.note },
        ...(args.operationId !== undefined ? { operationId: args.operationId } : {}),
      });

      return { ...presentation, status: 'closed_admin' };
    },
    { behavior: 'immediate' }
  );
}

/**
 * Expire presentations nobody linked within the TTL.
 *
 * Expiry is local and harmless: the customer's bank may still move money, so
 * the row keeps its `timeout` state and stays reconcilable. It is only
 * excluded from "still open right now" lists.
 */
export function expirePresentations(
  db: DatabaseInstance,
  args: { now?: Date; ttlMs?: number } = {}
): number {
  const now = args.now ?? new Date();
  const cutoff = new Date(now.getTime() - (args.ttlMs ?? PRESENTATION_TTL_MS)).toISOString();

  const result = db
    .update(paymentOutbox)
    .set({ status: 'timeout', updatedAt: now.toISOString() })
    .where(
      and(
        eq(paymentOutbox.kind, 'presentation'),
        eq(paymentOutbox.status, 'presented'),
        lt(paymentOutbox.createdAt, cutoff)
      )
    )
    .run();
  return Number(result.changes);
}

/** Presentations still open for one site, for the register and reconciliation. */
export function listOpenPresentations(
  db: DatabaseInstance,
  tenantId: string,
  siteId: string
): Presentation[] {
  return db
    .select()
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.tenantId, tenantId),
        eq(paymentOutbox.kind, 'presentation'),
        eq(paymentOutbox.status, 'presented'),
        sql`json_extract(${paymentOutbox.payload}, '$.siteId') = ${siteId}`
      )
    )
    .all()
    .map(toPresentation)
    .filter(presentation => presentation.siteId === siteId);
}

/**
 * Link a presentation inside the sale transaction that creates its tender.
 *
 * Deliberately not `linkPresentationToSale`: that one opens its own
 * transaction, which is right for a standalone endpoint and wrong here. Called
 * from inside the sale, a mismatched presentation must abort the whole sale —
 * a charged sale beside an open presentation is the one state that would make
 * the till disagree with the bank silently.
 *
 * `timeout` links too: an expired presentation is exactly the late payment
 * reconciliation exists for.
 */
export function linkPresentationToTender(
  tx: Pick<DatabaseInstance, 'select' | 'update' | 'insert'>,
  args: {
    tenantId: string;
    /** Site of the sale, resolved by the caller from its cash session. */
    siteId: string;
    saleId: string;
    salePaymentId: string;
    presentationId: string;
    amount: number;
    actorId: string;
    operationId?: string | undefined;
  }
): void {
  const presentation = tx
    .select()
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.id, args.presentationId),
        eq(paymentOutbox.tenantId, args.tenantId),
        eq(paymentOutbox.kind, 'presentation')
      )
    )
    .get();
  if (!presentation) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PAYMENT_PRESENTATION_NOT_FOUND',
      message: `Presentation ${args.presentationId} does not belong to this tenant`,
    });
  }
  if (!sameCents(presentation.amount, args.amount)) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PAYMENT_PRESENTATION_AMOUNT_MISMATCH',
      message: 'The presentation amount does not match the tender being charged',
    });
  }
  // A QR shown at another till must never settle this sale: the customer paid
  // against a screen that belonged to a different site.
  if (String(presentation.payload?.siteId ?? '') !== args.siteId) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PAYMENT_PRESENTATION_OTHER_SITE',
      message: 'The presentation was shown at another site; reopen the QR at this till',
    });
  }

  const alreadyLinked = tx
    .select({ id: paymentOutbox.id })
    .from(paymentOutbox)
    .where(
      and(
        eq(paymentOutbox.tenantId, args.tenantId),
        eq(paymentOutbox.kind, 'presentation'),
        eq(paymentOutbox.salePaymentId, args.salePaymentId),
        ne(paymentOutbox.id, args.presentationId)
      )
    )
    .get();
  if (alreadyLinked) {
    throw new TRPCError({
      code: 'CONFLICT',
      message: 'This tender already has a linked QR presentation',
    });
  }

  const now = new Date().toISOString();
  const result = tx
    .update(paymentOutbox)
    .set({
      status: 'linked',
      salePaymentId: args.salePaymentId,
      payload: {
        ...(presentation.payload ?? {}),
        saleId: args.saleId,
      },
      updatedAt: now,
    })
    .where(
      and(
        eq(paymentOutbox.id, args.presentationId),
        eq(paymentOutbox.tenantId, args.tenantId),
        eq(paymentOutbox.kind, 'presentation'),
        sql`${paymentOutbox.status} IN ('presented', 'timeout')`
      )
    )
    .run();

  if (Number(result.changes) !== 1) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PAYMENT_PRESENTATION_UNAVAILABLE',
      message: 'This presentation was already linked or closed; reopen the QR and charge again',
    });
  }

  // The tender keeps the destination that was on screen, so receipts and the
  // day close read a frozen snapshot instead of the live configuration. All
  // three columns are written in this same transaction: a half-linked tender would
  // print no destination and group the sale under a snapshotless key.
  const destination = readDestination(presentation.payload?.destination);
  const tenderUpdate = tx
    .update(salePayments)
    .set({
      destinationSnapshot: destination.id ? destination : null,
      transferDestinationId: destination.id || null,
      transferDestinationLabel: destination.id ? destination.label : null,
    })
    .where(
      and(
        eq(salePayments.id, args.salePaymentId),
        eq(salePayments.tenantId, args.tenantId),
        eq(salePayments.saleId, args.saleId)
      )
    )
    .run();
  if (Number(tenderUpdate.changes) !== 1) {
    throw new TRPCError({
      code: 'CONFLICT',
      message: 'Transfer tender not found for this sale',
    });
  }

  writeAuditLog({
    tx: tx as unknown as DatabaseInstance,
    tenantId: args.tenantId,
    actorId: args.actorId,
    action: 'payment.presentation_linked',
    resourceType: 'payment_outbox',
    resourceId: args.presentationId,
    before: { status: presentation.status },
    after: { status: 'linked', saleId: args.saleId, salePaymentId: args.salePaymentId },
    ...(args.operationId !== undefined ? { operationId: args.operationId } : {}),
  });
}
