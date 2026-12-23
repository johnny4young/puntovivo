import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { cashSessionHandoffs, dayCloseSignoffs } from '../../db/schema.js';
import { DAY_CLOSE_BALANCED_EPSILON } from '../../services/reports/day-close-constants.js';
import { calendarDayInTimeZone } from '../../services/reports/day-window.js';

export const CASHIER_CLOSING_NOTE_WINDOW_MS = 24 * 60 * 60 * 1000;

export type CashierClosingNoteDenialCode =
  | 'CASHIER_CLOSING_NOTE_NOT_ALLOWED'
  | 'CASHIER_CLOSING_NOTE_ALREADY_RECORDED'
  | 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED';

export type CashierClosingNoteEligibility =
  | { eligible: true; businessDate: string }
  | { eligible: false; reasonCode: CashierClosingNoteDenialCode };

export interface EvaluateCashierClosingNoteEligibilityInput {
  db: DatabaseInstance;
  tenantId: string;
  session: {
    id: string;
    cashierId: string;
    status: 'open' | 'closed';
    closedAt: string | null;
    overShort: number | null;
    cashierClosingNote: string | null;
    differenceReason: string | null;
  };
  actorUserId: string;
  timeZone: string;
  nowMs: number;
}

/**
 * Single source of truth shared by `dayCloseSummary` (read) and
 * `submitCashierClosingNote` (write) inside synchronous SQLite transactions.
 */
export function evaluateCashierClosingNoteEligibility(
  input: EvaluateCashierClosingNoteEligibilityInput
): CashierClosingNoteEligibility {
  const { db, tenantId, session, actorUserId, timeZone, nowMs } = input;

  if (session.cashierId !== actorUserId) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' };
  }
  if (session.status !== 'closed' || session.closedAt === null) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' };
  }
  if (Math.abs(session.overShort ?? 0) <= DAY_CLOSE_BALANCED_EPSILON) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' };
  }

  // Handoff closures already record `cash_session_handoffs.note` without showing over/short.
  const handoff = db
    .select({ id: cashSessionHandoffs.id })
    .from(cashSessionHandoffs)
    .where(
      and(
        eq(cashSessionHandoffs.tenantId, tenantId),
        eq(cashSessionHandoffs.fromSessionId, session.id)
      )
    )
    .get();
  if (handoff) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_NOT_ALLOWED' };
  }

  if (session.cashierClosingNote !== null) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_ALREADY_RECORDED' };
  }
  if (session.differenceReason !== null) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' };
  }

  const closedAtMs = Date.parse(session.closedAt);
  if (!Number.isFinite(closedAtMs) || nowMs - closedAtMs > CASHIER_CLOSING_NOTE_WINDOW_MS) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' };
  }

  const businessDate = calendarDayInTimeZone(new Date(closedAtMs), timeZone);
  const signoff = db
    .select({ id: dayCloseSignoffs.id })
    .from(dayCloseSignoffs)
    .where(
      and(eq(dayCloseSignoffs.tenantId, tenantId), eq(dayCloseSignoffs.businessDate, businessDate))
    )
    .get();
  if (signoff) {
    return { eligible: false, reasonCode: 'CASHIER_CLOSING_NOTE_WINDOW_EXPIRED' };
  }

  return { eligible: true, businessDate };
}
