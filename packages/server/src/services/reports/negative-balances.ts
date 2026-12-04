/**
 * Read-only: the ledger cannot tell an overpayment from an over-reversed return
 * or void, so this only exposes the evidence. Sale reversals are the `adjustment`
 * rows tied to a sale, which only returns and voids write.
 */
import { sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import type { CustomerLedgerKind } from '../../db/schema.js';
import { roundMoney } from '../../lib/money.js';

/** Ledger kind with return/void reversals told apart from manual adjustments. */
export type NegativeBalanceEntryKind = CustomerLedgerKind | 'sale_reversal';

export interface NegativeBalanceRow {
  customerId: string;
  customerName: string;
  customerTaxId: string | null;
  balance: number;
  lastEntryAt: string;
  lastEntryKind: NegativeBalanceEntryKind;
  includesSaleReversal: boolean;
}

export interface NegativeBalancesReport {
  summary: { customerCount: number; totalBalance: number };
  rows: NegativeBalanceRow[];
}

interface RawRow {
  customer_id: string;
  customer_name: string;
  customer_tax_id: string | null;
  balance_cents: number;
  last_entry_at: string;
  last_entry_kind: CustomerLedgerKind;
  last_entry_is_reversal: number;
  includes_sale_reversal: number;
}

// Integer cents keep the running sum exact; julianday() orders both the
// datetime('now') and ISO timestamp shapes the ledger holds, rowid breaks ties.
const negativeBalancesSql = (tenantId: string) => sql`
  WITH ordered AS (
    SELECT
      e.customer_id,
      e.kind,
      e.occurred_at,
      CAST(ROUND(e.amount * 100) AS INTEGER) AS cents,
      (e.kind = 'adjustment' AND e.reference_sale_id IS NOT NULL AND e.amount < 0) AS is_reversal,
      SUM(CAST(ROUND(e.amount * 100) AS INTEGER)) OVER (
        PARTITION BY e.customer_id
        ORDER BY julianday(e.occurred_at), e.rowid
        ROWS UNBOUNDED PRECEDING
      ) AS running_cents,
      ROW_NUMBER() OVER (
        PARTITION BY e.customer_id
        ORDER BY julianday(e.occurred_at), e.rowid
      ) AS seq,
      COUNT(*) OVER (PARTITION BY e.customer_id) AS entry_count
    FROM customer_ledger_entries e
    WHERE e.tenant_id = ${tenantId}
  ),
  latest AS (
    SELECT * FROM ordered WHERE seq = entry_count AND running_cents < 0
  ),
  run_start AS (
    SELECT o.customer_id, MAX(o.seq) AS start_seq
    FROM ordered o
    JOIN latest l ON l.customer_id = o.customer_id
    WHERE o.running_cents < 0 AND o.running_cents - o.cents >= 0
    GROUP BY o.customer_id
  )
  SELECT
    l.customer_id,
    c.name AS customer_name,
    c.tax_id AS customer_tax_id,
    l.running_cents AS balance_cents,
    strftime('%Y-%m-%dT%H:%M:%SZ', l.occurred_at) AS last_entry_at,
    l.kind AS last_entry_kind,
    l.is_reversal AS last_entry_is_reversal,
    EXISTS (
      SELECT 1 FROM ordered o
      WHERE o.customer_id = l.customer_id AND o.seq >= r.start_seq AND o.is_reversal
    ) AS includes_sale_reversal
  FROM latest l
  JOIN run_start r ON r.customer_id = l.customer_id
  JOIN customers c ON c.id = l.customer_id AND c.tenant_id = ${tenantId}
  ORDER BY l.running_cents ASC, c.name COLLATE NOCASE ASC, l.customer_id ASC
`;

/** Every tenant customer with a negative ledger balance, most negative first. */
export function listNegativeCustomerBalances(
  db: DatabaseInstance,
  tenantId: string,
  limit: number
): NegativeBalancesReport {
  const raw = db.all<RawRow>(negativeBalancesSql(tenantId));
  const totalCents = raw.reduce((sum, row) => sum + row.balance_cents, 0);
  return {
    summary: { customerCount: raw.length, totalBalance: roundMoney(totalCents / 100) },
    rows: raw.slice(0, limit).map(row => ({
      customerId: row.customer_id,
      customerName: row.customer_name,
      customerTaxId: row.customer_tax_id,
      balance: roundMoney(row.balance_cents / 100),
      lastEntryAt: row.last_entry_at,
      lastEntryKind: row.last_entry_is_reversal === 1 ? 'sale_reversal' : row.last_entry_kind,
      includesSaleReversal: row.includes_sale_reversal === 1,
    })),
  };
}
