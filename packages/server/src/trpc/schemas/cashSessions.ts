import { z } from 'zod';
import { staffPinSchema } from './auth.js';
import { cashDifferenceReasonEnum, cashHandoffReceiveModeEnum } from '../../db/schema.js';

const manualCashMovementTypeEnum = z.enum(['paid_in', 'paid_out', 'skim', 'replenishment']);

export const cashSessionDenominationInput = z.object({
  value: z.number().positive('Denomination value must be greater than zero'),
  count: z.number().int().min(0, 'Denomination count cannot be negative'),
});

/**
 * Optional site override for cashier session queries; falls back to `ctx.siteId`
 * and is tenant-validated via `ensureTenantSite` when supplied.
 */
export const getActiveCashSessionInput = z
  .object({
    siteId: z.string().optional(),
  })
  .optional();

/** aggregate-only, self-scoped cashier pace output. */
export const cashierPaceOutput = z
  .object({
    sessionId: z.string(),
    completedSales: z.number().int().min(0),
    itemCount: z.number().min(0),
    itemsPerMinute: z.number().min(0),
    averageCheckoutSeconds: z.number().int().min(0).nullable(),
    personalBestItemsPerMinute: z.number().min(0).nullable(),
  })
  .nullable();

export const shiftSummaryOutput = z
  .object({
    sessionId: z.string(),
    openedAt: z.string(),
    salesCount: z.number().int().min(0),
    revenue: z.number(),
    slices: z.array(z.number()),
  })
  .nullable();

export const openCashSessionInput = z.object({
  registerName: z
    .string()
    .trim()
    .min(1, 'Register name is required')
    .max(80, 'Register name must be 80 characters or fewer')
    .default('Main register'),
  openingFloat: z.number().min(0, 'Opening float cannot be negative'),
  denominations: z.array(cashSessionDenominationInput).max(100).default([]),
});

export const closeCashSessionInput = z.object({
  actualCount: z.number().min(0, 'Closing count cannot be negative'),
  denominations: z.array(cashSessionDenominationInput).max(100).default([]),
});

export const cashSessionMovementsInput = z.object({
  sessionId: z.string().min(1).optional(),
  limit: z.number().int().min(1).max(100).default(20),
});

export const cashSessionReportInput = z
  .object({
    limit: z.number().int().min(1).max(20).default(6),
  })
  .optional();

export const recordCashMovementInput = z.object({
  type: manualCashMovementTypeEnum,
  amount: z.number().positive('Cash movement amount must be greater than zero'),
  note: z
    .string()
    .trim()
    .min(3, 'Cash movement note must be at least 3 characters')
    .max(240, 'Cash movement note must be 240 characters or fewer'),
});

const staffPinInput = staffPinSchema.optional();

export const startCashHandoffInput = closeCashSessionInput.extend({
  note: z.string().trim().max(500, 'Handoff note must be 500 characters or fewer').optional(),
  toCashierId: z.string().min(1).optional(),
  pin: staffPinInput,
});

export const receiveCashHandoffInput = z.object({
  handoffId: z.string().min(1, 'Handoff id is required'),
  mode: z.enum(cashHandoffReceiveModeEnum),
  count: z.number().min(0, 'Drawer count cannot be negative'),
  denominations: z.array(cashSessionDenominationInput).max(100).default([]),
  pin: staffPinInput,
});

export const explainCashDifferenceInput = z
  .object({
    sessionId: z.string().min(1, 'Session id is required'),
    reason: z.enum(cashDifferenceReasonEnum),
    note: z.string().trim().max(240, 'Note must be 240 characters or fewer').optional(),
  })
  .refine(input => input.reason !== 'other' || (input.note?.length ?? 0) >= 3, {
    message: 'Describe the difference when the reason is other',
    path: ['note'],
  });

export const submitCashierClosingNoteInput = z.object({
  sessionId: z.string().min(1, 'Session id is required'),
  note: z
    .string()
    .trim()
    .min(3, 'Cashier closing note must be at least 3 characters')
    .max(500, 'Cashier closing note must be 500 characters or fewer'),
});

export const pendingChecksInput = z
  .object({
    sessionId: z.string().min(1).optional(),
  })
  .optional();

/** day-close ritual: the closed session the summary is about. */
export const dayCloseSummaryInput = z.object({
  sessionId: z.string().min(1, 'Session id is required'),
});

/** explicit output contract keeps owner-only pulse redaction and the
 * share-card metrics visible to the API snapshot gate. */
export const dayCloseSummaryOutput = z.object({
  session: z.object({
    registerName: z.string(),
    closedAt: z.string(),
    actualCount: z.number().nullable(),
    overShort: z.number().nullable(),
    balanced: z.boolean(),
    cashierClosingNote: z.string().nullable(),
    cashierClosingNoteAt: z.string().nullable(),
    canSubmitCashierClosingNote: z.boolean(),
  }),
  day: z.object({
    date: z.string(),
    salesCount: z.number().int().min(0),
    revenue: z.number(),
  }),
  pulse: z
    .object({
      averageTicket: z.number(),
      previousWeekRevenue: z.number(),
      revenueChangePct: z.number().nullable(),
    })
    .nullable(),
  // same-weekday-last-week revenue for the shareable pulse (all
  // roles; revenue only, no owner data). Null when that day had no sales.
  previousWeek: z.object({ revenue: z.number() }).nullable(),
  topProducts: z.array(
    z.object({
      productId: z.string(),
      name: z.string(),
      sku: z.string(),
      revenue: z.number(),
      grossProfit: z.number().nullable(),
      grossMarginPct: z.number().nullable(),
    })
  ),
  margin: z
    .object({
      grossProfit: z.number().nullable(),
      grossMarginPct: z.number().nullable(),
      uncostedRevenue: z.number(),
    })
    .nullable(),
  streakDays: z.number().int().min(0),
});

export type CashSessionDenominationInput = z.infer<typeof cashSessionDenominationInput>;
export type GetActiveCashSessionInput = z.infer<typeof getActiveCashSessionInput>;
export type CashierPaceOutput = z.infer<typeof cashierPaceOutput>;
export type OpenCashSessionInput = z.infer<typeof openCashSessionInput>;
export type CloseCashSessionInput = z.infer<typeof closeCashSessionInput>;
export type CashSessionMovementsInput = z.infer<typeof cashSessionMovementsInput>;
export type CashSessionReportInput = z.infer<typeof cashSessionReportInput>;
export type RecordCashMovementInput = z.infer<typeof recordCashMovementInput>;
export type PendingChecksInput = z.infer<typeof pendingChecksInput>;
export type DayCloseSummaryInput = z.infer<typeof dayCloseSummaryInput>;
export type DayCloseSummaryOutput = z.infer<typeof dayCloseSummaryOutput>;
export type SubmitCashierClosingNoteInput = z.infer<typeof submitCashierClosingNoteInput>;
