/**
 * Which numbering range a fiscal document draws its consecutive from.
 *
 * One active range per site, kind and environment (enforced by a partial
 * unique index). When it runs out or expires, the oldest scheduled range that
 * is already in force takes over inside the caller's write transaction.
 *
 * @module services/fiscal/numbering/select
 */
import { and, asc, eq, ne } from 'drizzle-orm';
import { formatFiscalDocumentNumber } from '@puntovivo/shared/fiscal-numbering';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  fiscalDocuments,
  fiscalNumberingResolutions,
  tenants,
  type FiscalDocumentKind,
  type FiscalNumberingEnvironment,
} from '../../../db/schema.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import { writeAuditLog } from '../../audit-logs.js';
import { checkResolutionUsable } from '../orchestrator/helpers.js';
import { readCoFiscalSettings } from '../packs/co/settings.js';
import { colombianDay, toColombianDayBoundary, validityBoundaryMs } from './day-boundary.js';
import { isPrefixFreeForTenant } from './overlap.js';

/** A full `fiscal_numbering_resolutions` row. */
export type NumberingRange = typeof fiscalNumberingResolutions.$inferSelect;

/** Why no range can issue the next consecutive. Same codes the intent path records. */
export type NumberingUnavailableReason =
  | 'numbering_resolution_missing'
  | 'numbering_resolution_exhausted'
  | 'numbering_resolution_not_effective'
  | 'nads_prefix_exhausted';

/**
 * Outcome of a range lookup. `relievedRangeId` is set when the active range
 * was (or, for a peek, would be) replaced by a scheduled one.
 */
export type NumberingSelection =
  | { ok: true; range: NumberingRange; relievedRangeId: string | null }
  | {
      ok: false;
      reason: NumberingUnavailableReason;
      details: Record<string, unknown>;
      range: NumberingRange | null;
    };

/** Coordinates of a lookup. `at` is the document's issue timestamp (ISO). */
export interface NumberingLookup {
  tenantId: string;
  siteId: string;
  kind: FiscalDocumentKind;
  environment: FiscalNumberingEnvironment;
  at: string;
}

/** Ranges are DIAN authorizations, so the tenant's Colombian environment decides which apply. */
export function numberingEnvironmentFromSettings(
  settings: Record<string, unknown> | null | undefined
): FiscalNumberingEnvironment {
  return readCoFiscalSettings(settings).environment;
}

export function readTenantNumberingEnvironment(
  db: DatabaseInstance,
  tenantId: string
): FiscalNumberingEnvironment {
  const row = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  return numberingEnvironmentFromSettings((row?.settings ?? {}) as Record<string, unknown>);
}

function scopeOf(lookup: NumberingLookup) {
  return and(
    eq(fiscalNumberingResolutions.tenantId, lookup.tenantId),
    eq(fiscalNumberingResolutions.siteId, lookup.siteId),
    eq(fiscalNumberingResolutions.kind, lookup.kind),
    eq(fiscalNumberingResolutions.environment, lookup.environment)
  );
}

function missesTechnicalKey(range: NumberingRange): boolean {
  return range.kind === 'FEV' && !range.technicalKey;
}

function terminalStatusOf(range: NumberingRange, at: string): 'exhausted' | 'expired' | null {
  if (range.currentNumber >= range.toNumber) return 'exhausted';
  const requested = Date.parse(at);
  const until = validityBoundaryMs(range.validUntil, 'end');
  if (Number.isFinite(requested) && Number.isFinite(until) && requested > until) return 'expired';
  return null;
}

interface Plan {
  selection: NumberingSelection;
  retire: { range: NumberingRange; status: 'exhausted' | 'expired' } | null;
  promote: NumberingRange | null;
}

function plan(db: DatabaseInstance, lookup: NumberingLookup): Plan {
  const active = db
    .select()
    .from(fiscalNumberingResolutions)
    .where(and(scopeOf(lookup), eq(fiscalNumberingResolutions.status, 'active')))
    .get();

  let failure: Extract<NumberingSelection, { ok: false }> = {
    ok: false,
    reason: 'numbering_resolution_missing',
    details: { siteId: lookup.siteId, kind: lookup.kind, environment: lookup.environment },
    range: null,
  };
  let terminal: 'exhausted' | 'expired' | null = null;
  if (active && missesTechnicalKey(active)) {
    // Issuing would advance the cursor for a document the provider must refuse.
    failure = {
      ...failure,
      details: { ...failure.details, technicalKey: 'missing' },
      range: active,
    };
    return { selection: failure, retire: null, promote: null };
  }
  if (active) {
    const usability = checkResolutionUsable(active, lookup.at);
    if (usability.ok) {
      return {
        selection: { ok: true, range: active, relievedRangeId: null },
        retire: null,
        promote: null,
      };
    }
    failure = { ok: false, reason: usability.reason, details: usability.details, range: active };
    terminal = terminalStatusOf(active, lookup.at);
    // Not yet in force, or a corrupt cursor: nothing to relieve.
    if (terminal === null) return { selection: failure, retire: null, promote: null };
  }

  // Dates are compared in JS: stored values mix date-only and full ISO forms.
  const successor = db
    .select()
    .from(fiscalNumberingResolutions)
    .where(and(scopeOf(lookup), eq(fiscalNumberingResolutions.status, 'scheduled')))
    .orderBy(asc(fiscalNumberingResolutions.createdAt), asc(fiscalNumberingResolutions.id))
    .all()
    .find(
      candidate => !missesTechnicalKey(candidate) && checkResolutionUsable(candidate, lookup.at).ok
    );
  if (!successor) {
    return {
      selection: failure,
      retire: active && terminal ? { range: active, status: terminal } : null,
      promote: null,
    };
  }
  return {
    selection: {
      ok: true,
      range: { ...successor, status: 'active', isActive: true },
      relievedRangeId: active?.id ?? null,
    },
    retire: active && terminal ? { range: active, status: terminal } : null,
    promote: successor,
  };
}

/** Read-only answer to "could a document be numbered now?". Never writes. */
export function peekNumberingRange(
  db: DatabaseInstance,
  lookup: NumberingLookup
): NumberingSelection {
  return plan(db, lookup).selection;
}

const NADS_PREFIX_CANDIDATES: readonly string[] = [
  'NA',
  ...Array.from({ length: 26 }, (_, i) => `NA${String.fromCharCode(65 + i)}`),
];
const NADS_RANGE_FROM = 1;
const NADS_RANGE_TO = 99_999_999;

function autoProvisionNadsRange(
  tx: DatabaseInstance,
  lookup: NumberingLookup & { actorId: string },
  retire: Plan['retire']
): NumberingSelection {
  const now = new Date().toISOString();
  if (retire) {
    const closed = tx
      .update(fiscalNumberingResolutions)
      .set({ status: retire.status, isActive: false, updatedAt: now })
      .where(
        and(
          eq(fiscalNumberingResolutions.id, retire.range.id),
          eq(fiscalNumberingResolutions.tenantId, lookup.tenantId),
          eq(fiscalNumberingResolutions.status, 'active')
        )
      )
      .run();
    if (closed.changes !== 1) relievedConcurrently(retire.range.id);
  }

  const chosenPrefix = NADS_PREFIX_CANDIDATES.find(candidate =>
    isPrefixFreeForTenant(tx, lookup.tenantId, candidate, [NADS_RANGE_FROM, NADS_RANGE_TO])
  );
  if (!chosenPrefix) {
    return {
      ok: false,
      reason: 'nads_prefix_exhausted',
      details: {
        siteId: lookup.siteId,
        kind: lookup.kind,
        environment: lookup.environment,
        candidatesTried: NADS_PREFIX_CANDIDATES.length,
      },
      range: null,
    };
  }

  // Backdate internal NADS validFrom so older pending NADS intents are never blocked.
  const refDay = colombianDay(lookup.at) ?? colombianDay(now) ?? now.slice(0, 10);
  const endDay = `${Number(refDay.slice(0, 4)) + 10}${refDay.slice(4)}`;
  const validFrom = toColombianDayBoundary('2000-01-01', 'start') ?? '2000-01-01T00:00:00-05:00';
  const validUntil = toColombianDayBoundary(endDay, 'end') ?? `${endDay}T23:59:59-05:00`;
  const resolutionDate = toColombianDayBoundary(refDay, 'start') ?? validFrom;
  const siteShort =
    lookup.siteId
      .replace(/[^A-Za-z0-9]/g, '')
      .slice(0, 8)
      .toUpperCase() || 'SITE';

  const inserted: NumberingRange = {
    id: nanoid(),
    tenantId: lookup.tenantId,
    siteId: lookup.siteId,
    kind: 'NADS',
    resolutionNumber: `NADS-INTERNAL-${siteShort}`,
    resolutionDate,
    prefix: chosenPrefix,
    fromNumber: NADS_RANGE_FROM,
    toNumber: NADS_RANGE_TO,
    currentNumber: 0,
    technicalKey: null,
    environment: lookup.environment,
    validFrom,
    validUntil,
    status: 'active',
    isActive: true,
    createdBy: lookup.actorId,
    retiredBy: null,
    retiredAt: null,
    retireReason: null,
    createdAt: now,
    updatedAt: now,
  };
  tx.insert(fiscalNumberingResolutions).values(inserted).run();

  return {
    ok: true,
    range: inserted,
    relievedRangeId: retire?.range.id ?? null,
  };
}

/**
 * Pick the range for the next consecutive and apply any relief: the spent
 * range is closed and its successor promoted in `tx`, with an audit row. Call
 * it inside the write transaction that advances `current_number`, so the
 * relief commits or rolls back with the document.
 */
export function selectNumberingRange(
  tx: DatabaseInstance,
  lookup: NumberingLookup & { actorId: string }
): NumberingSelection {
  const { selection, retire, promote } = plan(tx, lookup);
  if (!selection.ok && lookup.kind === 'NADS') {
    // Auto-provision or renew internal NADS range when missing, expired, or exhausted.
    if (selection.range === null || retire !== null) {
      return autoProvisionNadsRange(tx, lookup, retire);
    }
  }
  if (!selection.ok || !promote) return selection;

  const now = new Date().toISOString();
  if (retire) {
    const closed = tx
      .update(fiscalNumberingResolutions)
      .set({ status: retire.status, isActive: false, updatedAt: now })
      .where(
        and(
          eq(fiscalNumberingResolutions.id, retire.range.id),
          eq(fiscalNumberingResolutions.tenantId, lookup.tenantId),
          eq(fiscalNumberingResolutions.status, 'active')
        )
      )
      .run();
    if (closed.changes !== 1) relievedConcurrently(retire.range.id);
  }
  const promoted = tx
    .update(fiscalNumberingResolutions)
    .set({ status: 'active', isActive: true, updatedAt: now })
    .where(
      and(
        eq(fiscalNumberingResolutions.id, promote.id),
        eq(fiscalNumberingResolutions.tenantId, lookup.tenantId),
        eq(fiscalNumberingResolutions.status, 'scheduled')
      )
    )
    .run();
  if (promoted.changes !== 1) relievedConcurrently(promote.id);

  writeAuditLog({
    tx,
    tenantId: lookup.tenantId,
    actorId: lookup.actorId,
    action: 'fiscal_numbering.relieve',
    resourceType: 'fiscal_numbering_range',
    resourceId: promote.id,
    before: retire ? { rangeId: retire.range.id, status: 'active' } : null,
    after: {
      rangeId: promote.id,
      status: 'active',
      ...(retire ? { relievedRangeId: retire.range.id, relievedStatus: retire.status } : {}),
    },
    metadata: { siteId: lookup.siteId, kind: lookup.kind, environment: lookup.environment },
  });
  return { ...selection, range: { ...selection.range, updatedAt: now } };
}

function relievedConcurrently(rangeId: string): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'FISCAL_SEQUENTIAL_NOT_ADVANCED',
    message: 'Fiscal numbering range changed while it was being relieved',
    details: { resolutionId: rangeId },
  });
}

/**
 * First number from `from` to `to` that no stored document of the tenant
 * carries; null when the rest of the range is taken. Numbers a range whose
 * prefix reads into this one already printed are skipped, not reissued.
 */
export function firstFreeFiscalNumber(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    prefix: string;
    from: number;
    to: number;
    countryCode: string;
    exceptDocumentId?: string;
  }
): { consecutive: number; documentNumber: string } | null {
  for (let consecutive = args.from; consecutive <= args.to; consecutive++) {
    const documentNumber = formatFiscalDocumentNumber(args.prefix, consecutive, args.countryCode);
    if (!fiscalDocumentNumberTaken(tx, args.tenantId, documentNumber, args.exceptDocumentId)) {
      return { consecutive, documentNumber };
    }
  }
  return null;
}

/** Next free consecutive of a selected range, or null when every remaining number is taken. */
export function nextFiscalNumber(
  tx: DatabaseInstance,
  tenantId: string,
  resolution: Pick<NumberingRange, 'prefix' | 'currentNumber' | 'toNumber'>,
  countryCode: string
): { consecutive: number; documentNumber: string } | null {
  return firstFreeFiscalNumber(tx, {
    tenantId,
    prefix: resolution.prefix,
    from: resolution.currentNumber + 1,
    to: resolution.toNumber,
    countryCode,
  });
}

/**
 * Whether the tenant already holds a document with this number. Ranges whose
 * prefixes read into each other can reach the same number from two sides.
 */
export function fiscalDocumentNumberTaken(
  tx: DatabaseInstance,
  tenantId: string,
  documentNumber: string,
  exceptDocumentId?: string
): boolean {
  return (
    tx
      .select({ id: fiscalDocuments.id })
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.tenantId, tenantId),
          eq(fiscalDocuments.documentNumber, documentNumber),
          exceptDocumentId === undefined ? undefined : ne(fiscalDocuments.id, exceptDocumentId)
        )
      )
      .get() !== undefined
  );
}

/**
 * Advances `current_number` inside the caller's write transaction using an
 * optimistic compare-and-swap scoped to `(id, tenantId, siteId, kind, currentNumber)`.
 */
export function advanceFiscalConsecutive(
  tx: DatabaseInstance,
  args: {
    resolution: Pick<NumberingRange, 'id' | 'currentNumber' | 'toNumber'>;
    /** The number issued; skipped numbers before it are spent with it. */
    consecutive: number;
    tenantId: string;
    siteId: string;
    kind: FiscalDocumentKind;
    now: string;
  }
): { consecutive: number } {
  const { consecutive } = args;
  // Only a number this range has not issued yet can be issued.
  const inRange =
    consecutive > args.resolution.currentNumber && consecutive <= args.resolution.toNumber;
  const changes = !inRange
    ? 0
    : tx
        .update(fiscalNumberingResolutions)
        .set({ currentNumber: consecutive, updatedAt: args.now })
        .where(
          and(
            eq(fiscalNumberingResolutions.id, args.resolution.id),
            eq(fiscalNumberingResolutions.tenantId, args.tenantId),
            eq(fiscalNumberingResolutions.siteId, args.siteId),
            eq(fiscalNumberingResolutions.kind, args.kind),
            eq(fiscalNumberingResolutions.currentNumber, args.resolution.currentNumber)
          )
        )
        .run().changes;
  if (changes !== 1) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'FISCAL_SEQUENTIAL_NOT_ADVANCED',
      message: 'Fiscal numbering resolution was not advanced',
      details: {
        resolutionId: args.resolution.id,
        tenantId: args.tenantId,
        siteId: args.siteId,
        kind: args.kind,
        expectedConsecutive: consecutive,
      },
    });
  }
  return { consecutive };
}
