/**
 * Fiscal worker daemon.
 *
 *   queued -> submitting -> accepted | rejected | dead_letter (terminal)
 *                       \-> awaiting_confirmation (document `sent`, polled with fetchStatus)
 *                       \-> contingency (waits for the provider, outside the retry budget)
 *                       \-> retrying (recoverable error, bounded by the retry policy)
 *
 * Draft packs (MX/CL) never transmit: their `pending` answer completes the row.
 *
 * @module services/fiscal/fiscal-worker
 */

import {
  and,
  asc,
  count,
  desc,
  eq,
  inArray,
  isNotNull,
  isNull,
  lte,
  min,
  notInArray,
  or,
  sql,
} from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  fiscalDocuments,
  fiscalNumberingResolutions,
  fiscalOutbox,
  tenants,
  type FiscalOutboxStatus,
} from '../../db/schema.js';
import type {
  FiscalAdapter,
  FiscalAdapterIssueInput,
  FiscalAdapterIssueResult,
} from './adapter.js';
import {
  BOUNDED_EXPONENTIAL_BACKOFF,
  createOutboxKernel,
  recordFailure,
  recordSuccess,
  refreshPendingCount,
  tickOutbox,
  type OutboxMutation,
  type OutboxSettledOutcome,
  type ClaimedOutboxRow,
  type NormalizedOutboxError,
  type OutboxProcessResult,
  type OutboxRetryPolicy,
  type OutboxRow,
} from '../../lib/outbox/index.js';
import { createModuleLogger, type PuntovivoLogger } from '../../logging/logger.js';
import { WorkerActivityTracker } from '../../lib/worker-activity.js';
import { normalizeFiscalError } from './error-normalizer.js';
import {
  FiscalProviderError,
  toOutboxError,
  type NormalizedFiscalError,
  type NormalizedFiscalErrorKind,
} from './errors.js';
import { findOpenOutageStart, restoreContingencyDocuments } from './contingency-restoration.js';
import {
  mergeCoFiscalSettingsIntoTenantSettings,
  readCoFiscalSettings,
  type DianContingencyCause,
} from './packs/co/settings.js';
import { computeDianContingencyDeadline } from './packs/co/dian-adapter.js';
import {
  evaluateCoClockSkew,
  recordCoClockSkewMeasurement,
  type DianClockSkewSample,
} from './packs/co/clock-skew.js';
import { DIAN_SOAP_ENDPOINTS, probeDianServerClock } from './packs/co/dian-soap-client.js';
import { getFiscalAdapter } from './registry.js';
import { validityBoundaryMs } from './numbering/day-boundary.js';
import { firstFreeFiscalNumber, fiscalDocumentNumberTaken } from './numbering/select.js';
import { resolveFiscalHashEnvironment, withLiveFiscalSecrets } from './issuer-context.js';
import { enqueueWebhook } from '../events/enqueue-webhook.js';
import { projectFiscalDocumentAccepted } from '../events/projector.js';
import { isModuleActiveInSettings } from '../modules/manifest.js';
import {
  hydrateLegacyHeaderCharges,
  readLiveTenantSettings,
  splitIssueTimestamp,
} from './orchestrator/helpers.js';
import { resolveTenantLocale } from '../tenant-locale.js';
import {
  findClockSkewBlockedIntentProvider,
  materializeNextFiscalEmissionIntent,
  rearmClockSkewBlockedIntents,
  sweepStaleFiscalIntentClaims,
} from './orchestrator/intents.js';
import { FiscalCircuitBreaker, type FiscalCircuitSnapshot } from './circuit-breaker.js';

const fallbackLog = createModuleLogger('services/fiscal/fiscal-worker');

const DEFAULT_INTERVAL_MS = 30_000;
const STALE_CLAIM_MS = 5 * 60_000; // 5 minutes
const ADAPTER_TIMEOUT_MS = 60_000;
const DEFAULT_SENT_POLL_INTERVAL_MS = 30_000;
const MAX_SENT_POLL_INTERVAL_MS = 30 * 60_000;
const CONTINGENCY_DEADLINE_ALERT_MS = 12 * 60 * 60 * 1000;
const CLOCK_PROBE_INTERVAL_MS = 60_000;

const CIRCUIT_TRIPPING_ERROR_KINDS: ReadonlySet<NormalizedFiscalErrorKind> = new Set([
  'NETWORK_TIMEOUT',
  'PROVIDER_5XX',
  'RATE_LIMITED',
]);
/** Last errors that prove the document never left this computer. */
const NEVER_SUBMITTED_CODES = new Set<unknown>([
  'ISSUER_NETWORK_UNAVAILABLE',
  'CIRCUIT_OPEN',
  'FISCAL_CLOCK_SKEW_EXCEEDED',
  'CLOCK_UNCONFIRMED',
  'CONTINGENCY_NUMBER_TAKEN',
  'NUMBERING_NOT_EFFECTIVE',
]);
/** The adapter raises these before signing, so that attempt sent nothing; an earlier one may have. */
const PRE_SEND_CODES = new Set<unknown>([
  'MISSING_CERTIFICATE',
  'MISSING_SOFTWARE',
  'INCOMPLETE_ISSUER_FISCAL_PROFILE',
]);

type FiscalRow = OutboxRow<FiscalOutboxPayload, FiscalOutboxStatus>;
type FiscalResult = OutboxProcessResult<FiscalOutboxStatus>;
type FiscalDocumentState = Pick<
  typeof fiscalDocuments.$inferSelect,
  'cufe' | 'xmlRef' | 'providerResponse'
>;

export interface FiscalOutboxPayload {
  countryCode: string;
  providerId: string;
  fiscalDocumentId: string;
  adapterInput: FiscalAdapterIssueInput;
}

export interface FiscalWorker {
  tickOnce(tenantId: string): Promise<TickOutcome>;
  reconcileOnce(tenantId: string): Promise<TickOutcome>;
  getCircuitSnapshot(tenantId: string, providerId: string): FiscalCircuitSnapshot;
  allowProbeNow(tenantId: string): void;
  /** Starts the per-tenant clock probe interval from a probe made outside the worker. */
  noteClockProbed(tenantId: string): void;
  resetCircuitBreaker(tenantId?: string): void;
  start(): void;
  stop(): Promise<void>;
}

export interface TickOutcome {
  processed: boolean;
  /** A local fiscal intent was claimed even when no provider row was ready. */
  intentProcessed?: boolean;
  rowId?: string;
  outcome?: OutboxSettledOutcome | 'lost_claim';
}

export interface CreateFiscalWorkerOptions {
  db: DatabaseInstance;
  tenantIdsProvider?: () => Promise<string[]>;
  intervalMs?: number;
  workerId?: string;
  log?: PuntovivoLogger;
  retryPolicy?: OutboxRetryPolicy;
  resolveAdapter?: (countryCode: string) => FiscalAdapter;
  circuitBreaker?: FiscalCircuitBreaker;
  circuitCooldownMs?: number;
  sentPollIntervalMs?: number;
  now?: () => number;
  probeClock?: (endpoint: string) => Promise<DianClockSkewSample | null>;
}

export function createFiscalOutboxKernel(
  retryPolicy: OutboxRetryPolicy = BOUNDED_EXPONENTIAL_BACKOFF
) {
  return createOutboxKernel<FiscalOutboxStatus, FiscalOutboxPayload>({
    table: fiscalOutbox,
    kind: 'fiscal',
    initialStatus: 'queued',
    processingStatus: 'submitting',
    succeededStatus: 'accepted',
    retryingStatus: 'retrying',
    deadLetterStatus: 'dead_letter',
    terminalStatuses: ['accepted', 'rejected', 'dead_letter'] as const,
    retryPolicy,
  });
}

async function withAdapterTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | null = null;
  const timeoutPromise = new Promise<T>((_, reject) => {
    timer = setTimeout(() => {
      reject(
        new FiscalProviderError('NETWORK_TIMEOUT', {
          message: `Fiscal adapter call exceeded ${timeoutMs}ms`,
          providerCode: 'SUBMISSION_UNCONFIRMED',
        })
      );
    }, timeoutMs);
  });
  try {
    return await Promise.race([promise, timeoutPromise]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function withOutageStart(
  response: Record<string, unknown>,
  startedAt: string
): Record<string, unknown> {
  const { deadlineAtIso, deadlineBasis } = computeDianContingencyDeadline(startedAt);
  return {
    ...response,
    contingencyStartedAt: startedAt,
    contingencyDeadlineAt: deadlineAtIso,
    contingencyDeadlineBasis: deadlineBasis,
  };
}

function nextPollDelayMs(baseMs: number, pollCount: number): number {
  return Math.min(baseMs * 2 ** Math.min(pollCount, 6), MAX_SENT_POLL_INTERVAL_MS);
}

function waitingError(providerCode: string, providerMessage: string): NormalizedOutboxError {
  return {
    errorCode: 'PROVIDER_5XX',
    providerMessage,
    recoverable: true,
    details: { providerCode },
  };
}

export function createFiscalWorker(opts: CreateFiscalWorkerOptions): FiscalWorker {
  const {
    db,
    intervalMs = DEFAULT_INTERVAL_MS,
    workerId = `fiscal:${process.pid}`,
    log = fallbackLog,
    retryPolicy = BOUNDED_EXPONENTIAL_BACKOFF,
    resolveAdapter = getFiscalAdapter,
    sentPollIntervalMs = DEFAULT_SENT_POLL_INTERVAL_MS,
    now = () => Date.now(),
    probeClock = endpoint =>
      probeDianServerClock(endpoint, { timeoutMs: 4_000, now: () => new Date(now()) }),
  } = opts;

  const lastClockProbeAt = new Map<string, number>();
  const clockProbeDue = (tenantId: string) => {
    const last = lastClockProbeAt.get(tenantId);
    // A last probe later than now was dated by a clock that has since moved back.
    const elapsed = last === undefined ? Infinity : now() - last;
    return elapsed < 0 || elapsed >= CLOCK_PROBE_INTERVAL_MS;
  };
  /** Measures the DIAN clock and returns the live settings it wrote, or null without a sample. */
  async function probeTenantClock(
    tenantId: string,
    liveSettings: Record<string, unknown>
  ): Promise<Record<string, unknown> | null> {
    lastClockProbeAt.set(tenantId, now());
    const env = resolveFiscalHashEnvironment('CO', liveSettings);
    const sample = await probeClock(DIAN_SOAP_ENDPOINTS[env]).catch(() => null);
    if (!sample) return null;
    recordCoClockSkewMeasurement(db, tenantId, sample, { force: true, nowMs: now() });
    return readLiveTenantSettings(db, tenantId);
  }

  /** Intents never reach the outbox gate, so the probe that clears their wait runs here. */
  async function resumeClockSkewIntents(tenantId: string): Promise<void> {
    const providerId = findClockSkewBlockedIntentProvider(db, tenantId, 'CO');
    if (providerId === null) return;
    try {
      const live = await readLiveTenantSettings(db, tenantId);
      const co = readCoFiscalSettings(live);
      if (evaluateCoClockSkew(co, now()).state === 'blocked') {
        // Never spend DIAN round trips while it is known to be down: contingency signing waits on this tick.
        const offline =
          co.dianOutageDeclared ||
          circuitBreaker.getSnapshot(tenantId, providerId).state !== 'closed';
        if (offline || !clockProbeDue(tenantId)) return;
        const measured = await probeTenantClock(tenantId, live);
        if (!measured) return;
        if (evaluateCoClockSkew(readCoFiscalSettings(measured), now()).state === 'blocked') return;
      }
      const { timezone } = await resolveTenantLocale(db, tenantId);
      db.transaction(
        tx =>
          rearmClockSkewBlockedIntents(tx, {
            tenantId,
            countryCode: 'CO',
            trigger: 'clock_probe',
            now: new Date(now()),
            timezone,
          }),
        { behavior: 'immediate' }
      );
    } catch (err) {
      log.warn({ err, tenantId }, 'clock-skew intent resume failed (non-blocking)');
    }
  }
  const onClockSkewForTenant = (tenantId: string) => (sample: DianClockSkewSample) => {
    try {
      recordCoClockSkewMeasurement(db, tenantId, sample, { nowMs: now() });
    } catch (err) {
      log.warn({ err, tenantId }, 'failed to persist DIAN clock-skew telemetry');
    }
  };

  const circuitBreaker =
    opts.circuitBreaker ??
    new FiscalCircuitBreaker({
      cooldownMs: opts.circuitCooldownMs,
      now,
    });

  const tenantIdsProvider =
    opts.tenantIdsProvider ??
    (async (): Promise<string[]> => {
      const rows = await db
        .select({ id: tenants.id })
        .from(tenants)
        .where(eq(tenants.isActive, true));
      return rows.map(row => row.id);
    });

  const kernel = createFiscalOutboxKernel(retryPolicy);

  let intervalHandle: ReturnType<typeof setInterval> | null = null;
  let staleSweepHandle: ReturnType<typeof setInterval> | null = null;
  let stopped = false;
  const activity = new WorkerActivityTracker();
  const answeredSinceBoot = new Set<string>();

  function recordCircuitOutage(
    tenantId: string,
    providerId: string,
    reason: string,
    cause: DianContingencyCause | null
  ): { nextProbeAt: string; startedAt: string } {
    // The circuit forgets the outage on restart; its signed documents do not.
    const storedStart = cause && findOpenOutageStart(db, tenantId, providerId, cause);
    const res = circuitBreaker.recordFailure(
      tenantId,
      providerId,
      reason,
      now(),
      cause,
      storedStart
    );
    if (res.transitionedToOpen) {
      log.warn(
        { tenantId, providerId, outageStartedAt: res.outageStartedAt, reason },
        'fiscal provider outage started (circuit open)'
      );
    }
    return { nextProbeAt: res.nextProbeAtIso, startedAt: res.outageStartedAt };
  }

  /** The provider answered: close the circuit and release what the outage was holding. */
  function recordCircuitRecovery(tenantId: string, providerId: string): void {
    const res = circuitBreaker.recordSuccess(tenantId, providerId, now());
    if (res.transitionedToClosed) {
      log.info(
        {
          tenantId,
          providerId,
          outageStartedAt: res.outageStartedAt,
          outageEndedAt: res.outageEndedAt,
        },
        'fiscal provider outage ended (circuit closed)'
      );
    } else if (answeredSinceBoot.has(tenantId)) {
      return;
    }
    // The circuit lives in memory: an outage from before a restart ends with the first answer.
    answeredSinceBoot.add(tenantId);
    db.transaction(tx => restoreContingencyDocuments(tx, tenantId, new Date(now()).toISOString()), {
      behavior: 'immediate',
    });
  }

  async function sweepStaleClaims(): Promise<void> {
    const cutoff = new Date(now() - STALE_CLAIM_MS).toISOString();
    try {
      await sweepStaleFiscalIntentClaims(db, cutoff);
      await db
        .update(fiscalOutbox)
        .set({
          claimToken: null,
          lockedAt: null,
          status: sql`CASE WHEN ${fiscalOutbox.status} = 'submitting' THEN 'queued' ELSE ${fiscalOutbox.status} END`,
          // The process died mid-attempt, so the document may already have arrived.
          lastError: {
            ...waitingError('CLAIM_EXPIRED', 'The previous attempt never reported back'),
          },
          updatedAt: new Date(now()).toISOString(),
        })
        .where(and(isNotNull(fiscalOutbox.lockedAt), lte(fiscalOutbox.lockedAt, cutoff)));
    } catch (err) {
      log.warn({ err }, 'fiscal worker stale-claim sweep failed');
    }
  }

  /** First instant the range that numbered the document is in force, NaN when unknown. */
  function numberingStartMs(row: FiscalRow): number {
    const range = db
      .select({ validFrom: fiscalNumberingResolutions.validFrom })
      .from(fiscalDocuments)
      .innerJoin(
        fiscalNumberingResolutions,
        and(
          eq(fiscalNumberingResolutions.id, fiscalDocuments.resolutionId),
          eq(fiscalNumberingResolutions.tenantId, row.tenantId)
        )
      )
      .where(
        and(
          eq(fiscalDocuments.id, row.payload.fiscalDocumentId),
          eq(fiscalDocuments.tenantId, row.tenantId)
        )
      )
      .get();
    return range ? validityBoundaryMs(range.validFrom, 'start') : Number.NaN;
  }

  function readDocument(tenantId: string, fiscalDocumentId: string) {
    return db
      .select({
        status: fiscalDocuments.status,
        cufe: fiscalDocuments.cufe,
        xmlRef: fiscalDocuments.xmlRef,
        consecutive: fiscalDocuments.consecutive,
        retries: fiscalDocuments.retries,
        providerResponse: fiscalDocuments.providerResponse,
      })
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.id, fiscalDocumentId), eq(fiscalDocuments.tenantId, tenantId)))
      .get();
  }

  function saveDocument(
    tx: DatabaseInstance,
    row: FiscalRow,
    patch: Partial<typeof fiscalDocuments.$inferInsert>
  ): undefined {
    tx.update(fiscalDocuments)
      .set({ ...patch, updatedAt: new Date(now()).toISOString() })
      .where(
        and(
          eq(fiscalDocuments.id, row.payload.fiscalDocumentId),
          eq(fiscalDocuments.tenantId, row.tenantId),
          // A late answer of another attempt never undoes a final one.
          notInArray(fiscalDocuments.status, ['accepted', 'voided'])
        )
      )
      .run();
  }

  /** The public event is best-effort: its failure must not cause another submission. */
  function announceAccepted(
    tx: DatabaseInstance,
    row: FiscalRow,
    issued: FiscalAdapterIssueResult
  ): void {
    const { payload } = row;
    try {
      tx.transaction(eventTx =>
        maybeEnqueueFiscalAcceptedEvent(eventTx, {
          row,
          payload,
          issued,
          acceptedAt: new Date(now()).toISOString(),
        })
      );
    } catch (err) {
      log.warn(
        { err, tenantId: row.tenantId, fiscalDocumentId: payload.fiscalDocumentId },
        'fiscal accepted webhook enqueue failed (non-blocking)'
      );
    }
  }

  function rejection(row: FiscalRow, providerCode: string, persist?: OutboxMutation): FiscalResult {
    const error = new FiscalProviderError('PROVIDER_REJECTED', {
      message: 'Fiscal authority rejected the document',
      providerCode,
    });
    return {
      ok: false,
      error: toOutboxError(normalizeFiscalError(error, row.payload.providerId)),
      ...(persist ? { persist } : {}),
    };
  }

  /** Feed the breaker with a failed attempt; returns the next probe when the provider is down. */
  function noteFailure(
    row: FiscalRow,
    adapter: FiscalAdapter,
    err: unknown,
    failure: NormalizedFiscalError
  ): string | null {
    const { providerId } = row.payload;
    if (!adapter.capabilities.transmits) return null;
    // A verdict, or a number the provider already holds, proves that it is answering.
    if (
      failure.normalizedKind === 'PROVIDER_REJECTED' ||
      failure.providerCode === 'DIAN_STATUS_UNCONFIRMED'
    ) {
      recordCircuitRecovery(row.tenantId, providerId);
      return null;
    }
    // An untyped error is a local defect of this document, not news about the provider.
    if (
      !(err instanceof FiscalProviderError) ||
      !CIRCUIT_TRIPPING_ERROR_KINDS.has(failure.normalizedKind)
    ) {
      return null;
    }
    const cause = failure.details?.contingencyCause;
    return recordCircuitOutage(
      row.tenantId,
      providerId,
      failure.providerCode ?? failure.normalizedKind,
      cause === 'dian_outage' || cause === 'issuer_outage' ? cause : null
    ).nextProbeAt;
  }

  async function pollSentDocument(
    row: FiscalRow,
    adapter: FiscalAdapter,
    doc: FiscalDocumentState
  ): Promise<FiscalResult> {
    const { payload } = row;
    const previous = asRecord(doc.providerResponse) ?? {};
    const polls = typeof previous.statusPollCount === 'number' ? previous.statusPollCount : 0;
    const evidence = {
      ...previous,
      statusPollCount: polls + 1,
      lastStatusCheckedAt: new Date(now()).toISOString(),
    };
    // Read after the answer: the clock can be corrected while the request is in flight.
    const nextPollAt = () =>
      new Date(now() + nextPollDelayMs(sentPollIntervalMs, polls)).toISOString();

    try {
      const status = await withAdapterTimeout(
        adapter.fetchStatus(doc.cufe, {
          environment: payload.adapterInput.environment,
          providerResponse: previous,
          onClockSkewMeasured:
            payload.countryCode === 'CO' ? onClockSkewForTenant(row.tenantId) : undefined,
        }),
        ADAPTER_TIMEOUT_MS
      );
      recordCircuitRecovery(row.tenantId, payload.providerId);
      if (status === 'rejected') {
        return rejection(row, 'DIAN_STATUS_REJECTED', tx =>
          saveDocument(tx, row, { status, providerResponse: evidence })
        );
      }
      if (status === 'accepted' || status === 'voided') {
        return {
          ok: true,
          persist: tx => {
            saveDocument(tx, row, { status, providerResponse: evidence });
            if (status !== 'accepted') return;
            announceAccepted(tx, row, {
              cufe: doc.cufe,
              status,
              providerId: adapter.providerId,
              providerResponse: evidence,
              xmlRef: doc.xmlRef,
            });
          },
        };
      }
      return {
        ok: 'defer',
        status: 'awaiting_confirmation',
        nextRetryAt: nextPollAt(),
        persist: tx => saveDocument(tx, row, { providerResponse: evidence }),
      };
    } catch (err) {
      const failure = normalizeFiscalError(err, adapter.providerId);
      const nextProbeAt = noteFailure(row, adapter, err, failure);
      const persist: OutboxMutation = tx => saveDocument(tx, row, { providerResponse: evidence });
      // Failing to ask says nothing about the document, which stays `sent`.
      if (!failure.recoverable) return { ok: false, error: toOutboxError(failure), persist };
      return {
        ok: 'defer',
        status: 'awaiting_confirmation',
        nextRetryAt: nextProbeAt ?? nextPollAt(),
        error: toOutboxError(failure),
        persist,
      };
    }
  }

  /** The stored number must be the one in the XML, also after a rejected type 03. */
  function ordinaryNumber(row: FiscalRow) {
    const { documentNumber, consecutive } = row.payload.adapterInput.resolution;
    return { documentNumber, consecutive };
  }

  /** Store a document signed in contingency; it waits for the provider without spending retries. */
  /**
   * Moves the contingency cursor past numbers another document already prints,
   * so the adapter signs the next free one. Past the range end the adapter sees
   * the range spent; the cursor is persisted with the signed document.
   */
  function skipTakenContingencyNumbers(
    row: FiscalRow,
    settings: Record<string, unknown> | undefined
  ): Record<string, unknown> | undefined {
    if (row.payload.countryCode !== 'CO' || !settings) return settings;
    const co = readCoFiscalSettings(settings);
    const { contingencyPrefix: prefix, contingencyRangeFrom: from, contingencyRangeTo: to } = co;
    if (!co.contingencyResolutionNumber || !prefix || from === null || to === null) {
      return settings;
    }
    const start = Math.max(from, (co.contingencyCurrentNumber ?? 0) + 1);
    if (start > to) return settings;
    const free = firstFreeFiscalNumber(db, {
      tenantId: row.tenantId,
      prefix,
      from: start,
      to,
      countryCode: 'CO',
      exceptDocumentId: row.payload.fiscalDocumentId,
    });
    const cursor = (free?.consecutive ?? to + 1) - 1;
    return cursor === start - 1
      ? settings
      : mergeCoFiscalSettingsIntoTenantSettings(settings, { contingencyCurrentNumber: cursor });
  }

  function persistContingency(
    tx: DatabaseInstance,
    row: FiscalRow,
    issued: FiscalAdapterIssueResult
  ): undefined {
    const response = asRecord(issued.providerResponse);
    const documentNumber = response?.contingencyDocumentNumber;
    const consecutive = response?.contingencyConsecutive;
    saveDocument(tx, row, {
      status: 'contingency',
      cufe: issued.cufe,
      providerResponse: issued.providerResponse,
      xmlRef: issued.xmlRef,
      ...ordinaryNumber(row),
      ...(typeof documentNumber === 'string' ? { documentNumber } : {}),
      ...(typeof consecutive === 'number' ? { consecutive } : {}),
      retries: row.attempts + 1,
    });
    tx.update(fiscalOutbox)
      .set({ cufe: issued.cufe })
      .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
      .run();

    if (row.payload.countryCode !== 'CO' || typeof consecutive !== 'number') return;
    // Same transaction as the document, so the next one cannot reuse the number.
    const tenant = tx
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, row.tenantId))
      .get();
    const settings = (tenant?.settings ?? {}) as Record<string, unknown>;
    tx.update(tenants)
      .set({
        settings: mergeCoFiscalSettingsIntoTenantSettings(settings, {
          contingencyCurrentNumber: Math.max(
            readCoFiscalSettings(settings).contingencyCurrentNumber ?? 0,
            consecutive
          ),
        }),
        updatedAt: new Date(now()).toISOString(),
      })
      .where(eq(tenants.id, row.tenantId))
      .run();
  }

  async function processFiscalRow(row: FiscalRow): Promise<FiscalResult> {
    const reservation = { isProbe: false };
    try {
      return await attemptFiscalRow(row, reservation);
    } finally {
      // An attempt can end without an answer from the provider, as the clock gate does; a kept
      // reservation would refuse every later probe until a restart.
      if (reservation.isProbe) circuitBreaker.releaseProbe(row.tenantId, row.payload.providerId);
    }
  }

  async function attemptFiscalRow(
    row: FiscalRow,
    reservation: { isProbe: boolean }
  ): Promise<FiscalResult> {
    const { payload } = row;
    const adapter = resolveAdapter(payload.countryCode);
    const doc = readDocument(row.tenantId, payload.fiscalDocumentId);
    if (doc?.status === 'accepted' || doc?.status === 'voided') return { ok: true };
    if (doc?.status === 'rejected') return rejection(row, 'ALREADY_REJECTED');

    const signedContingency =
      doc?.status === 'contingency' && doc.xmlRef && asRecord(doc.providerResponse)?.contingencyType
        ? { ...doc, xmlRef: doc.xmlRef }
        : null;
    const sent = doc?.status === 'sent' ? doc : null;

    const waitUntil = (nextRetryAt: string, error: NormalizedOutboxError): FiscalResult => ({
      ok: 'defer',
      status: sent ? 'awaiting_confirmation' : 'contingency',
      nextRetryAt,
      // The last real answer decides whether the next attempt may take another number.
      error: row.lastError ?? error,
      persist: tx => {
        if (doc?.status === 'pending') saveDocument(tx, row, { status: 'contingency' });
      },
    });
    const laterIso = (ms: number) => new Date(now() + ms).toISOString();

    if (sent && !adapter.capabilities.transmits && adapter.providerId === payload.providerId) {
      return { ok: true };
    }
    // The authority or the buyer already holds this document: never issue it again.
    if ((sent || signedContingency) && adapter.providerId !== payload.providerId) {
      return waitUntil(
        laterIso(MAX_SENT_POLL_INTERVAL_MS),
        waitingError('PROVIDER_MISMATCH', 'The provider that received the document is not active')
      );
    }
    if (sent && (!adapter.capabilities.supportsFetchStatus || sent.cufe.startsWith('pending-'))) {
      return waitUntil(
        laterIso(MAX_SENT_POLL_INTERVAL_MS),
        waitingError('STATUS_UNAVAILABLE', 'The provider cannot report the status of the document')
      );
    }

    // Secrets, the outage declaration and the contingency range are read live, never frozen.
    const liveTenantSettings = await readLiveTenantSettings(db, row.tenantId);
    const outageDeclared =
      payload.countryCode === 'CO' && readCoFiscalSettings(liveTenantSettings).dianOutageDeclared;
    const submissionUnconfirmed =
      row.lastError !== null &&
      row.lastError.details?.neverSubmitted !== true &&
      !NEVER_SUBMITTED_CODES.has(row.lastError.details?.providerCode);

    // Dated by a clock that has since moved back, or read by one that is wrong now: signed now,
    // its two dates would not match.
    // A malformed payload has no input here; the attempt below rejects it.
    const issuedAtMs = Date.parse(
      `${payload.adapterInput?.issueDate}T${payload.adapterInput?.issueTime}`
    );
    const datedAhead =
      payload.countryCode === 'CO' && !sent && !signedContingency && issuedAtMs > now();
    if (datedAhead && submissionUnconfirmed && row.lastError) {
      // The authority may already hold it with that date, so it cannot take another one.
      return waitUntil(new Date(issuedAtMs).toISOString(), row.lastError);
    }

    // While the provider is known to be down nothing is sent; a new sale is signed right away.
    const circuit = outageDeclared
      ? null
      : circuitBreaker.check(row.tenantId, payload.providerId, now());
    reservation.isProbe = circuit?.allowRequest === true && circuit.isProbe;
    const blocked = circuit && !circuit.allowRequest ? circuit : null;
    const offline = outageDeclared || blocked !== null;
    const knownOutage =
      blocked?.cause && !(blocked.cause === 'issuer_outage' && submissionUnconfirmed)
        ? {
            cause: blocked.cause,
            reasonCode: blocked.reason,
            startedAtIso: blocked.outageStartedAt,
          }
        : undefined;
    const waitForProvider = () =>
      waitUntil(
        blocked?.nextProbeAtIso ?? laterIso(sentPollIntervalMs),
        waitingError('CIRCUIT_OPEN', 'The fiscal provider is down; the document waits')
      );
    if (offline) {
      const canSignOffline =
        adapter.transmitSignedContingencyXml && (outageDeclared || knownOutage !== undefined);
      if (sent || signedContingency || !canSignOffline) return waitForProvider();
    }

    if (sent) return pollSentDocument(row, adapter, sent);

    // CO clock-skew gate before signing; the shared probe lets a waiting row resume by itself.
    let effectiveLiveSettings = liveTenantSettings;
    let restampAfterClockSkew = false;
    if (payload.countryCode === 'CO' && !signedContingency) {
      let coSettings = readCoFiscalSettings(effectiveLiveSettings);
      let clockEval = evaluateCoClockSkew(coSettings, now());
      const measureFirst = clockEval.state === 'blocked' || datedAhead;
      if (measureFirst && !offline && clockProbeDue(row.tenantId)) {
        const measured = await probeTenantClock(row.tenantId, effectiveLiveSettings);
        if (measured) {
          effectiveLiveSettings = measured;
          coSettings = readCoFiscalSettings(effectiveLiveSettings);
          clockEval = evaluateCoClockSkew(coSettings, now());
        }
      }
      // Only a measurement made just now tells a corrected clock from one that is wrong now.
      // Without it the document keeps its date and waits until then, or longer while a stored
      // measurement blocks the clock.
      const measuredAgoMs = now() - Date.parse(coSettings.lastClockSkewMeasuredAt ?? '');
      const clockConfirmed = measuredAgoMs >= 0 && measuredAgoMs < CLOCK_PROBE_INTERVAL_MS;
      if (datedAhead && clockEval.state !== 'blocked' && !clockConfirmed) {
        return {
          ok: 'defer',
          status: 'retrying',
          nextRetryAt: laterIso(sentPollIntervalMs),
          error:
            row.lastError ??
            waitingError(
              'CLOCK_UNCONFIRMED',
              'The document is dated after the local clock, which could not be measured'
            ),
        };
      }
      if (clockEval.state === 'blocked') {
        return {
          ok: 'defer',
          status: 'retrying',
          nextRetryAt: laterIso(sentPollIntervalMs),
          // An unconfirmed earlier send must survive the wait, or the next attempt re-signs it.
          error:
            submissionUnconfirmed && row.lastError
              ? row.lastError
              : waitingError(
                  'FISCAL_CLOCK_SKEW_EXCEEDED',
                  'Local clock skew exceeds DIAN threshold; synchronize system clock before signing'
                ),
        };
      }
      const rangeStartMs = datedAhead ? numberingStartMs(row) : Number.NaN;
      if (rangeStartMs > now()) {
        // Its number is not authorized on the corrected date.
        return {
          ok: 'defer',
          status: 'retrying',
          nextRetryAt: new Date(rangeStartMs).toISOString(),
          error:
            row.lastError ??
            waitingError(
              'NUMBERING_NOT_EFFECTIVE',
              'The numbering range of the document is not in force yet'
            ),
        };
      }
      // Past the gate the clock is good enough to sign, so it is good enough to date the document.
      // This code never replaces an unconfirmed send, so a row carrying it never left.
      restampAfterClockSkew = row.lastError?.details?.providerCode === 'FISCAL_CLOCK_SKEW_EXCEEDED';
    }

    try {
      if (adapter.providerId !== payload.providerId) {
        throw new TypeError('Frozen fiscal provider no longer matches the active country adapter');
      }
      const onClockSkewMeasured =
        payload.countryCode === 'CO' ? onClockSkewForTenant(row.tenantId) : undefined;
      let adapterInput = payload.adapterInput;
      if (restampAfterClockSkew || datedAhead) {
        // Stored before signing, so every later attempt signs the same issue time.
        const restampedAt = new Date(now());
        const locale = await resolveTenantLocale(db, row.tenantId);
        adapterInput = { ...adapterInput, ...splitIssueTimestamp(restampedAt, locale.timezone) };
        const restampedPayload: FiscalOutboxPayload = { ...payload, adapterInput };
        db.transaction(
          tx => {
            tx.update(fiscalOutbox)
              .set({ payload: restampedPayload as unknown as Record<string, unknown> })
              .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
              .run();
            saveDocument(tx, row, { emittedAt: restampedAt.toISOString() });
          },
          { behavior: 'immediate' }
        );
      }
      const issueInput = hydrateLegacyHeaderCharges(db, row.tenantId, adapterInput);
      const issued = await withAdapterTimeout(
        signedContingency && adapter.transmitSignedContingencyXml
          ? adapter.transmitSignedContingencyXml({
              signedXml: signedContingency.xmlRef,
              cufe: signedContingency.cufe,
              environment: payload.adapterInput.environment,
              kind: payload.adapterInput.kind,
              issuerNit: payload.adapterInput.issuerNit,
              consecutive: signedContingency.consecutive,
              previousProviderResponse: asRecord(signedContingency.providerResponse),
              onClockSkewMeasured,
            })
          : adapter.issue({
              ...issueInput,
              tenantSettings: skipTakenContingencyNumbers(
                row,
                withLiveFiscalSecrets(payload.adapterInput.tenantSettings, effectiveLiveSettings)
              ),
              submissionUnconfirmed,
              knownOutage,
              onClockSkewMeasured,
            }),
        ADAPTER_TIMEOUT_MS
      );

      if (issued.status === 'contingency') {
        const response = asRecord(issued.providerResponse);
        const reason =
          typeof response?.contingencyReason === 'string'
            ? response.contingencyReason
            : 'CONTINGENCY_PENDING';
        const cause = response?.contingencyCause;
        const outage = offline
          ? null
          : recordCircuitOutage(
              row.tenantId,
              payload.providerId,
              reason,
              cause === 'dian_outage' || cause === 'issuer_outage' ? cause : null
            );
        const nextRetryAt =
          outage?.nextProbeAt ?? blocked?.nextProbeAtIso ?? laterIso(sentPollIntervalMs);
        const contingencyNumber = response?.contingencyDocumentNumber;
        // Taken after the skip above ran: wait, and the next attempt signs a free number.
        if (
          typeof contingencyNumber === 'string' &&
          fiscalDocumentNumberTaken(db, row.tenantId, contingencyNumber, payload.fiscalDocumentId)
        ) {
          return waitUntil(
            nextRetryAt,
            waitingError(
              'CONTINGENCY_NUMBER_TAKEN',
              'Another fiscal document already carries the contingency number'
            )
          );
        }
        // The adapter only knows about this attempt, not when the outage began.
        const stored =
          outage && response?.contingencyStartedAt
            ? { ...issued, providerResponse: withOutageStart(response, outage.startedAt) }
            : issued;
        return {
          ok: 'defer',
          status: 'contingency',
          nextRetryAt,
          error: waitingError(
            'CONTINGENCY_PENDING',
            'Fiscal document signed in contingency and queued for retransmission'
          ),
          persist: tx => persistContingency(tx, row, stored),
        };
      }

      if (adapter.capabilities.transmits) recordCircuitRecovery(row.tenantId, payload.providerId);
      const persist: OutboxMutation = tx => {
        saveDocument(tx, row, {
          status: issued.status,
          cufe: issued.cufe,
          providerResponse: issued.providerResponse,
          xmlRef: issued.xmlRef,
          ...(signedContingency ? {} : ordinaryNumber(row)),
        });
        // Lets dead-letter triage reach the document without a second query.
        tx.update(fiscalOutbox)
          .set({ cufe: issued.cufe })
          .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
          .run();
        if (issued.status === 'accepted') announceAccepted(tx, row, issued);
      };
      if (issued.status === 'sent' && adapter.capabilities.transmits) {
        return {
          ok: 'defer',
          status: 'awaiting_confirmation',
          nextRetryAt: laterIso(sentPollIntervalMs),
          persist,
        };
      }
      if (issued.status === 'rejected') return rejection(row, 'PROVIDER_REJECTED', persist);
      return { ok: true, persist };
    } catch (err) {
      const failure = normalizeFiscalError(err, adapter.providerId);
      if (!submissionUnconfirmed && PRE_SEND_CODES.has(failure.providerCode)) {
        failure.details = { ...failure.details, neverSubmitted: true };
      }
      // Nothing was sent, so this is not a new failure of the provider.
      if (offline && failure.recoverable) return waitForProvider();
      const nextProbeAt = offline ? null : noteFailure(row, adapter, err, failure);

      if (failure.recoverable && (signedContingency || nextProbeAt)) {
        // Its own failures space it out, so one bad document cannot take every probe.
        const retries = doc?.retries ?? 0;
        const backoffAt = laterIso(nextPollDelayMs(sentPollIntervalMs, retries));
        return {
          ok: 'defer',
          status: 'contingency',
          nextRetryAt: nextProbeAt && nextProbeAt > backoffAt ? nextProbeAt : backoffAt,
          error: toOutboxError(failure),
          persist: tx => saveDocument(tx, row, { status: 'contingency', retries: retries + 1 }),
        };
      }
      // The buyer holds a signed contingency document: only the authority can reject it.
      const status =
        failure.recoverable || (signedContingency && failure.normalizedKind !== 'PROVIDER_REJECTED')
          ? 'contingency'
          : 'rejected';
      return {
        ok: false,
        error: toOutboxError(failure),
        persist: tx => saveDocument(tx, row, { status, retries: row.attempts + 1 }),
      };
    }
  }

  function recordOutcome(
    tx: DatabaseInstance,
    tenantId: string,
    outcome: OutboxSettledOutcome
  ): undefined {
    try {
      tx.transaction(metadataTx => {
        if (outcome === 'completed') recordSuccess(metadataTx, { tenantId, outboxKind: 'fiscal' });
        else if (outcome === 'dead_letter')
          recordFailure(metadataTx, { tenantId, outboxKind: 'fiscal' });
      });
    } catch (err) {
      log.debug({ err, tenantId }, 'fiscal outbox metadata write failed (non-blocking)');
    }
  }

  const deadlineExpr = sql<
    string | null
  >`json_extract(${fiscalDocuments.providerResponse}, '$.contingencyDeadlineAt')`;

  /** Claim the waiting document whose legal deadline is closest. */
  function claimWaitingRow(tenantId: string) {
    const nowIso = new Date(now()).toISOString();
    const candidate = db
      .select({ id: fiscalOutbox.id, status: fiscalOutbox.status })
      .from(fiscalOutbox)
      .leftJoin(
        fiscalDocuments,
        and(
          eq(fiscalDocuments.id, fiscalOutbox.fiscalDocumentId),
          eq(fiscalDocuments.tenantId, fiscalOutbox.tenantId)
        )
      )
      .where(
        and(
          eq(fiscalOutbox.tenantId, tenantId),
          inArray(fiscalOutbox.status, ['contingency', 'awaiting_confirmation']),
          isNull(fiscalOutbox.claimToken),
          or(isNull(fiscalOutbox.nextRetryAt), lte(fiscalOutbox.nextRetryAt, nowIso))
        )
      )
      .orderBy(
        desc(fiscalOutbox.priority),
        sql`${deadlineExpr} IS NULL`,
        asc(deadlineExpr),
        // A sale without a signed document goes before asking about one already sent.
        sql`${fiscalOutbox.status} = 'awaiting_confirmation'`,
        asc(fiscalOutbox.createdAt)
      )
      .limit(1)
      .get();
    return candidate
      ? kernel.claimRow(db, {
          tenantId,
          workerId,
          rowId: candidate.id,
          fromStatus: candidate.status,
          nowIso,
        })
      : null;
  }

  const warnedDeadlines = new Set<string>();

  /** Log each document once when its 48 hours are about to end, and once when they did. */
  function warnAboutDeadlines(tenantId: string): void {
    const urgent = db
      .select({ id: fiscalDocuments.id, deadlineAt: deadlineExpr })
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.tenantId, tenantId),
          eq(fiscalDocuments.status, 'contingency'),
          sql`json_extract(${fiscalDocuments.providerResponse}, '$.serviceRestoredAt') IS NOT NULL`,
          lte(deadlineExpr, new Date(now() + CONTINGENCY_DEADLINE_ALERT_MS).toISOString())
        )
      )
      .all();
    for (const { id, deadlineAt } of urgent) {
      const expired = deadlineAt !== null && Date.parse(deadlineAt) <= now();
      const key = `${id}:${expired}`;
      if (warnedDeadlines.has(key)) continue;
      warnedDeadlines.add(key);
      log.warn(
        { tenantId, fiscalDocumentId: id, deadlineAt },
        expired ? 'fiscal contingency deadline expired' : 'fiscal contingency deadline approaching'
      );
    }
  }

  const tenantQueues = new Map<string, Promise<unknown>>();

  /** One document of a tenant at a time: two would read the same contingency number. */
  function settleNext(
    tenantId: string,
    claim?: () => ClaimedOutboxRow<FiscalOutboxPayload, FiscalOutboxStatus> | null
  ) {
    const run = async () => {
      if (stopped) return { processed: false as const };
      return tickOutbox<FiscalOutboxPayload, FiscalOutboxStatus>(db, tenantId, {
        kernel,
        workerId,
        loggerLabel: 'fiscal-outbox-worker',
        ...(claim ? { claim } : {}),
        process: async ({ row }) => processFiscalRow(row),
        onSettled: (tx, outcome) => recordOutcome(tx, tenantId, outcome),
      });
    };
    const result = (tenantQueues.get(tenantId) ?? Promise.resolve()).then(run, run);
    tenantQueues.set(tenantId, result);
    return result;
  }

  async function reconcileOnceRaw(tenantId: string): Promise<TickOutcome> {
    if (stopped) return { processed: false };
    const result = await settleNext(tenantId, () => claimWaitingRow(tenantId));
    return result.processed
      ? { processed: true, rowId: result.rowId, outcome: result.outcome }
      : { processed: false };
  }

  function maybeEnqueueFiscalAcceptedEvent(
    tx: DatabaseInstance,
    args: {
      row: OutboxRow<FiscalOutboxPayload, FiscalOutboxStatus>;
      payload: FiscalOutboxPayload;
      issued: FiscalAdapterIssueResult;
      acceptedAt: string;
    }
  ): void {
    const { row, payload, issued, acceptedAt } = args;
    const tenant = tx
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, row.tenantId))
      .get();
    if (!tenant || !isModuleActiveInSettings(tenant.settings, 'events-api')) {
      return;
    }

    // A type 03 document left under its contingency number.
    const document = tx
      .select({ documentNumber: fiscalDocuments.documentNumber })
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.id, payload.fiscalDocumentId),
          eq(fiscalDocuments.tenantId, row.tenantId)
        )
      )
      .get();
    const event = projectFiscalDocumentAccepted({
      tenantId: row.tenantId,
      operationEventId: null,
      payload: {
        fiscalDocumentId: payload.fiscalDocumentId,
        cufe: issued.cufe,
        documentNumber: document?.documentNumber ?? payload.adapterInput.resolution.documentNumber,
        source: payload.adapterInput.source,
        sourceId: payload.adapterInput.sourceId,
        countryCode: payload.countryCode,
        providerId: issued.providerId,
        acceptedAt,
      },
    });
    if (!event) {
      return;
    }

    enqueueWebhook(tx, {
      tenantId: row.tenantId,
      event,
      idempotencyKey: payload.fiscalDocumentId,
    });
  }

  async function tickOnceRaw(tenantId: string): Promise<TickOutcome> {
    if (stopped) return { processed: false };
    await resumeClockSkewIntents(tenantId);
    const intentProcessed = await materializeNextFiscalEmissionIntent({ db, tenantId, log });
    const result = await settleNext(tenantId);

    if (result.processed) {
      return {
        processed: true,
        ...(intentProcessed ? { intentProcessed: true } : {}),
        rowId: result.rowId,
        outcome: result.outcome,
      };
    }

    const reconciled = await reconcileOnceRaw(tenantId);
    if (reconciled.processed) {
      return {
        ...reconciled,
        ...(intentProcessed ? { intentProcessed: true } : {}),
      };
    }

    return intentProcessed
      ? { processed: true, intentProcessed: true }
      : { processed: false, intentProcessed: false };
  }

  function tickOnce(tenantId: string): Promise<TickOutcome> {
    return activity.tryRun(() => tickOnceRaw(tenantId)) ?? Promise.resolve({ processed: false });
  }

  function reconcileOnce(tenantId: string): Promise<TickOutcome> {
    return (
      activity.tryRun(() => reconcileOnceRaw(tenantId)) ?? Promise.resolve({ processed: false })
    );
  }

  function getCircuitSnapshot(tenantId: string, providerId: string): FiscalCircuitSnapshot {
    return circuitBreaker.getSnapshot(tenantId, providerId);
  }

  function allowProbeNow(tenantId: string): void {
    circuitBreaker.allowProbeNow(tenantId);
  }

  function resetCircuitBreaker(tenantId?: string): void {
    circuitBreaker.reset(tenantId);
  }

  async function refreshMetadataForAllTenants(): Promise<void> {
    try {
      const ids = await tenantIdsProvider();
      const nowIso = new Date(now()).toISOString();
      for (const tenantId of ids) {
        const aggregate = await db
          .select({
            pendingCount: count(),
            oldestPendingAt: min(fiscalOutbox.createdAt),
          })
          .from(fiscalOutbox)
          .where(
            and(
              eq(fiscalOutbox.tenantId, tenantId),
              sql`${fiscalOutbox.status} IN ('queued', 'submitting', 'awaiting_confirmation', 'retrying', 'contingency')`
            )
          )
          .get();
        await refreshPendingCount(db, {
          tenantId,
          outboxKind: 'fiscal',
          pendingCount: aggregate?.pendingCount ?? 0,
          oldestPendingAt: aggregate?.oldestPendingAt ?? null,
          nowIso,
        });
      }
    } catch (err) {
      log.warn({ err }, 'fiscal worker metadata refresh failed');
    }
  }

  async function periodicTick(): Promise<void> {
    if (stopped) return;
    try {
      const ids = await tenantIdsProvider();
      for (const tenantId of ids) {
        try {
          warnAboutDeadlines(tenantId);
          const MAX_PER_TENANT_PER_TICK = 25;
          for (let i = 0; i < MAX_PER_TENANT_PER_TICK; i++) {
            const result = await tickOnceRaw(tenantId);
            if (!result.processed) break;
          }
        } catch (err) {
          log.warn({ err, tenantId }, 'fiscal worker tenant tick failed');
        }
      }
    } catch (err) {
      log.warn({ err }, 'fiscal worker periodic tick failed');
    }
  }

  let periodicTickInFlight = false;

  function runPeriodicTick(): void {
    if (periodicTickInFlight) return;
    periodicTickInFlight = true;
    const run = activity.tryRun(async () => {
      try {
        await periodicTick();
      } finally {
        periodicTickInFlight = false;
      }
    });
    if (!run) {
      periodicTickInFlight = false;
    }
  }

  function start(): void {
    if (intervalHandle) return;
    activity.reopen();
    stopped = false;
    log.info({ workerId, intervalMs }, 'fiscal worker started');
    void activity.tryRun(async () => {
      await sweepStaleClaims();
      runPeriodicTick();
    });
    intervalHandle = setInterval(() => {
      runPeriodicTick();
    }, intervalMs);
    staleSweepHandle = setInterval(() => {
      void activity.tryRun(async () => {
        await sweepStaleClaims();
        await refreshMetadataForAllTenants();
      });
    }, STALE_CLAIM_MS);
    if (typeof intervalHandle.unref === 'function') intervalHandle.unref();
    if (typeof staleSweepHandle.unref === 'function') staleSweepHandle.unref();
  }

  async function stop(): Promise<void> {
    stopped = true;
    if (intervalHandle) {
      clearInterval(intervalHandle);
      intervalHandle = null;
    }
    if (staleSweepHandle) {
      clearInterval(staleSweepHandle);
      staleSweepHandle = null;
    }
    await activity.stop();
    log.info({ workerId }, 'fiscal worker stopped');
  }

  return {
    tickOnce,
    reconcileOnce,
    getCircuitSnapshot,
    allowProbeNow,
    noteClockProbed: (tenantId: string) => {
      lastClockProbeAt.set(tenantId, now());
    },
    resetCircuitBreaker,
    start,
    stop,
  };
}

// =============================================================================
// Default singleton (boot-time wiring)
// =============================================================================

let defaultWorker: FiscalWorker | null = null;

export function setDefaultFiscalWorker(worker: FiscalWorker | null): void {
  defaultWorker = worker;
}

export function getDefaultFiscalWorker(): FiscalWorker | null {
  return defaultWorker;
}

export async function tickDefaultFiscalWorker(tenantId: string): Promise<void> {
  const worker = defaultWorker;
  if (!worker) return;
  await worker.tickOnce(tenantId);
}
