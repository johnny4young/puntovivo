/**
 * Shared numbering-range overlap checks.
 *
 * Extracted out of `ranges.ts` so `select.ts` can verify prefix availability
 * when auto-provisioning internal `NADS` ranges without introducing a
 * `select.ts` <-> `ranges.ts` circular import.
 *
 * @module services/fiscal/numbering/overlap
 */
import { and, eq, gte, lt, sql } from 'drizzle-orm';
import { formatFiscalDocumentNumber } from '@puntovivo/shared/fiscal-numbering';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  fiscalDocuments,
  fiscalNumberingResolutions,
  tenants,
  type FiscalNumberingStatus,
} from '../../../db/schema.js';
import { readCoFiscalSettings, type CoFiscalSettings } from '../packs/co/settings.js';

export const REGISTRY_COUNTRY = 'CO';

export type PrefixedInterval = { prefix: string; interval: [number, number] };

/** Numbers a range has issued or may still issue; closed ranges keep only what they issued. */
export function claimedInterval(range: {
  status: FiscalNumberingStatus;
  fromNumber: number;
  toNumber: number;
  currentNumber: number;
}): [number, number] | null {
  if (range.status === 'active' || range.status === 'scheduled') {
    return [range.fromNumber, range.toNumber];
  }
  return range.currentNumber >= range.fromNumber ? [range.fromNumber, range.currentNumber] : null;
}

export function unissuedInterval(
  from: number,
  to: number,
  current: number
): [number, number] | null {
  const next = Math.max(from, current + 1);
  return next <= to ? [next, to] : null;
}

/**
 * First document number both ranges can issue when `long`'s prefix extends
 * `short`'s with digits: `P` + 11 and `P1` + 1 both read `P11`.
 */
function sharedDocumentNumber(short: PrefixedInterval, long: PrefixedInterval): string | null {
  if (long.prefix.length <= short.prefix.length || !long.prefix.startsWith(short.prefix)) {
    return null;
  }
  const extra = long.prefix.slice(short.prefix.length);
  // A consecutive never starts with zero, so only a digit run from 1 to 9 can be read into it.
  if (!/^[1-9][0-9]*$/u.test(extra)) return null;
  const head = Number(extra);
  const [shortFrom, shortTo] = short.interval;
  const [longFrom, longTo] = long.interval;
  for (let scale = 10; head * scale <= shortTo; scale *= 10) {
    const offset = head * scale;
    const low = Math.max(longFrom, scale / 10, shortFrom - offset);
    const high = Math.min(longTo, scale - 1, shortTo - offset);
    if (low > high) continue;
    return formatFiscalDocumentNumber(long.prefix, low, REGISTRY_COUNTRY);
  }
  return null;
}

export function firstSharedNumber(a: PrefixedInterval, b: PrefixedInterval): string | null {
  return sharedDocumentNumber(a, b) ?? sharedDocumentNumber(b, a);
}

/** The numbers the DIAN contingency range in tenant settings can still issue. */
export function contingencyInterval(co: CoFiscalSettings): PrefixedInterval | null {
  const { contingencyPrefix: prefix, contingencyRangeFrom: from, contingencyRangeTo: to } = co;
  if (!co.contingencyResolutionNumber || !prefix || from === null || to === null) return null;
  const interval = unissuedInterval(from, to, co.contingencyCurrentNumber ?? 0);
  return interval && { prefix, interval };
}

export function tenantContingencyInterval(
  tx: DatabaseInstance,
  tenantId: string
): PrefixedInterval | null {
  const settings = tx
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get()?.settings;
  return contingencyInterval(readCoFiscalSettings((settings ?? {}) as Record<string, unknown>));
}

/** A stored document of the tenant whose unpadded number the new range would print again. */
export function issuedDocumentNumberInRange(
  tx: DatabaseInstance,
  tenantId: string,
  prefix: string,
  [from, to]: [number, number]
): string | null {
  const start = prefix.length + 1;
  const tail = sql`substr(${fiscalDocuments.documentNumber}, ${start})`;
  const rows = tx
    .select({ documentNumber: fiscalDocuments.documentNumber })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        // Byte bounds for prefix plus a leading digit, so the (tenant, number) index narrows the scan.
        gte(fiscalDocuments.documentNumber, `${prefix}1`),
        lt(fiscalDocuments.documentNumber, `${prefix}:`),
        sql`substr(${fiscalDocuments.documentNumber}, 1, ${prefix.length}) = ${prefix}`,
        sql`${tail} GLOB '[1-9]*'`,
        sql`${tail} NOT GLOB '*[^0-9]*'`,
        sql`CAST(${tail} AS INTEGER) BETWEEN ${from} AND ${to}`
      )
    )
    .limit(20)
    .all();
  const match = rows.find(
    row =>
      formatFiscalDocumentNumber(
        prefix,
        Number(row.documentNumber.slice(prefix.length)),
        REGISTRY_COUNTRY
      ) === row.documentNumber
  );
  return match?.documentNumber ?? null;
}

/** Non-throwing check: whether `prefix` + `interval` is completely free for the tenant. */
export function isPrefixFreeForTenant(
  tx: DatabaseInstance,
  tenantId: string,
  prefix: string,
  interval: [number, number]
): boolean {
  const ours: PrefixedInterval = { prefix, interval };
  const peers = tx
    .select({
      prefix: fiscalNumberingResolutions.prefix,
      status: fiscalNumberingResolutions.status,
      fromNumber: fiscalNumberingResolutions.fromNumber,
      toNumber: fiscalNumberingResolutions.toNumber,
      currentNumber: fiscalNumberingResolutions.currentNumber,
    })
    .from(fiscalNumberingResolutions)
    .where(eq(fiscalNumberingResolutions.tenantId, tenantId))
    .all();

  for (const peer of peers) {
    const claimed = claimedInterval(peer);
    if (!claimed) continue;
    if (peer.prefix === prefix) {
      if (interval[0] <= claimed[1] && claimed[0] <= interval[1]) return false;
      continue;
    }
    const open =
      peer.status === 'active' || peer.status === 'scheduled'
        ? unissuedInterval(peer.fromNumber, peer.toNumber, peer.currentNumber)
        : null;
    if (open && firstSharedNumber(ours, { prefix: peer.prefix, interval: open })) {
      return false;
    }
  }

  const contingency = tenantContingencyInterval(tx, tenantId);
  if (contingency) {
    if (contingency.prefix === prefix) {
      if (interval[0] <= contingency.interval[1] && contingency.interval[0] <= interval[1]) {
        return false;
      }
    } else if (firstSharedNumber(ours, contingency)) {
      return false;
    }
  }

  return issuedDocumentNumberInRange(tx, tenantId, prefix, interval) === null;
}
