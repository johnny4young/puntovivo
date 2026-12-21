/**
 * Registration and lifecycle of DIAN numbering ranges.
 *
 * A range is immutable once registered: mistakes are corrected by retiring it
 * (or deleting it while no number was issued) and registering a new one.
 *
 * @module services/fiscal/numbering/ranges
 */
import { and, asc, count, desc, eq, gte, inArray, lt, min, sql } from 'drizzle-orm';
import { formatFiscalDocumentNumber } from '@puntovivo/shared/fiscal-numbering';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  fiscalDocuments,
  fiscalNumberingResolutions,
  sites,
  tenantLocaleSettings,
  tenants,
  type FiscalNumberingEnvironment,
  type FiscalNumberingStatus,
} from '../../../db/schema.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import { writeAuditLog } from '../../audit-logs.js';
import {
  checkResolutionUsable,
  isCountryFiscalEnabled,
  isDianFlagOn,
} from '../orchestrator/helpers.js';
import { readCoFiscalSettings, type CoFiscalSettings } from '../packs/co/settings.js';
import { colombianDay, toColombianDayBoundary, validityBoundaryMs } from './day-boundary.js';
import {
  numberingEnvironmentFromSettings,
  readTenantNumberingEnvironment,
  type NumberingRange,
} from './select.js';

/** Kinds that need a DIAN authorization; credit and debit notes number internally. */
export const AUTHORIZED_NUMBERING_KINDS = ['DEE', 'FEV'] as const;
export type AuthorizedNumberingKind = (typeof AUTHORIZED_NUMBERING_KINDS)[number];

export const NUMBERING_PREFIX_PATTERN = /^[A-Z0-9]{1,4}$/u;
const MAX_VALIDITY_YEARS = 2;
export { toColombianDayBoundary };

/**
 * True when `validUntil` is no more than two years after `validFrom`. Compared
 * as calendar days: the stored bounds are the start and the end of their days,
 * so comparing instants would reject a resolution of exactly two years.
 */
export function withinMaxValidity(validFrom: string, validUntil: string): boolean {
  const from = colombianDay(validFrom);
  const until = colombianDay(validUntil);
  if (!from || !until) return false;
  const limit = `${Number(from.slice(0, 4)) + MAX_VALIDITY_YEARS}${from.slice(4)}`;
  return until <= limit;
}
const USAGE_WINDOW_DAYS = 14;
const DAY_MS = 86_400_000;

/** Fields of a new range, in the order of the DIAN authorization. */
export interface CreateNumberingRangeInput {
  siteId: string;
  kind: AuthorizedNumberingKind;
  resolutionNumber: string;
  resolutionDate: string;
  /** Empty only when the tenant has a single active site. */
  prefix: string;
  fromNumber: number;
  toNumber: number;
  validFrom: string;
  validUntil: string;
  /** Required for FEV, ignored for DEE. */
  technicalKey?: string | null | undefined;
  environment: FiscalNumberingEnvironment;
  /** Last number already issued with another system; needs `openingReason`. */
  lastIssuedNumber?: number | null | undefined;
  openingReason?: string | null | undefined;
}

/** Range as the API returns it: technical key masked, consumption derived. */
export interface NumberingRangeView {
  id: string;
  siteId: string;
  siteName: string;
  kind: NumberingRange['kind'];
  resolutionNumber: string;
  resolutionDate: string | null;
  prefix: string;
  fromNumber: number;
  toNumber: number;
  currentNumber: number;
  /** Next consecutive this range would issue, or null once spent. */
  nextNumber: number | null;
  remaining: number;
  environment: FiscalNumberingEnvironment;
  validFrom: string;
  validUntil: string;
  status: FiscalNumberingStatus;
  /** Last four characters only; the full key never leaves the server. */
  technicalKeyHint: string | null;
  issuedCount: number;
  createdAt: string;
  retiredAt: string | null;
  retireReason: string | null;
}

/** Consumption figures behind the expiry and exhaustion alerts. */
export interface NumberingRangeUsage {
  rangeId: string;
  siteId: string;
  kind: NumberingRange['kind'];
  remaining: number;
  /** Share of the range still available, 0..1. */
  remainingRatio: number;
  /** Whole days until `validUntil`; negative once expired. */
  daysUntilExpiry: number;
  /** Documents per day over the last 14 days. */
  dailyAverage: number;
  /** Days of numbers left at `dailyAverage`; null when nothing was issued lately. */
  daysOfStockLeft: number | null;
  /** A scheduled range of the same site and kind that is in force when this one expires. */
  hasScheduledSuccessor: boolean;
  siteName: string;
  /** Null while nothing is due, or while the tenant has DIAN issuing off. */
  alert: NumberingAlert | null;
}

/** Why a range needs attention; `critical` means it can stop issuing within days. */
export interface NumberingAlert {
  level: 'warning' | 'critical';
  reason: 'expiry' | 'consumption';
}

/** Default thresholds for range alerts. */
export const NUMBERING_ALERT_THRESHOLDS = {
  expiryWarningDays: 30,
  /** Lead time DIAN asks for when requesting a new authorization. */
  expiryCriticalBusinessDays: 15,
  remainingWarningRatio: 0.2,
  remainingCriticalRatio: 0.05,
  stockCriticalDays: 3,
} as const;

/** Monday-to-Friday days from `from` up to `until`; public holidays are not discounted. */
export function businessDaysBetween(from: string, until: string): number {
  const end = validityBoundaryMs(until, 'end');
  let days = 0;
  for (let cursor = Date.parse(from) + DAY_MS; cursor <= end; cursor += DAY_MS) {
    // Weekday as seen in Colombia (UTC-5, no DST).
    const weekday = new Date(cursor - 5 * 3_600_000).getUTCDay();
    if (weekday !== 0 && weekday !== 6) days += 1;
  }
  return days;
}

/** Classify a range against the default thresholds; expiry outranks consumption at equal level. */
export function classifyNumberingAlert(
  usage: Pick<NumberingRangeUsage, 'remainingRatio' | 'daysUntilExpiry' | 'daysOfStockLeft'>,
  businessDaysUntilExpiry: number
): NumberingAlert | null {
  const t = NUMBERING_ALERT_THRESHOLDS;
  if (businessDaysUntilExpiry <= t.expiryCriticalBusinessDays) {
    return { level: 'critical', reason: 'expiry' };
  }
  if (
    usage.remainingRatio < t.remainingCriticalRatio ||
    (usage.daysOfStockLeft !== null && usage.daysOfStockLeft < t.stockCriticalDays)
  ) {
    return { level: 'critical', reason: 'consumption' };
  }
  if (usage.daysUntilExpiry <= t.expiryWarningDays) return { level: 'warning', reason: 'expiry' };
  if (usage.remainingRatio < t.remainingWarningRatio) {
    return { level: 'warning', reason: 'consumption' };
  }
  return null;
}

function invalid(field: string, reason: string): never {
  throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'FISCAL_NUMBERING_RANGE_INVALID',
    message: `Numbering range ${field} is invalid`,
    details: { field, reason },
  });
}

function locked(reason: string, details: Record<string, unknown> = {}): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'FISCAL_NUMBERING_RANGE_LOCKED',
    message: 'The numbering range cannot change in its current state',
    details: { reason, ...details },
  });
}

function maskTechnicalKey(key: string | null): string | null {
  if (!key) return null;
  return key.slice(-4);
}

function countActiveSites(db: DatabaseInstance, tenantId: string): number {
  return (
    db
      .select({ value: count() })
      .from(sites)
      .where(and(eq(sites.tenantId, tenantId), eq(sites.isActive, true)))
      .get()?.value ?? 0
  );
}

/** Numbers a range has issued or may still issue; closed ranges keep only what they issued. */
function claimedInterval(range: {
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

// The registry holds DIAN resolutions, so its numbers follow the Colombian format.
const REGISTRY_COUNTRY = 'CO';

function rangeOverlap(details: Record<string, unknown>): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'FISCAL_NUMBERING_RANGE_OVERLAP',
    message: 'The range shares document numbers with another registered range',
    details,
  });
}

type PrefixedInterval = { prefix: string; interval: [number, number] };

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

function firstSharedNumber(a: PrefixedInterval, b: PrefixedInterval): string | null {
  return sharedDocumentNumber(a, b) ?? sharedDocumentNumber(b, a);
}

function unissued(from: number, to: number, current: number): [number, number] | null {
  const next = Math.max(from, current + 1);
  return next <= to ? [next, to] : null;
}

/** The numbers the DIAN contingency range in tenant settings can still issue. */
function contingencyInterval(co: CoFiscalSettings): PrefixedInterval | null {
  const { contingencyPrefix: prefix, contingencyRangeFrom: from, contingencyRangeTo: to } = co;
  if (!co.contingencyResolutionNumber || !prefix || from === null || to === null) return null;
  const interval = unissued(from, to, co.contingencyCurrentNumber ?? 0);
  return interval && { prefix, interval };
}

function tenantContingencyInterval(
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

/** Refuses a contingency range whose remaining numbers the registry or a stored document repeats. */
export function assertContingencyRangeFree(
  tx: DatabaseInstance,
  tenantId: string,
  co: CoFiscalSettings
): void {
  const contingency = contingencyInterval(co);
  if (contingency) assertRegistryFree(tx, tenantId, contingency);
}

/** A stored document of the tenant whose unpadded number the new range would print again. */
function issuedDocumentNumberInRange(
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

/** Refuses numbers a registered range can still issue or a stored document already carries. */
function assertRegistryFree(tx: DatabaseInstance, tenantId: string, ours: PrefixedInterval): void {
  const peers = tx
    .select({
      id: fiscalNumberingResolutions.id,
      prefix: fiscalNumberingResolutions.prefix,
      status: fiscalNumberingResolutions.status,
      fromNumber: fiscalNumberingResolutions.fromNumber,
      toNumber: fiscalNumberingResolutions.toNumber,
      currentNumber: fiscalNumberingResolutions.currentNumber,
    })
    // Document numbers are unique per tenant, whatever the kind or environment.
    .from(fiscalNumberingResolutions)
    .where(eq(fiscalNumberingResolutions.tenantId, tenantId))
    .all();
  for (const peer of peers) {
    const claimed = claimedInterval(peer);
    if (!claimed) continue;
    if (peer.prefix === ours.prefix) {
      if (ours.interval[0] <= claimed[1] && claimed[0] <= ours.interval[1]) {
        rangeOverlap({ conflictingRangeId: peer.id });
      }
      continue;
    }
    // Numbers already issued are judged by the stored documents below.
    const open =
      peer.status === 'active' || peer.status === 'scheduled'
        ? unissued(peer.fromNumber, peer.toNumber, peer.currentNumber)
        : null;
    const shared = open && firstSharedNumber(ours, { prefix: peer.prefix, interval: open });
    if (shared) rangeOverlap({ conflictingRangeId: peer.id, documentNumber: shared });
  }
  const issued = issuedDocumentNumberInRange(tx, tenantId, ours.prefix, ours.interval);
  if (issued) rangeOverlap({ documentNumber: issued });
}

/** Validation 1-8 of the design, against the caller's transaction. */
function validateNewRange(
  tx: DatabaseInstance,
  tenantId: string,
  input: CreateNumberingRangeInput
): { prefix: string; currentNumber: number; technicalKey: string | null } {
  const prefix = input.prefix.trim().toUpperCase();
  if (prefix === '') {
    if (countActiveSites(tx, tenantId) > 1) invalid('prefix', 'required_with_multiple_sites');
  } else if (!NUMBERING_PREFIX_PATTERN.test(prefix)) {
    invalid('prefix', 'format');
  }
  if (!input.resolutionNumber.trim()) invalid('resolutionNumber', 'required');
  if (!Number.isSafeInteger(input.fromNumber) || input.fromNumber < 1) {
    invalid('fromNumber', 'min');
  }
  if (!Number.isSafeInteger(input.toNumber) || input.toNumber < input.fromNumber) {
    invalid('toNumber', 'below_from');
  }

  const resolutionDate = Date.parse(input.resolutionDate);
  const validFrom = Date.parse(input.validFrom);
  const validUntil = Date.parse(input.validUntil);
  if (!Number.isFinite(resolutionDate)) invalid('resolutionDate', 'format');
  if (!Number.isFinite(validFrom)) invalid('validFrom', 'format');
  if (!Number.isFinite(validUntil)) invalid('validUntil', 'format');
  if (validUntil <= validFrom) invalid('validUntil', 'not_after_valid_from');
  if (!withinMaxValidity(input.validFrom, input.validUntil)) {
    invalid('validUntil', 'longer_than_two_years');
  }

  const technicalKey = input.kind === 'FEV' ? (input.technicalKey?.trim() ?? '') : null;
  if (technicalKey === '') invalid('technicalKey', 'required_for_fev');

  let currentNumber = input.fromNumber - 1;
  if (input.lastIssuedNumber !== null && input.lastIssuedNumber !== undefined) {
    if (
      !Number.isSafeInteger(input.lastIssuedNumber) ||
      input.lastIssuedNumber < input.fromNumber ||
      input.lastIssuedNumber >= input.toNumber
    ) {
      invalid('lastIssuedNumber', 'outside_range');
    }
    if (!input.openingReason?.trim()) invalid('openingReason', 'required');
    currentNumber = input.lastIssuedNumber;
  }

  // The new range claims only what it will issue: numbers before the declared
  // last one were issued elsewhere, possibly by a retired range.
  const candidate: [number, number] = [currentNumber + 1, input.toNumber];
  const ours = { prefix, interval: candidate };
  assertRegistryFree(tx, tenantId, ours);
  const contingency = tenantContingencyInterval(tx, tenantId);
  if (contingency) {
    const shared =
      contingency.prefix === prefix
        ? candidate[0] <= contingency.interval[1] && contingency.interval[0] <= candidate[1]
        : firstSharedNumber(ours, contingency);
    if (shared) {
      rangeOverlap({
        conflictingRange: 'contingency',
        ...(typeof shared === 'string' ? { documentNumber: shared } : {}),
      });
    }
  }
  return { prefix, currentNumber, technicalKey };
}

function loadRange(tx: DatabaseInstance, tenantId: string, id: string): NumberingRange {
  const range = tx
    .select()
    .from(fiscalNumberingResolutions)
    .where(
      and(eq(fiscalNumberingResolutions.id, id), eq(fiscalNumberingResolutions.tenantId, tenantId))
    )
    .get();
  if (!range) {
    throwServerError({
      trpcCode: 'NOT_FOUND',
      errorCode: 'FISCAL_NUMBERING_RANGE_NOT_FOUND',
      message: 'Numbering range not found',
    });
  }
  return range;
}

function activeRangeOf(tx: DatabaseInstance, range: NumberingRange): NumberingRange | undefined {
  return tx
    .select()
    .from(fiscalNumberingResolutions)
    .where(
      and(
        eq(fiscalNumberingResolutions.tenantId, range.tenantId),
        eq(fiscalNumberingResolutions.siteId, range.siteId),
        eq(fiscalNumberingResolutions.kind, range.kind),
        eq(fiscalNumberingResolutions.environment, range.environment),
        eq(fiscalNumberingResolutions.status, 'active')
      )
    )
    .get();
}

/** Audit snapshot without the technical key. */
function auditSnapshot(range: NumberingRange) {
  return {
    siteId: range.siteId,
    kind: range.kind,
    resolutionNumber: range.resolutionNumber,
    resolutionDate: range.resolutionDate,
    prefix: range.prefix,
    fromNumber: range.fromNumber,
    toNumber: range.toNumber,
    currentNumber: range.currentNumber,
    environment: range.environment,
    validFrom: range.validFrom,
    validUntil: range.validUntil,
    status: range.status,
  };
}

/**
 * Register a range. It goes live at once only when the site has no active
 * range of that kind, it is already in force and it matches the tenant's
 * environment; otherwise it waits as `scheduled`.
 */
export function createNumberingRange(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    input: CreateNumberingRangeInput;
    now?: string;
    /** Environment the tenant is about to switch to in the same transaction. */
    tenantEnvironment?: FiscalNumberingEnvironment;
  }
): NumberingRange {
  const { tenantId, actorId } = args;
  const now = args.now ?? new Date().toISOString();
  // Store whole Colombian days; an unparseable value stays raw so validation names the field.
  const input: CreateNumberingRangeInput = {
    ...args.input,
    resolutionDate:
      toColombianDayBoundary(args.input.resolutionDate, 'start') ?? args.input.resolutionDate,
    validFrom: toColombianDayBoundary(args.input.validFrom, 'start') ?? args.input.validFrom,
    validUntil: toColombianDayBoundary(args.input.validUntil, 'end') ?? args.input.validUntil,
  };
  const { prefix, currentNumber, technicalKey } = validateNewRange(tx, tenantId, input);

  const draft: NumberingRange = {
    id: nanoid(),
    tenantId,
    siteId: input.siteId,
    kind: input.kind,
    resolutionNumber: input.resolutionNumber.trim(),
    resolutionDate: input.resolutionDate,
    prefix,
    fromNumber: input.fromNumber,
    toNumber: input.toNumber,
    currentNumber,
    technicalKey,
    environment: input.environment,
    validFrom: input.validFrom,
    validUntil: input.validUntil,
    status: 'scheduled',
    isActive: false,
    createdBy: actorId,
    retiredBy: null,
    retiredAt: null,
    retireReason: null,
    createdAt: now,
    updatedAt: now,
  };
  const goesLive =
    input.environment ===
      (args.tenantEnvironment ?? readTenantNumberingEnvironment(tx, tenantId)) &&
    !activeRangeOf(tx, draft) &&
    checkResolutionUsable(draft, now).ok;
  const range: NumberingRange = goesLive ? { ...draft, status: 'active', isActive: true } : draft;
  tx.insert(fiscalNumberingResolutions).values(range).run();

  writeAuditLog({
    tx,
    tenantId,
    actorId,
    action: 'fiscal_numbering.create',
    resourceType: 'fiscal_numbering_range',
    resourceId: range.id,
    after: auditSnapshot(range),
    metadata: input.openingReason?.trim()
      ? { openingReason: input.openingReason.trim(), lastIssuedNumber: currentNumber }
      : null,
  });
  return range;
}

/** Put a scheduled range live now, retiring the one it replaces. */
export function activateNumberingRange(
  tx: DatabaseInstance,
  args: { tenantId: string; actorId: string; id: string; now?: string }
): NumberingRange {
  const now = args.now ?? new Date().toISOString();
  const range = loadRange(tx, args.tenantId, args.id);
  if (range.status !== 'scheduled') locked('not_scheduled', { status: range.status });
  if (range.environment !== readTenantNumberingEnvironment(tx, args.tenantId)) {
    locked('environment_mismatch', { environment: range.environment });
  }
  const usability = checkResolutionUsable(range, now);
  if (!usability.ok) locked(usability.reason, usability.details);

  const previous = activeRangeOf(tx, range);
  if (previous) {
    tx.update(fiscalNumberingResolutions)
      .set({
        status: 'retired',
        isActive: false,
        retiredBy: args.actorId,
        retiredAt: now,
        retireReason: 'replaced',
        updatedAt: now,
      })
      .where(
        and(
          eq(fiscalNumberingResolutions.id, previous.id),
          eq(fiscalNumberingResolutions.tenantId, args.tenantId),
          eq(fiscalNumberingResolutions.status, 'active')
        )
      )
      .run();
  }
  tx.update(fiscalNumberingResolutions)
    .set({ status: 'active', isActive: true, updatedAt: now })
    .where(
      and(
        eq(fiscalNumberingResolutions.id, range.id),
        eq(fiscalNumberingResolutions.tenantId, args.tenantId)
      )
    )
    .run();

  writeAuditLog({
    tx,
    tenantId: args.tenantId,
    actorId: args.actorId,
    action: 'fiscal_numbering.activate',
    resourceType: 'fiscal_numbering_range',
    resourceId: range.id,
    before: { status: range.status, replacedRangeId: previous?.id ?? null },
    after: { status: 'active' },
  });
  return { ...range, status: 'active', isActive: true, updatedAt: now };
}

/** Withdraw a scheduled or active range for good. The reason is mandatory. */
export function retireNumberingRange(
  tx: DatabaseInstance,
  args: { tenantId: string; actorId: string; id: string; reason: string; now?: string }
): NumberingRange {
  const now = args.now ?? new Date().toISOString();
  const reason = args.reason.trim();
  if (!reason) invalid('reason', 'required');
  const range = loadRange(tx, args.tenantId, args.id);
  if (range.status !== 'scheduled' && range.status !== 'active') {
    locked('already_closed', { status: range.status });
  }
  tx.update(fiscalNumberingResolutions)
    .set({
      status: 'retired',
      isActive: false,
      retiredBy: args.actorId,
      retiredAt: now,
      retireReason: reason,
      updatedAt: now,
    })
    .where(
      and(
        eq(fiscalNumberingResolutions.id, range.id),
        eq(fiscalNumberingResolutions.tenantId, args.tenantId)
      )
    )
    .run();
  writeAuditLog({
    tx,
    tenantId: args.tenantId,
    actorId: args.actorId,
    action: 'fiscal_numbering.retire',
    resourceType: 'fiscal_numbering_range',
    resourceId: range.id,
    before: { status: range.status },
    after: { status: 'retired' },
    metadata: { reason },
  });
  return {
    ...range,
    status: 'retired',
    isActive: false,
    retiredBy: args.actorId,
    retiredAt: now,
    retireReason: reason,
    updatedAt: now,
  };
}

/** Delete a range that never issued a number and no document references. */
export function removeNumberingRange(
  tx: DatabaseInstance,
  args: { tenantId: string; actorId: string; id: string }
): void {
  const range = loadRange(tx, args.tenantId, args.id);
  const referenced = tx
    .select({ id: fiscalDocuments.id })
    .from(fiscalDocuments)
    .where(
      and(eq(fiscalDocuments.tenantId, args.tenantId), eq(fiscalDocuments.resolutionId, range.id))
    )
    .limit(1)
    .get();
  if (range.currentNumber !== range.fromNumber - 1 || referenced) {
    locked('numbers_issued', { currentNumber: range.currentNumber });
  }
  tx.delete(fiscalNumberingResolutions)
    .where(
      and(
        eq(fiscalNumberingResolutions.id, range.id),
        eq(fiscalNumberingResolutions.tenantId, args.tenantId)
      )
    )
    .run();
  writeAuditLog({
    tx,
    tenantId: args.tenantId,
    actorId: args.actorId,
    action: 'fiscal_numbering.delete',
    resourceType: 'fiscal_numbering_range',
    resourceId: range.id,
    before: auditSnapshot(range),
  });
}

function issuedCounts(
  db: DatabaseInstance,
  tenantId: string,
  rangeIds: string[],
  since?: string
): Map<string, number> {
  if (rangeIds.length === 0) return new Map();
  const rows = db
    .select({ rangeId: fiscalDocuments.resolutionId, value: count() })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        inArray(fiscalDocuments.resolutionId, rangeIds),
        ...(since ? [gte(fiscalDocuments.emittedAt, since)] : [])
      )
    )
    .groupBy(fiscalDocuments.resolutionId)
    .all();
  return new Map(rows.map(row => [row.rangeId, row.value]));
}

/** When each range issued its first document. */
function firstIssuedAt(
  db: DatabaseInstance,
  tenantId: string,
  rangeIds: string[]
): Map<string, string> {
  if (rangeIds.length === 0) return new Map();
  const rows = db
    .select({ rangeId: fiscalDocuments.resolutionId, first: min(fiscalDocuments.emittedAt) })
    .from(fiscalDocuments)
    .where(
      and(eq(fiscalDocuments.tenantId, tenantId), inArray(fiscalDocuments.resolutionId, rangeIds))
    )
    .groupBy(fiscalDocuments.resolutionId)
    .all();
  return new Map(rows.flatMap(row => (row.first ? [[row.rangeId, row.first] as const] : [])));
}

/** DIAN ranges of the tenant (optionally one site), newest first within each site. */
export function listNumberingRanges(
  db: DatabaseInstance,
  args: { tenantId: string; siteId?: string | undefined }
): NumberingRangeView[] {
  const rows = db
    .select({ range: fiscalNumberingResolutions, siteName: sites.name })
    .from(fiscalNumberingResolutions)
    .innerJoin(
      sites,
      and(eq(sites.id, fiscalNumberingResolutions.siteId), eq(sites.tenantId, args.tenantId))
    )
    .where(
      and(
        eq(fiscalNumberingResolutions.tenantId, args.tenantId),
        inArray(fiscalNumberingResolutions.kind, AUTHORIZED_NUMBERING_KINDS),
        ...(args.siteId ? [eq(fiscalNumberingResolutions.siteId, args.siteId)] : [])
      )
    )
    .orderBy(
      asc(sites.name),
      asc(fiscalNumberingResolutions.kind),
      desc(fiscalNumberingResolutions.createdAt)
    )
    .all();
  const counts = issuedCounts(
    db,
    args.tenantId,
    rows.map(row => row.range.id)
  );
  return rows.map(({ range, siteName }) => {
    const remaining = Math.max(
      0,
      range.toNumber - Math.max(range.currentNumber, range.fromNumber - 1)
    );
    return {
      id: range.id,
      siteId: range.siteId,
      siteName,
      kind: range.kind,
      resolutionNumber: range.resolutionNumber,
      resolutionDate: range.resolutionDate,
      prefix: range.prefix,
      fromNumber: range.fromNumber,
      toNumber: range.toNumber,
      currentNumber: range.currentNumber,
      nextNumber: remaining > 0 ? Math.max(range.currentNumber, range.fromNumber - 1) + 1 : null,
      remaining,
      environment: range.environment,
      validFrom: range.validFrom,
      validUntil: range.validUntil,
      status: range.status,
      technicalKeyHint: maskTechnicalKey(range.technicalKey),
      issuedCount: counts.get(range.id) ?? 0,
      createdAt: range.createdAt,
      retiredAt: range.retiredAt,
      retireReason: range.retireReason,
    };
  });
}

/** Consumption of each active DIAN range in the tenant's environment. */
export function getNumberingUsage(
  db: DatabaseInstance,
  args: { tenantId: string; siteId?: string | undefined; now?: string }
): NumberingRangeUsage[] {
  const now = args.now ?? new Date().toISOString();
  const settings = (db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, args.tenantId))
    .get()?.settings ?? {}) as Record<string, unknown>;
  const environment = numberingEnvironmentFromSettings(settings);
  // A range running out only matters while the tenant issues DIAN documents.
  const country = db
    .select({ code: tenantLocaleSettings.countryCode })
    .from(tenantLocaleSettings)
    .where(eq(tenantLocaleSettings.tenantId, args.tenantId))
    .get()?.code;
  const alertsOn =
    country === 'CO' && isDianFlagOn(settings) && isCountryFiscalEnabled(settings, 'CO');
  const siteNames = new Map(
    db
      .select({ id: sites.id, name: sites.name })
      .from(sites)
      .where(eq(sites.tenantId, args.tenantId))
      .all()
      .map(site => [site.id, site.name])
  );
  const ranges = db
    .select()
    .from(fiscalNumberingResolutions)
    .where(
      and(
        eq(fiscalNumberingResolutions.tenantId, args.tenantId),
        eq(fiscalNumberingResolutions.environment, environment),
        inArray(fiscalNumberingResolutions.kind, AUTHORIZED_NUMBERING_KINDS),
        inArray(fiscalNumberingResolutions.status, ['active', 'scheduled']),
        ...(args.siteId ? [eq(fiscalNumberingResolutions.siteId, args.siteId)] : [])
      )
    )
    .all();
  const active = ranges.filter(range => range.status === 'active');
  const since = new Date(Date.parse(now) - USAGE_WINDOW_DAYS * DAY_MS).toISOString();
  const firstIssued = firstIssuedAt(
    db,
    args.tenantId,
    active.map(range => range.id)
  );
  const recent = issuedCounts(
    db,
    args.tenantId,
    active.map(range => range.id),
    since
  );
  return active.map(range => {
    const size = range.toNumber - range.fromNumber + 1;
    const remaining = Math.max(
      0,
      range.toNumber - Math.max(range.currentNumber, range.fromNumber - 1)
    );
    // A range in use for less than the window averages over the days it was in use.
    const firstAt = Date.parse(firstIssued.get(range.id) ?? now);
    const windowDays = Math.min(
      USAGE_WINDOW_DAYS,
      Math.max(1, (Date.parse(now) - Math.max(firstAt, Date.parse(since))) / DAY_MS)
    );
    const dailyAverage = (recent.get(range.id) ?? 0) / windowDays;
    const figures = {
      remaining,
      remainingRatio: size > 0 ? remaining / size : 0,
      daysUntilExpiry: Math.floor(
        (validityBoundaryMs(range.validUntil, 'end') - Date.parse(now)) / DAY_MS
      ),
      dailyAverage,
      daysOfStockLeft: dailyAverage > 0 ? remaining / dailyAverage : null,
    };
    return {
      rangeId: range.id,
      siteId: range.siteId,
      siteName: siteNames.get(range.siteId) ?? '',
      kind: range.kind,
      ...figures,
      // A successor counts only if it leaves no gap: the next day starts 1 ms after this range ends.
      hasScheduledSuccessor: ranges.some(
        other =>
          other.status === 'scheduled' &&
          other.siteId === range.siteId &&
          other.kind === range.kind &&
          other.id !== range.id &&
          other.currentNumber < other.toNumber &&
          validityBoundaryMs(other.validFrom, 'start') <=
            validityBoundaryMs(range.validUntil, 'end') + 1 &&
          validityBoundaryMs(other.validUntil, 'end') > validityBoundaryMs(range.validUntil, 'end')
      ),
      alert: alertsOn
        ? classifyNumberingAlert(figures, businessDaysBetween(now, range.validUntil))
        : null,
    };
  });
}
