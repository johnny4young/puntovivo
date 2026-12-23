import { and, eq, isNull } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { cashSessions } from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { resolveTenantLocale } from '../../services/tenant-locale.js';
import {
  evaluateCashierClosingNoteEligibility,
  type CashierClosingNoteDenialCode,
} from './cashierClosingNoteEligibility.js';
import type { CashSessionContext } from './types.js';

export interface SubmitCashierClosingNoteContext extends CashSessionContext {
  completeInTransaction?: (db: DatabaseInstance, resultRef: unknown) => void;
  now?: Date;
}

export interface SubmitCashierClosingNoteInput {
  sessionId: string;
  note: string;
}

export interface SubmitCashierClosingNoteResult {
  sessionId: string;
  cashierClosingNote: string;
  cashierClosingNoteAt: string;
}

function throwEligibilityDenial(
  reasonCode: CashierClosingNoteDenialCode,
  sessionId: string,
  isForeignCashier: boolean
): never {
  if (reasonCode === 'CASHIER_CLOSING_NOTE_ALREADY_RECORDED') {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: reasonCode,
      message: 'A cashier closing note was already recorded for this session',
      details: { sessionId },
    });
  }
  if (reasonCode === 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED') {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: reasonCode,
      message: 'The window to add a cashier closing note for this session has closed',
      details: { sessionId },
    });
  }
  throwServerError({
    trpcCode: isForeignCashier ? 'FORBIDDEN' : 'BAD_REQUEST',
    errorCode: reasonCode,
    message: 'A cashier closing note cannot be recorded for this session',
    details: { sessionId },
  });
}

/**
 * Persist a one-time contextual note from the owning cashier after a blind
 * close ends with a discrepancy, without altering count or manager fields.
 */
export async function submitCashierClosingNote(
  ctx: SubmitCashierClosingNoteContext,
  input: SubmitCashierClosingNoteInput
): Promise<SubmitCashierClosingNoteResult> {
  const note = input.note.trim();
  const locale = await resolveTenantLocale(ctx.db, ctx.tenantId);
  const now = ctx.now ?? new Date();
  const recordedAt = now.toISOString();

  return ctx.db.transaction(
    tx => {
      const session = tx
        .select()
        .from(cashSessions)
        .where(and(eq(cashSessions.id, input.sessionId), eq(cashSessions.tenantId, ctx.tenantId)))
        .get();

      if (!session) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'CASH_SESSION_NOT_FOUND',
          message: 'Cash session not found for this tenant',
          details: { sessionId: input.sessionId },
        });
      }

      const eligibility = evaluateCashierClosingNoteEligibility({
        db: tx,
        tenantId: ctx.tenantId,
        session,
        actorUserId: ctx.user.id,
        timeZone: locale.timezone,
        nowMs: now.getTime(),
      });
      if (!eligibility.eligible) {
        throwEligibilityDenial(
          eligibility.reasonCode,
          session.id,
          session.cashierId !== ctx.user.id
        );
      }

      const updateResult = tx
        .update(cashSessions)
        .set({
          cashierClosingNote: note,
          cashierClosingNoteAt: recordedAt,
          updatedAt: recordedAt,
        })
        .where(
          and(
            eq(cashSessions.id, session.id),
            eq(cashSessions.tenantId, ctx.tenantId),
            isNull(cashSessions.cashierClosingNote)
          )
        )
        .run();

      if (updateResult.changes !== 1) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'CASHIER_CLOSING_NOTE_ALREADY_RECORDED',
          message: 'A cashier closing note was already recorded for this session',
          details: { sessionId: session.id },
        });
      }

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'cash_session.cashier_closing_note',
        resourceType: 'cash_session',
        resourceId: session.id,
        before: {
          cashierClosingNote: null,
          cashierClosingNoteAt: null,
        },
        after: {
          cashierClosingNote: note,
          cashierClosingNoteAt: recordedAt,
        },
        metadata: {
          siteId: session.siteId,
          registerName: session.registerName,
          overShort: session.overShort,
          businessDate: eligibility.businessDate,
        },
        operationId: ctx.envelope?.operationId,
      });

      const result: SubmitCashierClosingNoteResult = {
        sessionId: session.id,
        cashierClosingNote: note,
        cashierClosingNoteAt: recordedAt,
      };
      ctx.completeInTransaction?.(tx, result);
      return result;
    },
    { behavior: 'immediate' }
  );
}
