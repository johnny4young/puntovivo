/**
 * Fiscal worker daemon & DIAN reconciler.
 *
 * Drains `fiscal_outbox` rows and reconciles non-terminal provider states.
 *
 * Lifecycle:
 *
 *   queued -> submitting -> accepted (terminal)
 *                       \-> rejected / dead_letter (terminal)
 *                       \-> awaiting_confirmation (non-terminal; doc=sent, polled via fetchStatus)
 *                       \-> contingency (non-terminal; doc=contingency, retransmitted on recovery)
 *                       \-> retrying -> dead_letter (recoverable transport exceptions)
 *
 * Only `accepted` and `rejected` are terminal DIAN verdicts (`pending` from
 * draft/mock non-transmitting packs such as MX/CL completes its outbox row
 * cleanly without entering contingency). When an adapter returns `sent` or
 * `contingency`, the worker defers the outbox row with a scheduled check time
 * and a periodic reconciler polls `fetchStatus` for `sent` documents and
 * retransmits `contingency` documents prioritized by earliest 48-hour deadline.
 *
 * A per-tenant circuit breaker short-circuits queued emissions straight into
 * contingency after a confirmed transport outage so bursts do not serialize
 * behind repeated 20–60s SOAP timeouts.
 *
 * @module services/fiscal/fiscal-worker
 */

import { and, asc, count, desc, eq, isNotNull, isNull, lte, min, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  fiscalDocuments,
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
  type ClaimedOutboxRow,
  type NormalizedOutboxError,
  type OutboxProcessResult,
  type OutboxRetryPolicy,
  type OutboxRow,
} from '../../lib/outbox/index.js';
import { createModuleLogger, type PuntovivoLogger } from '../../logging/logger.js';
import { WorkerActivityTracker } from '../../lib/worker-activity.js';
import { normalizeFiscalError } from './error-normalizer.js';
import { FiscalProviderError, toOutboxError, type NormalizedFiscalErrorKind } from './errors.js';
import { getFiscalAdapter } from './registry.js';
import { withLiveFiscalSecrets } from './issuer-context.js';
import { enqueueWebhook } from '../events/enqueue-webhook.js';
import { projectFiscalDocumentAccepted } from '../events/projector.js';
import { isModuleActiveInSettings } from '../modules/manifest.js';
import { readLiveTenantSettings } from './orchestrator/helpers.js';
import {
  materializeNextFiscalEmissionIntent,
  sweepStaleFiscalIntentClaims,
} from './orchestrator/intents.js';
import { FiscalCircuitBreaker, type FiscalCircuitSnapshot } from './circuit-breaker.js';

const fallbackLog = createModuleLogger('services/fiscal/fiscal-worker');

const DEFAULT_INTERVAL_MS = 30_000;
const STALE_CLAIM_MS = 5 * 60_000; // 5 minutes
const ADAPTER_TIMEOUT_MS = 60_000;
const DEFAULT_SENT_POLL_INTERVAL_MS = 30_000;
const MAX_SENT_POLL_INTERVAL_MS = 30 * 60_000;
const CONTINGENCY_WINDOW_MS = 48 * 60 * 60 * 1000;
const CONTINGENCY_DEADLINE_ALERT_MS = 12 * 60 * 60 * 1000;

/** Only confirmed transport/authority availability failures trip the tenant circuit breaker. */
const CIRCUIT_TRIPPING_ERROR_KINDS: ReadonlySet<NormalizedFiscalErrorKind> = new Set([
  'NETWORK_TIMEOUT',
  'PROVIDER_5XX',
  'RATE_LIMITED',
]);

export interface FiscalOutboxPayload {
  countryCode: string;
  providerId: string;
  fiscalDocumentId: string;
  adapterInput: FiscalAdapterIssueInput;
}

export interface FiscalOutageEvent {
  kind: 'outage_started' | 'outage_ended';
  tenantId: string;
  providerId: string;
  at: string;
  outageStartedAt: string | null;
  reason?: string;
}

export interface FiscalWorker {
  tickOnce(tenantId: string): Promise<TickOutcome>;
  reconcileOnce(tenantId: string): Promise<TickOutcome>;
  getCircuitSnapshot(tenantId: string, providerId: string): FiscalCircuitSnapshot;
  allowProbeNow(tenantId: string): void;
  resetCircuitBreaker(tenantId?: string): void;
  start(): void;
  stop(): Promise<void>;
}

export interface TickOutcome {
  processed: boolean;
  /** A local fiscal intent was claimed even when no provider row was ready. */
  intentProcessed?: boolean;
  rowId?: string;
  outcome?: 'completed' | 'retrying' | 'dead_letter' | 'deferred' | 'lost_claim';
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
  onOutageEvent?: (event: FiscalOutageEvent) => void;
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
      reject(new Error(`Fiscal adapter call exceeded ${timeoutMs}ms`));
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

function parseIsoMs(raw: unknown): number {
  if (typeof raw !== 'string') return Number.POSITIVE_INFINITY;
  const parsed = Date.parse(raw);
  return Number.isFinite(parsed) ? parsed : Number.POSITIVE_INFINITY;
}

function parseDeadlineMs(providerResponse: unknown): { deadlineAt: string | null; ms: number } {
  const rec = asRecord(providerResponse);
  const raw = typeof rec?.contingencyDeadlineAt === 'string' ? rec.contingencyDeadlineAt : null;
  const ms = parseIsoMs(raw);
  if (!raw || !Number.isFinite(ms)) return { deadlineAt: null, ms: Number.POSITIVE_INFINITY };
  return { deadlineAt: raw, ms };
}

/**
 * Preserve the earliest recorded contingency start/deadline across retries so
 * repeated transient failures never push the statutory 48h deadline forward.
 */
function mergePreservingContingencyWindow(
  previous: Record<string, unknown> | null,
  incoming: Record<string, unknown> | null,
  fallbackStartedAtIso: string
): Record<string, unknown> {
  const prevStartMs = parseIsoMs(previous?.contingencyStartedAt);
  const nextStartMs = parseIsoMs(incoming?.contingencyStartedAt);
  const preservedStart =
    Number.isFinite(prevStartMs) && (!Number.isFinite(nextStartMs) || prevStartMs <= nextStartMs)
      ? (previous!.contingencyStartedAt as string)
      : Number.isFinite(nextStartMs)
        ? (incoming!.contingencyStartedAt as string)
        : fallbackStartedAtIso;

  const prevDeadline = parseDeadlineMs(previous);
  const nextDeadline = parseDeadlineMs(incoming);
  const preservedDeadline =
    prevDeadline.deadlineAt && prevDeadline.ms <= nextDeadline.ms
      ? prevDeadline.deadlineAt
      : (nextDeadline.deadlineAt ??
        new Date(Date.parse(preservedStart) + CONTINGENCY_WINDOW_MS).toISOString());

  return {
    ...(previous ?? {}),
    ...(incoming ?? {}),
    contingencyStartedAt: preservedStart,
    contingencyDeadlineAt: preservedDeadline,
  };
}

function computeNextSentPollMs(baseMs: number, pollCount: number): number {
  const factor = Math.pow(2, Math.min(pollCount, 6));
  return Math.min(baseMs * factor, MAX_SENT_POLL_INTERVAL_MS);
}

function isRealProviderCufe(cufe: string | null | undefined): cufe is string {
  return typeof cufe === 'string' && cufe.length > 0 && !cufe.startsWith('pending-');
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
    onOutageEvent,
  } = opts;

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

  function emitOutageEventSafely(event: FiscalOutageEvent): void {
    if (!onOutageEvent) return;
    try {
      onOutageEvent(event);
    } catch (err) {
      log.warn({ err, event }, 'fiscal outage event observer threw (ignored)');
    }
  }

  function recordCircuitOutage(
    tenantId: string,
    providerId: string,
    reason: string,
    nowMs: number
  ) {
    const res = circuitBreaker.recordFailure(tenantId, providerId, reason, nowMs);
    if (res.transitionedToOpen) {
      log.warn(
        {
          tenantId,
          providerId,
          outageStartedAt: res.outageStartedAt,
          nextProbeAt: res.nextProbeAtIso,
          reason,
        },
        'fiscal provider outage started (circuit open)'
      );
      emitOutageEventSafely({
        kind: 'outage_started',
        tenantId,
        providerId,
        at: res.outageStartedAt,
        outageStartedAt: res.outageStartedAt,
        reason,
      });
    }
    return res;
  }

  function recordCircuitRecovery(tenantId: string, providerId: string, nowMs: number) {
    const res = circuitBreaker.recordSuccess(tenantId, providerId, nowMs);
    if (res.transitionedToClosed && res.outageEndedAt) {
      log.info(
        {
          tenantId,
          providerId,
          outageStartedAt: res.outageStartedAt,
          outageEndedAt: res.outageEndedAt,
        },
        'fiscal provider outage ended (circuit closed)'
      );
      emitOutageEventSafely({
        kind: 'outage_ended',
        tenantId,
        providerId,
        at: res.outageEndedAt,
        outageStartedAt: res.outageStartedAt,
      });
    }
    return res;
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
          updatedAt: new Date(now()).toISOString(),
        })
        .where(and(isNotNull(fiscalOutbox.lockedAt), lte(fiscalOutbox.lockedAt, cutoff)));
    } catch (err) {
      log.warn({ err }, 'fiscal worker stale-claim sweep failed');
    }
  }

  async function pollSentDocument(
    row: OutboxRow<FiscalOutboxPayload, FiscalOutboxStatus>,
    adapter: FiscalAdapter,
    existingDoc: {
      cufe: string;
      providerResponse: Record<string, unknown> | null;
      xmlRef: string | null;
    }
  ): Promise<OutboxProcessResult<FiscalOutboxStatus>> {
    const payload = row.payload;
    const prevResp = asRecord(existingDoc.providerResponse) ?? {};
    const prevPolls = typeof prevResp.statusPollCount === 'number' ? prevResp.statusPollCount : 0;

    if (!adapter.capabilities.supportsFetchStatus) {
      const nextRetryAt = new Date(now() + MAX_SENT_POLL_INTERVAL_MS).toISOString();
      return {
        ok: 'defer',
        status: 'awaiting_confirmation',
        nextRetryAt,
      };
    }

    const circuitCheck = circuitBreaker.check(row.tenantId, payload.providerId, now());
    if (!circuitCheck.allowRequest) {
      return {
        ok: 'defer',
        status: 'awaiting_confirmation',
        nextRetryAt: circuitCheck.nextProbeAtIso,
        error: {
          errorCode: 'CIRCUIT_OPEN',
          providerMessage: `Fiscal provider circuit open (${circuitCheck.reason}); status poll deferred`,
          recoverable: true,
        },
      };
    }

    try {
      const status = await withAdapterTimeout(
        adapter.fetchStatus(existingDoc.cufe, {
          environment: payload.adapterInput.environment,
          providerResponse: prevResp,
        }),
        ADAPTER_TIMEOUT_MS
      );
      const afterMs = now();
      const afterIso = new Date(afterMs).toISOString();
      if (circuitCheck.isProbe) {
        recordCircuitRecovery(row.tenantId, payload.providerId, afterMs);
      }

      const nextResp: Record<string, unknown> = {
        ...prevResp,
        statusPollCount: prevPolls + 1,
        lastStatusCheckedAt: afterIso,
        lastPolledStatus: status,
      };

      if (status === 'accepted') {
        return {
          ok: true,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'accepted',
                providerResponse: nextResp,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();

            try {
              tx.transaction(eventTx =>
                maybeEnqueueFiscalAcceptedEvent(eventTx, {
                  row,
                  payload,
                  issued: {
                    cufe: existingDoc.cufe,
                    status: 'accepted',
                    providerId: adapter.providerId,
                    providerResponse: nextResp,
                    xmlRef: existingDoc.xmlRef,
                  },
                  acceptedAt: afterIso,
                })
              );
            } catch (err) {
              log.warn(
                { err, tenantId: row.tenantId, fiscalDocumentId: payload.fiscalDocumentId },
                'fiscal accepted webhook enqueue failed (non-blocking)'
              );
            }
          },
        };
      }

      if (status === 'rejected') {
        const rejectedError = toOutboxError(
          normalizeFiscalError(
            new FiscalProviderError('PROVIDER_REJECTED', {
              message: 'Fiscal authority rejected document during status reconciliation',
              providerCode: 'DIAN_STATUS_REJECTED',
            }),
            adapter.providerId
          )
        );
        return {
          ok: false,
          error: rejectedError,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'rejected',
                providerResponse: nextResp,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
          },
        };
      }

      if (status === 'voided') {
        return {
          ok: true,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                providerResponse: nextResp,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
          },
        };
      }

      if (status === 'contingency') {
        const mergedContResp = mergePreservingContingencyWindow(prevResp, nextResp, afterIso);
        return {
          ok: 'defer',
          status: 'contingency',
          nextRetryAt: new Date(
            afterMs + computeNextSentPollMs(sentPollIntervalMs, prevPolls)
          ).toISOString(),
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'contingency',
                providerResponse: mergedContResp,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
          },
        };
      }

      // Still pending/sent at DIAN — schedule next poll without consuming dead-letter budget.
      const nextRetryAt = new Date(
        afterMs + computeNextSentPollMs(sentPollIntervalMs, prevPolls)
      ).toISOString();
      return {
        ok: 'defer',
        status: 'awaiting_confirmation',
        nextRetryAt,
        persist: tx => {
          tx.update(fiscalDocuments)
            .set({
              status: 'sent',
              providerResponse: nextResp,
              updatedAt: afterIso,
            })
            .where(
              and(
                eq(fiscalDocuments.id, payload.fiscalDocumentId),
                eq(fiscalDocuments.tenantId, row.tenantId)
              )
            )
            .run();
        },
      };
    } catch (err) {
      const afterMs = now();
      const afterIso = new Date(afterMs).toISOString();
      const normalized = normalizeFiscalError(err, adapter.providerId);
      const nextResp: Record<string, unknown> = {
        ...prevResp,
        statusPollCount: prevPolls + 1,
        lastStatusCheckedAt: afterIso,
        lastStatusError: normalized.normalizedKind,
      };

      if (!normalized.recoverable) {
        if (circuitCheck.isProbe) circuitBreaker.releaseProbe(row.tenantId, payload.providerId);
        // Non-recoverable configuration/auth errors escalate to dead_letter without overwriting doc=sent.
        return {
          ok: false,
          error: toOutboxError(normalized),
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                providerResponse: nextResp,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
          },
        };
      }

      const failure = CIRCUIT_TRIPPING_ERROR_KINDS.has(normalized.normalizedKind)
        ? recordCircuitOutage(row.tenantId, payload.providerId, normalized.normalizedKind, afterMs)
        : null;
      if (!failure && circuitCheck.isProbe) {
        circuitBreaker.releaseProbe(row.tenantId, payload.providerId);
      }
      const nextRetryAt =
        failure?.nextProbeAtIso ??
        new Date(afterMs + computeNextSentPollMs(sentPollIntervalMs, prevPolls)).toISOString();

      return {
        ok: 'defer',
        status: 'awaiting_confirmation',
        nextRetryAt,
        error: toOutboxError(normalized),
        persist: tx => {
          tx.update(fiscalDocuments)
            .set({
              providerResponse: nextResp,
              updatedAt: afterIso,
            })
            .where(
              and(
                eq(fiscalDocuments.id, payload.fiscalDocumentId),
                eq(fiscalDocuments.tenantId, row.tenantId)
              )
            )
            .run();
        },
      };
    }
  }

  async function processFiscalRow(
    row: OutboxRow<FiscalOutboxPayload, FiscalOutboxStatus>
  ): Promise<OutboxProcessResult<FiscalOutboxStatus>> {
    const payload = row.payload;
    const adapter = resolveAdapter(payload.countryCode);
    const startMs = now();
    const startIso = new Date(startMs).toISOString();

    const existingDoc = db
      .select({
        status: fiscalDocuments.status,
        cufe: fiscalDocuments.cufe,
        providerResponse: fiscalDocuments.providerResponse,
        xmlRef: fiscalDocuments.xmlRef,
      })
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.id, payload.fiscalDocumentId),
          eq(fiscalDocuments.tenantId, row.tenantId)
        )
      )
      .get();

    // Idempotency guards: never re-issue an already-terminal document.
    if (existingDoc?.status === 'accepted' || existingDoc?.status === 'voided') {
      return { ok: true };
    }
    if (existingDoc?.status === 'rejected') {
      return {
        ok: false,
        error: toOutboxError(
          normalizeFiscalError(
            new FiscalProviderError('PROVIDER_REJECTED', {
              message: 'Fiscal document is already rejected',
              providerCode: 'ALREADY_REJECTED',
            }),
            adapter.providerId
          )
        ),
      };
    }

    // Never allow a `sent` document to fall through to `issue()` or be overwritten on provider swap.
    if (existingDoc?.status === 'sent') {
      if (!isRealProviderCufe(existingDoc.cufe)) {
        return {
          ok: 'defer',
          status: 'awaiting_confirmation',
          nextRetryAt: new Date(startMs + MAX_SENT_POLL_INTERVAL_MS).toISOString(),
          error: {
            errorCode: 'MISSING_CUFE',
            providerMessage: 'Sent fiscal document is missing a provider CUFE for status polling',
            recoverable: false,
          },
        };
      }
      if (adapter.providerId !== payload.providerId) {
        return {
          ok: 'defer',
          status: 'awaiting_confirmation',
          nextRetryAt: new Date(startMs + MAX_SENT_POLL_INTERVAL_MS).toISOString(),
          error: {
            errorCode: 'PROVIDER_MISMATCH',
            providerMessage: `Sent document provider '${payload.providerId}' does not match active adapter '${adapter.providerId}'`,
            recoverable: false,
          },
        };
      }
      return pollSentDocument(row, adapter, {
        cufe: existingDoc.cufe,
        providerResponse: asRecord(existingDoc.providerResponse),
        xmlRef: existingDoc.xmlRef,
      });
    }

    const prevResp = asRecord(existingDoc?.providerResponse);
    const circuitCheck = circuitBreaker.check(row.tenantId, payload.providerId, startMs);
    if (!circuitCheck.allowRequest) {
      const shortCircuitResp = mergePreservingContingencyWindow(
        prevResp,
        {
          circuitShortCircuited: true,
          contingencyReason: circuitCheck.reason,
          contingencyStartedAt: circuitCheck.outageStartedAt,
        },
        circuitCheck.outageStartedAt
      );
      const circuitErr: NormalizedOutboxError = {
        errorCode: 'CIRCUIT_OPEN',
        providerMessage: `Fiscal provider circuit open (${circuitCheck.reason}); deferred to contingency`,
        recoverable: true,
        details: {
          outageStartedAt: circuitCheck.outageStartedAt,
          nextProbeAt: circuitCheck.nextProbeAtIso,
        },
      };
      return {
        ok: 'defer',
        status: 'contingency',
        nextRetryAt: circuitCheck.nextProbeAtIso,
        error: circuitErr,
        persist: tx => {
          tx.update(fiscalDocuments)
            .set({
              status: 'contingency',
              providerResponse: shortCircuitResp,
              updatedAt: startIso,
            })
            .where(
              and(
                eq(fiscalDocuments.id, payload.fiscalDocumentId),
                eq(fiscalDocuments.tenantId, row.tenantId)
              )
            )
            .run();
        },
      };
    }

    try {
      if (adapter.providerId !== payload.providerId) {
        if (circuitCheck.isProbe) circuitBreaker.releaseProbe(row.tenantId, payload.providerId);
        throw new TypeError('Frozen fiscal provider no longer matches the active country adapter');
      }

      // Before re-issuing a document that already carries a real provider CUFE and may
      // have been transmitted before a timeout/crash, check authority status first so a
      // duplicate submission never triggers DIAN Regla 90 rejection on an accepted doc.
      const maybeAlreadyTransmitted =
        existingDoc?.status === 'contingency' &&
        isRealProviderCufe(existingDoc.cufe) &&
        prevResp?.transmitted !== false &&
        adapter.capabilities.supportsFetchStatus;
      if (maybeAlreadyTransmitted) {
        try {
          const remoteStatus = await withAdapterTimeout(
            adapter.fetchStatus(existingDoc.cufe, {
              environment: payload.adapterInput.environment,
              providerResponse: prevResp,
            }),
            ADAPTER_TIMEOUT_MS
          );
          const lookupMs = now();
          const lookupIso = new Date(lookupMs).toISOString();
          if (remoteStatus === 'accepted') {
            recordCircuitRecovery(row.tenantId, payload.providerId, lookupMs);
            return {
              ok: true,
              persist: tx => {
                tx.update(fiscalDocuments)
                  .set({
                    status: 'accepted',
                    providerResponse: {
                      ...(prevResp ?? {}),
                      reconciledBeforeReissue: true,
                      lastStatusCheckedAt: lookupIso,
                    },
                    updatedAt: lookupIso,
                  })
                  .where(
                    and(
                      eq(fiscalDocuments.id, payload.fiscalDocumentId),
                      eq(fiscalDocuments.tenantId, row.tenantId)
                    )
                  )
                  .run();
                try {
                  tx.transaction(eventTx =>
                    maybeEnqueueFiscalAcceptedEvent(eventTx, {
                      row,
                      payload,
                      issued: {
                        cufe: existingDoc.cufe,
                        status: 'accepted',
                        providerId: adapter.providerId,
                        providerResponse: prevResp,
                        xmlRef: existingDoc.xmlRef,
                      },
                      acceptedAt: lookupIso,
                    })
                  );
                } catch (err) {
                  log.warn(
                    { err, tenantId: row.tenantId, fiscalDocumentId: payload.fiscalDocumentId },
                    'fiscal accepted webhook enqueue failed (non-blocking)'
                  );
                }
              },
            };
          }
          if (remoteStatus === 'rejected') {
            recordCircuitRecovery(row.tenantId, payload.providerId, lookupMs);
            return {
              ok: false,
              error: toOutboxError(
                normalizeFiscalError(
                  new FiscalProviderError('PROVIDER_REJECTED', {
                    message: 'Fiscal authority rejected previously transmitted document',
                    providerCode: 'DIAN_STATUS_REJECTED',
                  }),
                  adapter.providerId
                )
              ),
              persist: tx => {
                tx.update(fiscalDocuments)
                  .set({
                    status: 'rejected',
                    providerResponse: {
                      ...(prevResp ?? {}),
                      reconciledBeforeReissue: true,
                      lastStatusCheckedAt: lookupIso,
                    },
                    updatedAt: lookupIso,
                  })
                  .where(
                    and(
                      eq(fiscalDocuments.id, payload.fiscalDocumentId),
                      eq(fiscalDocuments.tenantId, row.tenantId)
                    )
                  )
                  .run();
              },
            };
          }
          if (remoteStatus === 'sent') {
            recordCircuitRecovery(row.tenantId, payload.providerId, lookupMs);
            return {
              ok: 'defer',
              status: 'awaiting_confirmation',
              nextRetryAt: new Date(lookupMs + sentPollIntervalMs).toISOString(),
              persist: tx => {
                tx.update(fiscalDocuments)
                  .set({
                    status: 'sent',
                    providerResponse: { ...(prevResp ?? {}), lastStatusCheckedAt: lookupIso },
                    updatedAt: lookupIso,
                  })
                  .where(
                    and(
                      eq(fiscalDocuments.id, payload.fiscalDocumentId),
                      eq(fiscalDocuments.tenantId, row.tenantId)
                    )
                  )
                  .run();
              },
            };
          }
        } catch (lookupErr) {
          const lookupNorm = normalizeFiscalError(lookupErr, adapter.providerId);
          if (CIRCUIT_TRIPPING_ERROR_KINDS.has(lookupNorm.normalizedKind)) {
            const lookupMs = now();
            const lookupIso = new Date(lookupMs).toISOString();
            const outage = recordCircuitOutage(
              row.tenantId,
              payload.providerId,
              lookupNorm.normalizedKind,
              lookupMs
            );
            return {
              ok: 'defer',
              status: 'contingency',
              nextRetryAt: outage.nextProbeAtIso,
              error: toOutboxError(lookupNorm),
              persist: tx => {
                tx.update(fiscalDocuments)
                  .set({
                    status: 'contingency',
                    providerResponse: mergePreservingContingencyWindow(prevResp, null, lookupIso),
                    updatedAt: lookupIso,
                  })
                  .where(
                    and(
                      eq(fiscalDocuments.id, payload.fiscalDocumentId),
                      eq(fiscalDocuments.tenantId, row.tenantId)
                    )
                  )
                  .run();
              },
            };
          }
        }
      }

      // Fiscal secrets are never frozen into the payload; read them live.
      const tenantSettings = withLiveFiscalSecrets(
        payload.adapterInput.tenantSettings,
        await readLiveTenantSettings(db, payload.adapterInput.tenantId)
      );
      const issued = await withAdapterTimeout(
        adapter.issue({ ...payload.adapterInput, tenantSettings }),
        ADAPTER_TIMEOUT_MS
      );
      const afterMs = now();
      const afterIso = new Date(afterMs).toISOString();

      if (issued.status === 'accepted') {
        recordCircuitRecovery(row.tenantId, payload.providerId, afterMs);
        return {
          ok: true,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'accepted',
                cufe: issued.cufe,
                providerResponse: issued.providerResponse,
                xmlRef: issued.xmlRef,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();

            tx.update(fiscalOutbox)
              .set({ cufe: issued.cufe, updatedAt: afterIso })
              .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
              .run();

            try {
              tx.transaction(eventTx =>
                maybeEnqueueFiscalAcceptedEvent(eventTx, {
                  row,
                  payload,
                  issued,
                  acceptedAt: afterIso,
                })
              );
            } catch (err) {
              log.warn(
                { err, tenantId: row.tenantId, fiscalDocumentId: payload.fiscalDocumentId },
                'fiscal accepted webhook enqueue failed (non-blocking)'
              );
            }
          },
        };
      }

      // Non-transmitting draft packs (MX CFDI draft, CL DTE draft) return `pending`.
      // Complete their outbox row cleanly without entering contingency or tripping the breaker.
      if (issued.status === 'pending') {
        if (circuitCheck.isProbe) circuitBreaker.releaseProbe(row.tenantId, payload.providerId);
        return {
          ok: true,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'pending',
                cufe: issued.cufe,
                providerResponse: issued.providerResponse,
                xmlRef: issued.xmlRef,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
            tx.update(fiscalOutbox)
              .set({ cufe: issued.cufe, updatedAt: afterIso })
              .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
              .run();
          },
        };
      }

      if (issued.status === 'rejected') {
        recordCircuitRecovery(row.tenantId, payload.providerId, afterMs);
        const rejectedError = toOutboxError(
          normalizeFiscalError(
            new FiscalProviderError('PROVIDER_REJECTED', {
              message: 'Fiscal authority rejected document',
              providerCode: 'PROVIDER_REJECTED',
            }),
            adapter.providerId
          )
        );
        return {
          ok: false,
          error: rejectedError,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'rejected',
                cufe: issued.cufe,
                providerResponse: issued.providerResponse,
                xmlRef: issued.xmlRef,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
            tx.update(fiscalOutbox)
              .set({ cufe: issued.cufe, updatedAt: afterIso })
              .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
              .run();
          },
        };
      }

      if (issued.status === 'sent') {
        recordCircuitRecovery(row.tenantId, payload.providerId, afterMs);
        const nextRetryAt = new Date(afterMs + sentPollIntervalMs).toISOString();
        return {
          ok: 'defer',
          status: 'awaiting_confirmation',
          nextRetryAt,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'sent',
                cufe: issued.cufe,
                providerResponse: issued.providerResponse,
                xmlRef: issued.xmlRef,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
            tx.update(fiscalOutbox)
              .set({ cufe: issued.cufe, updatedAt: afterIso })
              .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
              .run();
          },
        };
      }

      if (issued.status === 'contingency') {
        const respRec = asRecord(issued.providerResponse);
        const contingencyReason =
          typeof respRec?.contingencyReason === 'string'
            ? respRec.contingencyReason
            : 'CONTINGENCY_PENDING';
        const outage = recordCircuitOutage(
          row.tenantId,
          payload.providerId,
          contingencyReason,
          afterMs
        );
        const mergedResp = mergePreservingContingencyWindow(prevResp, respRec, afterIso);
        const contingencyErr: NormalizedOutboxError = {
          errorCode: 'CONTINGENCY_PENDING',
          providerMessage: `Fiscal document in contingency (${contingencyReason}); queued for retransmission`,
          recoverable: true,
          details: {
            outageStartedAt: outage.outageStartedAt,
            nextProbeAt: outage.nextProbeAtIso,
          },
        };
        return {
          ok: 'defer',
          status: 'contingency',
          nextRetryAt: outage.nextProbeAtIso,
          error: contingencyErr,
          persist: tx => {
            tx.update(fiscalDocuments)
              .set({
                status: 'contingency',
                cufe: issued.cufe,
                providerResponse: mergedResp,
                xmlRef: issued.xmlRef,
                retries: sql`${fiscalDocuments.retries} + 1`,
                updatedAt: afterIso,
              })
              .where(
                and(
                  eq(fiscalDocuments.id, payload.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, row.tenantId)
                )
              )
              .run();
            tx.update(fiscalOutbox)
              .set({ cufe: issued.cufe, updatedAt: afterIso })
              .where(and(eq(fiscalOutbox.id, row.id), eq(fiscalOutbox.tenantId, row.tenantId)))
              .run();
          },
        };
      }

      throw new TypeError(`Unexpected fiscal adapter status: ${String(issued.status)}`);
    } catch (err) {
      const afterMs = now();
      const afterIso = new Date(afterMs).toISOString();
      const normalized = normalizeFiscalError(err, adapter.providerId);
      if (CIRCUIT_TRIPPING_ERROR_KINDS.has(normalized.normalizedKind)) {
        recordCircuitOutage(row.tenantId, payload.providerId, normalized.normalizedKind, afterMs);
      } else if (normalized.normalizedKind === 'PROVIDER_REJECTED') {
        recordCircuitRecovery(row.tenantId, payload.providerId, afterMs);
      } else if (circuitCheck.isProbe) {
        circuitBreaker.releaseProbe(row.tenantId, payload.providerId);
      }
      const docStatus = normalized.recoverable ? 'contingency' : 'rejected';
      const nextRespOnErr = normalized.recoverable
        ? mergePreservingContingencyWindow(
            prevResp,
            { contingencyReason: normalized.normalizedKind },
            afterIso
          )
        : undefined;

      return {
        ok: false,
        error: toOutboxError(normalized),
        persist: tx => {
          tx.update(fiscalDocuments)
            .set({
              status: docStatus,
              ...(nextRespOnErr ? { providerResponse: nextRespOnErr } : {}),
              retries: sql`${fiscalDocuments.retries} + 1`,
              updatedAt: afterIso,
            })
            .where(
              and(
                eq(fiscalDocuments.id, payload.fiscalDocumentId),
                eq(fiscalDocuments.tenantId, row.tenantId)
              )
            )
            .run();
        },
      };
    }
  }

  function settleClaimedRow(
    tenantId: string,
    claimed: ClaimedOutboxRow<FiscalOutboxPayload, FiscalOutboxStatus>,
    result: OutboxProcessResult<FiscalOutboxStatus>
  ): 'completed' | 'retrying' | 'dead_letter' | 'deferred' | 'lost_claim' {
    return db.transaction(
      tx => {
        let settled: 'completed' | 'retrying' | 'dead_letter' | 'deferred';
        if (result.ok === true) {
          if (!kernel.complete(tx, claimed)) return 'lost_claim' as const;
          settled = 'completed';
        } else if (result.ok === 'defer') {
          if (
            !kernel.defer(tx, {
              ...claimed,
              status: result.status,
              nextRetryAt: result.nextRetryAt,
              error: result.error ?? null,
              nowIso: new Date(now()).toISOString(),
            })
          ) {
            return 'lost_claim' as const;
          }
          settled = 'deferred';
        } else {
          const failed = kernel.fail(tx, {
            ...claimed,
            error: result.error,
            nowIso: new Date(now()).toISOString(),
          });
          if (!failed.applied) return 'lost_claim' as const;
          settled = failed.status === 'dead_letter' ? 'dead_letter' : 'retrying';
        }
        result.persist?.(tx);
        try {
          tx.transaction(metadataTx => {
            if (settled === 'completed')
              recordSuccess(metadataTx, { tenantId, outboxKind: 'fiscal' });
            else if (settled === 'dead_letter')
              recordFailure(metadataTx, { tenantId, outboxKind: 'fiscal' });
          });
        } catch (err) {
          log.debug({ err, tenantId }, 'fiscal outbox metadata write failed (non-blocking)');
        }
        return settled;
      },
      { behavior: 'immediate' }
    );
  }

  function claimSpecificRow(
    tenantId: string,
    candidateId: string,
    expectedStatus: FiscalOutboxStatus,
    nowIso: string
  ): ClaimedOutboxRow<FiscalOutboxPayload, FiscalOutboxStatus> | null {
    const claimToken = `${workerId}:${nanoid(8)}`;
    const updated = db
      .update(fiscalOutbox)
      .set({
        status: 'submitting',
        claimToken,
        lockedAt: nowIso,
        nextRetryAt: null,
        updatedAt: nowIso,
      })
      .where(
        and(
          eq(fiscalOutbox.id, candidateId),
          eq(fiscalOutbox.tenantId, tenantId),
          eq(fiscalOutbox.status, expectedStatus),
          isNull(fiscalOutbox.claimToken),
          or(isNull(fiscalOutbox.nextRetryAt), lte(fiscalOutbox.nextRetryAt, nowIso))
        )
      )
      .run();
    if (updated.changes !== 1) return null;

    const claimed = db
      .select()
      .from(fiscalOutbox)
      .where(and(eq(fiscalOutbox.id, candidateId), eq(fiscalOutbox.claimToken, claimToken)))
      .get();
    if (!claimed) return null;

    return {
      id: claimed.id,
      tenantId: claimed.tenantId,
      status: claimed.status,
      payload: claimed.payload as unknown as FiscalOutboxPayload,
      payloadVersion: claimed.payloadVersion,
      attempts: claimed.attempts,
      nextRetryAt: claimed.nextRetryAt,
      lastError: (claimed.lastError as NormalizedOutboxError | null) ?? null,
      priority: claimed.priority,
      claimToken,
      lockedAt: claimed.lockedAt,
      createdAt: claimed.createdAt,
      updatedAt: claimed.updatedAt,
    };
  }

  async function processAndSettleReconciled(
    tenantId: string,
    claimed: ClaimedOutboxRow<FiscalOutboxPayload, FiscalOutboxStatus>,
    fallbackStatus: FiscalOutboxStatus
  ): Promise<TickOutcome> {
    let result: OutboxProcessResult<FiscalOutboxStatus>;
    try {
      result = await processFiscalRow(claimed);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      result = {
        ok: 'defer',
        status: fallbackStatus,
        nextRetryAt: new Date(now() + sentPollIntervalMs).toISOString(),
        error: {
          errorCode: 'RECONCILER_THREW',
          providerMessage: message,
          recoverable: true,
        },
      };
    }
    const outcome = settleClaimedRow(tenantId, claimed, result);
    return { processed: true, rowId: claimed.id, outcome };
  }

  function isCircuitCoolingDown(
    tenantId: string,
    providerId: string | null,
    nowMs: number
  ): boolean {
    if (!providerId) return false;
    const snap = circuitBreaker.getSnapshot(tenantId, providerId);
    if (snap.state === 'half_open' && snap.probeInFlight) return true;
    return (
      snap.state === 'open' &&
      snap.nextProbeAtIso !== null &&
      nowMs < Date.parse(snap.nextProbeAtIso)
    );
  }

  /** Reconcile one due `contingency` or `awaiting_confirmation` row for `tenantId`. */
  async function reconcileOnceRaw(tenantId: string): Promise<TickOutcome> {
    if (stopped) return { processed: false };
    const nowMs = now();
    const nowIso = new Date(nowMs).toISOString();

    const deadlineExpr = sql`json_extract(${fiscalDocuments.providerResponse}, '$.contingencyDeadlineAt')`;
    const contingencyCandidates = db
      .select({
        id: fiscalOutbox.id,
        providerId: fiscalOutbox.providerId,
        fiscalDocumentId: fiscalOutbox.fiscalDocumentId,
        priority: fiscalOutbox.priority,
        createdAt: fiscalOutbox.createdAt,
        providerResponse: fiscalDocuments.providerResponse,
      })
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
          eq(fiscalOutbox.status, 'contingency'),
          isNull(fiscalOutbox.claimToken),
          or(isNull(fiscalOutbox.nextRetryAt), lte(fiscalOutbox.nextRetryAt, nowIso))
        )
      )
      .orderBy(
        sql`CASE WHEN ${deadlineExpr} IS NULL THEN 1 ELSE 0 END ASC`,
        asc(deadlineExpr),
        desc(fiscalOutbox.priority),
        asc(fiscalOutbox.createdAt)
      )
      .limit(25)
      .all()
      .map(c => ({ ...c, deadline: parseDeadlineMs(c.providerResponse) }));

    // Log approaching/expired deadline alerts even during open circuit cooldown.
    const urgentAlertCandidate = contingencyCandidates.find(c => {
      const remainingMs = c.deadline.ms - nowMs;
      return Number.isFinite(remainingMs) && remainingMs <= CONTINGENCY_DEADLINE_ALERT_MS;
    });
    if (urgentAlertCandidate) {
      const remainingMs = urgentAlertCandidate.deadline.ms - nowMs;
      log.warn(
        {
          tenantId,
          fiscalDocumentId: urgentAlertCandidate.fiscalDocumentId,
          outboxRowId: urgentAlertCandidate.id,
          contingencyDeadlineAt: urgentAlertCandidate.deadline.deadlineAt,
          remainingMs,
          expired: remainingMs <= 0,
        },
        remainingMs <= 0
          ? 'fiscal contingency deadline expired'
          : 'fiscal contingency deadline approaching'
      );
      if (!isCircuitCoolingDown(tenantId, urgentAlertCandidate.providerId, nowMs)) {
        const claimed = claimSpecificRow(tenantId, urgentAlertCandidate.id, 'contingency', nowIso);
        if (claimed) {
          return processAndSettleReconciled(tenantId, claimed, 'contingency');
        }
      }
    }

    // 2. Poll one due `awaiting_confirmation` (`sent`) document (respecting breaker cooldown).
    const sentCandidates = db
      .select({ id: fiscalOutbox.id, providerId: fiscalOutbox.providerId })
      .from(fiscalOutbox)
      .where(
        and(
          eq(fiscalOutbox.tenantId, tenantId),
          eq(fiscalOutbox.status, 'awaiting_confirmation'),
          isNull(fiscalOutbox.claimToken),
          or(isNull(fiscalOutbox.nextRetryAt), lte(fiscalOutbox.nextRetryAt, nowIso))
        )
      )
      .orderBy(
        desc(fiscalOutbox.priority),
        asc(fiscalOutbox.nextRetryAt),
        asc(fiscalOutbox.createdAt)
      )
      .limit(10)
      .all();

    for (const candidate of sentCandidates) {
      if (isCircuitCoolingDown(tenantId, candidate.providerId, nowMs)) continue;
      const claimed = claimSpecificRow(tenantId, candidate.id, 'awaiting_confirmation', nowIso);
      if (claimed) {
        return processAndSettleReconciled(tenantId, claimed, 'awaiting_confirmation');
      }
    }

    // 3. Retransmit one non-urgent due `contingency` document prioritized by earliest deadline.
    for (const candidate of contingencyCandidates) {
      if (isCircuitCoolingDown(tenantId, candidate.providerId, nowMs)) continue;
      const claimed = claimSpecificRow(tenantId, candidate.id, 'contingency', nowIso);
      if (!claimed) continue;
      return processAndSettleReconciled(tenantId, claimed, 'contingency');
    }

    return { processed: false };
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

    const event = projectFiscalDocumentAccepted({
      tenantId: row.tenantId,
      operationEventId: null,
      payload: {
        fiscalDocumentId: payload.fiscalDocumentId,
        cufe: issued.cufe,
        documentNumber: payload.adapterInput.resolution.documentNumber,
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
    const intentProcessed = await materializeNextFiscalEmissionIntent({ db, tenantId, log });
    const result = await tickOutbox<FiscalOutboxPayload, FiscalOutboxStatus>(db, tenantId, {
      kernel,
      workerId,
      loggerLabel: 'fiscal-outbox-worker',
      process: async ({ row }) => processFiscalRow(row),
      onSettled: (tx, outcome) => {
        try {
          tx.transaction(metadataTx => {
            if (outcome === 'completed')
              recordSuccess(metadataTx, { tenantId, outboxKind: 'fiscal' });
            else if (outcome === 'dead_letter')
              recordFailure(metadataTx, { tenantId, outboxKind: 'fiscal' });
          });
        } catch (err) {
          log.debug({ err, tenantId }, 'fiscal outbox metadata write failed (non-blocking)');
        }
      },
    });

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

  function start(): void {
    if (intervalHandle) return;
    activity.reopen();
    stopped = false;
    log.info({ workerId, intervalMs }, 'fiscal worker started');
    void activity.tryRun(async () => {
      await sweepStaleClaims();
      await periodicTick();
    });
    intervalHandle = setInterval(() => {
      void activity.tryRun(periodicTick);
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
