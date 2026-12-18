/**
 * recordCreditSaleLedger —
 *
 * Writes a `customer_ledger_entries` row of kind 'sale' when a
 * completed sale is paid (in whole or in part) with the credit
 * payment method. Built as a standalone helper so the existing
 * `completeSale` transaction can call it either inline (Tier 1
 * integration) or via a post-commit hook (Tier 2 integration);
 * either way the helper writes the exact same ledger row.
 *
 * The amount stored is the unpaid portion of the sale that was
 * "Cargado a cuenta": typically the full `total` when the dominant
 * tender is `credit`, but split-tender flows can credit a partial
 * amount when the customer pays e.g. half cash + half credit.
 *
 * Inputs are kept minimal so the existing complete-sale tx context
 * can pass them without bringing the whole sale row across the
 * boundary.
 */

import { and, eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import {
  countryCatalog,
  customerLedgerEntries,
  customers,
  tenantLocaleSettings,
} from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';
import type { DatabaseInstance } from '../../db/index.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { addCalendarDays } from '../../services/reports/day-window.js';

const DEFAULT_TIMEZONE = 'America/Bogota';
const ISO_DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

function resolveBusinessDateSync(db: DatabaseInstance, tenantId: string, now: Date): string {
  const localeRow = db
    .select({
      countryCode: tenantLocaleSettings.countryCode,
      timezoneOverride: tenantLocaleSettings.timezoneOverride,
    })
    .from(tenantLocaleSettings)
    .where(eq(tenantLocaleSettings.tenantId, tenantId))
    .get();
  let timezone = localeRow?.timezoneOverride ?? null;
  if (!timezone && localeRow?.countryCode) {
    const country = db
      .select({ defaultTimezone: countryCatalog.defaultTimezone })
      .from(countryCatalog)
      .where(eq(countryCatalog.code, localeRow.countryCode))
      .get();
    timezone = country?.defaultTimezone ?? null;
  }
  const safeTz = timezone ?? DEFAULT_TIMEZONE;
  try {
    const parts = new Intl.DateTimeFormat('en-CA', {
      timeZone: safeTz,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    }).formatToParts(now);
    const y = parts.find(p => p.type === 'year')?.value;
    const m = parts.find(p => p.type === 'month')?.value;
    const d = parts.find(p => p.type === 'day')?.value;
    if (y && m && d) return `${y}-${m}-${d}`;
  } catch {
    // Fallback to UTC date if legacy override is not recognized by Intl.
  }
  return now.toISOString().slice(0, 10);
}

export interface RecordCreditSaleLedgerInput {
  db: DatabaseInstance;
  tenantId: string;
  customerId: string;
  /** Reference sale id. Optional because some integration tests
   * exercise the helper before a real sale row is inserted, but
   * production paths from `completeSale` always pass it. */
  saleId?: string | null;
  /** Amount carried on credit (in tenant currency). Must be > 0; the
   * caller is expected to skip the helper when the amount is zero. */
  creditAmount: number;
  /** User id (cashier) creating the entry. Required: every ledger row
   * must carry its actor. */
  createdBy: string;
  /** Optional note — usually populated with the receipt number so
   * the ledger row is auditable end-to-end. */
  note?: string | null;
  /** Optional explicit YYYY-MM-DD due date; overrides customer default term. */
  dueDate?: string | null;
  /** Optional explicit credit term in days; overrides customer default term. */
  creditTermDays?: number | null;
  /** Optional reference clock for deterministic due-date computation in tests. */
  now?: Date;
}

export function recordCreditSaleLedger(input: RecordCreditSaleLedgerInput): {
  id: string;
  dueDate: string | null;
} {
  if (typeof input.createdBy !== 'string' || input.createdBy.trim() === '') {
    throw new Error('recordCreditSaleLedger requires a non-empty createdBy actor');
  }
  if (!Number.isFinite(input.creditAmount) || input.creditAmount <= 0) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'CREDIT_LEDGER_INVALID_AMOUNT',
      message: 'creditAmount must be a positive finite number',
      details: {
        tenantId: input.tenantId,
        customerId: input.customerId,
        saleId: input.saleId ?? null,
        creditAmount: input.creditAmount,
      },
    });
  }

  let resolvedDueDate: string | null =
    input.dueDate && ISO_DAY_PATTERN.test(input.dueDate) ? input.dueDate : null;

  if (!resolvedDueDate) {
    let termDays = input.creditTermDays;
    if (termDays === undefined) {
      const customerRow = input.db
        .select({ defaultCreditTermDays: customers.defaultCreditTermDays })
        .from(customers)
        .where(and(eq(customers.id, input.customerId), eq(customers.tenantId, input.tenantId)))
        .get();
      termDays = customerRow?.defaultCreditTermDays ?? null;
    }
    if (typeof termDays === 'number' && Number.isInteger(termDays) && termDays >= 0) {
      const businessDate = resolveBusinessDateSync(
        input.db,
        input.tenantId,
        input.now ?? new Date()
      );
      resolvedDueDate = addCalendarDays(businessDate, termDays);
    }
  }

  const id = nanoid();
  input.db
    .insert(customerLedgerEntries)
    .values({
      id,
      tenantId: input.tenantId,
      customerId: input.customerId,
      kind: 'sale',
      // Sale rows are credits — store the signed delta as POSITIVE so
      // SUM(amount) yields the receivable owed by the customer. Rounded at
      // the boundary like every other monetary write: this column carries no
      // 2-decimal CHECK, and SUM(amount) is what the in-transaction credit
      // limit compares against, so sub-cent drift here would decide
      // CREDIT_LIMIT_EXCEEDED on a later sale.
      amount: roundMoney(Math.abs(input.creditAmount)),
      dueDate: resolvedDueDate,
      referenceSaleId: input.saleId ?? null,
      note: input.note ?? null,
      createdBy: input.createdBy,
    })
    .run();
  return { id, dueDate: resolvedDueDate };
}
