/**
 * Read-only. Sale reversals are the `adjustment` rows returns and voids tie to a
 * sale; both now cap at what the customer owes, so the flag surfaces older ledgers.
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

// Balances round to cents like readCustomerBalance, so a listed balance matches
// the customer ledger; the window pass only runs for customers already below
// zero. julianday() orders both the datetime('now') and ISO timestamp shapes
// the ledger holds, rowid breaks ties.
const negativeBalancesSql = (tenantId: string) => sql`
  WITH negative AS (
    SELECT customer_id
    FROM customer_ledger_entries
    WHERE tenant_id = ${tenantId}
    GROUP BY customer_id
    HAVING ROUND(SUM(amount), 2) < 0
  ),
  running AS (
    SELECT
      e.customer_id,
      e.kind,
      e.occurred_at,
      (e.kind = 'adjustment' AND e.reference_sale_id IS NOT NULL AND e.amount < 0) AS is_reversal,
      CAST(ROUND(ROUND(SUM(e.amount) OVER (
        PARTITION BY e.customer_id
        ORDER BY julianday(e.occurred_at), e.rowid
        ROWS UNBOUNDED PRECEDING
      ), 2) * 100) AS INTEGER) AS running_cents,
      ROW_NUMBER() OVER (
        PARTITION BY e.customer_id
        ORDER BY julianday(e.occurred_at), e.rowid
      ) AS seq,
      COUNT(*) OVER (PARTITION BY e.customer_id) AS entry_count
    FROM customer_ledger_entries e
    JOIN negative n ON n.customer_id = e.customer_id
    WHERE e.tenant_id = ${tenantId}
  ),
  ordered AS (
    SELECT
      *,
      LAG(running_cents, 1, 0) OVER (PARTITION BY customer_id ORDER BY seq) AS previous_cents
    FROM running
  ),
  latest AS (
    SELECT * FROM ordered WHERE seq = entry_count AND running_cents < 0
  ),
  run_start AS (
    SELECT o.customer_id, MAX(o.seq) AS start_seq
    FROM ordered o
    JOIN latest l ON l.customer_id = o.customer_id
    WHERE o.running_cents < 0 AND o.previous_cents >= 0
    GROUP BY o.customer_id
  )
  SELECT
    l.customer_id,
    c.name AS customer_name,
    NULLIF(TRIM(c.tax_id), '') AS customer_tax_id,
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
`;

// SQLite's NOCASE only folds ASCII, so names starting with an accent would sort
// after Z; the tie-break on equal balances runs here instead.
const customerNameCollator = new Intl.Collator('es', { sensitivity: 'base' });

function compareRows(a: RawRow, b: RawRow): number {
  return (
    a.balance_cents - b.balance_cents ||
    customerNameCollator.compare(a.customer_name, b.customer_name) ||
    (a.customer_id < b.customer_id ? -1 : a.customer_id > b.customer_id ? 1 : 0)
  );
}

/** Every tenant customer with a negative ledger balance, most negative first. */
export function listNegativeCustomerBalances(
  db: DatabaseInstance,
  tenantId: string,
  limit: number | 'all'
): NegativeBalancesReport {
  const raw = db.all<RawRow>(negativeBalancesSql(tenantId)).sort(compareRows);
  const totalCents = raw.reduce((sum, row) => sum + row.balance_cents, 0);
  return {
    summary: { customerCount: raw.length, totalBalance: roundMoney(totalCents / 100) },
    rows: (limit === 'all' ? raw : raw.slice(0, limit)).map(row => ({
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
