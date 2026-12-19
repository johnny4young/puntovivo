/**
 * Deterministic FIFO aging for customer receivables (`customer_ledger_entries`).
 *
 * Mirrors the provider-payables FIFO convention: payments settle the oldest
 * positive charges first. A void or return reversal settles its own sale's charge
 * first and only its remainder flows FIFO. Charges created before due-date tracking
 * (`dueDate IS NULL`) count toward `totalReceivable` and are never marked
 * artificially overdue.
 *
 * @module services/customers/receivables-aging
 */

import { and, asc, eq, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { customerLedgerEntries, customers } from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';

const BALANCE_EPSILON = 0.005;
const MS_PER_DAY = 86_400_000;
const ISO_DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

export interface CustomerLedgerAgingEntry {
  amount: number;
  dueDate: string | null;
  referenceSaleId?: string | null;
}

export interface CustomerFifoAgingResult {
  totalBalance: number;
  overdueAmount: number;
  oldestOverdueDays: number;
}

export interface OverdueCustomerSummary {
  customerId: string;
  customerName: string;
  totalBalance: number;
  overdueAmount: number;
  oldestOverdueDays: number;
  phone: string | null;
}

export interface ReceivablesSummary {
  totalReceivable: number;
  activeCustomerCount: number;
  overdueAmount: number;
  overdueCustomerCount: number;
  topOverdueCustomers: OverdueCustomerSummary[];
}

/** Exact UTC calendar days between two YYYY-MM-DD dates (`toDay - fromDay`). */
export function calendarDaysBetween(fromDay: string, toDay: string): number {
  const [fy, fm, fd] = fromDay.split('-').map(Number);
  const [ty, tm, td] = toDay.split('-').map(Number);
  if (!fy || !fm || !fd || !ty || !tm || !td) return 0;
  const fromUtc = Date.UTC(fy, fm - 1, fd);
  const toUtc = Date.UTC(ty, tm - 1, td);
  return Math.round((toUtc - fromUtc) / MS_PER_DAY);
}

/**
 * Pure FIFO allocation of one customer's chronologically ordered ledger entries.
 * Positive entries are charges; negative entries (payments, returns, credit
 * adjustments) settle oldest charges first.
 */
export function computeCustomerFifoAging(
  entries: ReadonlyArray<CustomerLedgerAgingEntry>,
  businessDate: string
): CustomerFifoAgingResult {
  const charges: Array<{
    remaining: number;
    dueDate: string | null;
    referenceSaleId: string | null;
  }> = [];
  const credits: Array<{ amount: number; referenceSaleId: string | null }> = [];
  let creditsPool = 0;

  for (const entry of entries) {
    if (!Number.isFinite(entry.amount) || entry.amount === 0) continue;
    if (entry.amount > 0) {
      charges.push({
        remaining: roundMoney(entry.amount),
        dueDate: entry.dueDate && ISO_DAY_PATTERN.test(entry.dueDate) ? entry.dueDate : null,
        referenceSaleId: entry.referenceSaleId ?? null,
      });
    } else {
      credits.push({
        amount: roundMoney(Math.abs(entry.amount)),
        referenceSaleId: entry.referenceSaleId ?? null,
      });
    }
  }

  for (const credit of credits) {
    let unapplied = credit.amount;
    const ownCharge = credit.referenceSaleId
      ? charges.find(charge => charge.referenceSaleId === credit.referenceSaleId)
      : undefined;
    if (ownCharge) {
      const applied = Math.min(ownCharge.remaining, unapplied);
      ownCharge.remaining = roundMoney(ownCharge.remaining - applied);
      unapplied = roundMoney(unapplied - applied);
    }
    creditsPool = roundMoney(creditsPool + unapplied);
  }

  for (const charge of charges) {
    if (creditsPool <= BALANCE_EPSILON) break;
    const applied = Math.min(charge.remaining, creditsPool);
    charge.remaining = roundMoney(charge.remaining - applied);
    creditsPool = roundMoney(creditsPool - applied);
  }

  let totalBalance = 0;
  let overdueAmount = 0;
  let oldestOverdueDays = 0;

  for (const charge of charges) {
    if (charge.remaining <= BALANCE_EPSILON) continue;
    totalBalance = roundMoney(totalBalance + charge.remaining);
    if (charge.dueDate !== null && charge.dueDate < businessDate) {
      overdueAmount = roundMoney(overdueAmount + charge.remaining);
      const days = calendarDaysBetween(charge.dueDate, businessDate);
      if (days > oldestOverdueDays) oldestOverdueDays = days;
    }
  }

  return {
    totalBalance: totalBalance > BALANCE_EPSILON ? totalBalance : 0,
    overdueAmount: overdueAmount > BALANCE_EPSILON ? overdueAmount : 0,
    oldestOverdueDays,
  };
}

export interface SummarizeOverdueReceivablesInput {
  tenantId: string;
  businessDate: string;
  topLimit?: number;
}

/**
 * Tenant-wide overdue receivables rollup for Dashboard (`Hoy`) and Owner Companion.
 * Uses `idx_customer_ledger_tenant_customer_occurred` to stream entries in order.
 */
export function summarizeOverdueReceivables(
  db: Pick<DatabaseInstance, 'select'>,
  input: SummarizeOverdueReceivablesInput
): ReceivablesSummary {
  const topLimit = input.topLimit ?? 5;
  const rows = db
    .select({
      customerId: customerLedgerEntries.customerId,
      amount: customerLedgerEntries.amount,
      dueDate: customerLedgerEntries.dueDate,
      referenceSaleId: customerLedgerEntries.referenceSaleId,
      customerName: customers.name,
      phone: customers.phone,
      privacyStatus: customers.privacyStatus,
    })
    .from(customerLedgerEntries)
    .innerJoin(
      customers,
      and(
        eq(customers.id, customerLedgerEntries.customerId),
        eq(customers.tenantId, input.tenantId)
      )
    )
    .where(
      and(
        eq(customerLedgerEntries.tenantId, input.tenantId),
        // Only customers who still owe; settled accounts never reach the FIFO pass.
        sql`${customerLedgerEntries.customerId} IN (
          SELECT ${customerLedgerEntries.customerId} FROM ${customerLedgerEntries}
          WHERE ${customerLedgerEntries.tenantId} = ${input.tenantId}
          GROUP BY ${customerLedgerEntries.customerId}
          HAVING SUM(${customerLedgerEntries.amount}) > ${BALANCE_EPSILON}
        )`
      )
    )
    .orderBy(
      asc(customerLedgerEntries.customerId),
      asc(customerLedgerEntries.occurredAt),
      asc(customerLedgerEntries.id)
    )
    .all();

  let totalReceivable = 0;
  let activeCustomerCount = 0;
  let overdueAmount = 0;
  let overdueCustomerCount = 0;
  const overdueCandidates: OverdueCustomerSummary[] = [];

  let currentCustomerId: string | null = null;
  let currentMeta: {
    name: string;
    phone: string | null;
    privacyStatus: string;
  } | null = null;
  let currentEntries: CustomerLedgerAgingEntry[] = [];

  const flushCustomer = () => {
    if (!currentCustomerId || !currentMeta || currentEntries.length === 0) return;
    const aging = computeCustomerFifoAging(currentEntries, input.businessDate);
    if (aging.totalBalance > BALANCE_EPSILON) {
      totalReceivable = roundMoney(totalReceivable + aging.totalBalance);
      activeCustomerCount += 1;
    }
    if (aging.overdueAmount > BALANCE_EPSILON) {
      overdueAmount = roundMoney(overdueAmount + aging.overdueAmount);
      overdueCustomerCount += 1;
      // Anonymized customers remain in accounting totals but never surface for contact outreach.
      if (currentMeta.privacyStatus !== 'anonymized') {
        overdueCandidates.push({
          customerId: currentCustomerId,
          customerName: currentMeta.name,
          totalBalance: aging.totalBalance,
          overdueAmount: aging.overdueAmount,
          oldestOverdueDays: aging.oldestOverdueDays,
          phone: currentMeta.phone?.trim() || null,
        });
      }
    }
  };

  for (const row of rows) {
    if (row.customerId !== currentCustomerId) {
      flushCustomer();
      currentCustomerId = row.customerId;
      currentMeta = {
        name: row.customerName,
        phone: row.phone,
        privacyStatus: row.privacyStatus,
      };
      currentEntries = [];
    }
    currentEntries.push({
      amount: row.amount,
      dueDate: row.dueDate,
      referenceSaleId: row.referenceSaleId,
    });
  }
  flushCustomer();

  overdueCandidates.sort(
    (a, b) =>
      b.overdueAmount - a.overdueAmount ||
      b.oldestOverdueDays - a.oldestOverdueDays ||
      a.customerName.localeCompare(b.customerName)
  );

  return {
    totalReceivable,
    activeCustomerCount,
    overdueAmount,
    overdueCustomerCount,
    topOverdueCustomers: overdueCandidates.slice(0, topLimit),
  };
}
