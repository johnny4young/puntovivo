import { and, eq, isNotNull, isNull, lte, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../db/index.js';
import {
  webhookDeliveries,
  webhookOutbox,
  webhookSubscriptions,
  type WebhookOutboxStatus,
} from '../../db/schema.js';
import { createOutboxKernel } from '../../lib/outbox/kernel.js';
import { recordFailure, recordSuccess } from '../../lib/outbox/metadata.js';
import { tickOutbox, type OutboxProcessorContext } from '../../lib/outbox/worker.js';
import type { NormalizedOutboxError, OutboxRetryPolicy } from '../../lib/outbox/types.js';
import { createModuleLogger } from '../../logging/logger.js';
import { WorkerActivityTracker } from '../../lib/worker-activity.js';
import {
  resolvePublicWebhookDestination,
  type WebhookAddressResolver,
} from './destination-policy.js';
import { postPinnedWebhook, type WebhookTransport } from './webhook-http.js';
import { openWebhookSecret, signWebhookPayload } from './secret-box.js';

const WEBHOOK_RETRY_POLICY: OutboxRetryPolicy = {
  maxAttempts: 6,
  nextDelayMs(attempts) {
    return [30_000, 2 * 60_000, 10 * 60_000, 60 * 60_000, 6 * 60 * 60_000][attempts] ?? null;
  },
};

/** A claim older than this belongs to a worker that died mid-delivery. */
const STALE_CLAIM_MS = 5 * 60_000;

const webhookKernel = createOutboxKernel<WebhookOutboxStatus, Record<string, unknown>>({
  table: webhookOutbox,
  kind: 'webhook',
  initialStatus: 'queued',
  processingStatus: 'submitting',
  succeededStatus: 'delivered',
  retryingStatus: 'retrying',
  deadLetterStatus: 'dead_letter',
  terminalStatuses: ['delivered', 'dead_letter'],
  retryPolicy: WEBHOOK_RETRY_POLICY,
});

export interface WebhookWorker {
  start(): void;
  stop(): Promise<void>;
  tickOnce(tenantId: string): Promise<Awaited<ReturnType<typeof tickOutbox>>>;
  tickAll(): Promise<void>;
}

export interface CreateWebhookWorkerOptions {
  db: DatabaseInstance;
  transport?: WebhookTransport;
  resolver?: WebhookAddressResolver;
  intervalMs?: number;
}

export function createWebhookWorker(options: CreateWebhookWorkerOptions): WebhookWorker {
  const { db, transport = postPinnedWebhook, resolver, intervalMs = 15_000 } = options;
  const workerId = `webhook:${process.pid}`;
  const log = createModuleLogger('services/events/webhook-worker');
  let timer: NodeJS.Timeout | null = null;
  let active: Promise<void> | null = null;
  let stopped = false;
  const activity = new WorkerActivityTracker();

  async function processRow(
    context: OutboxProcessorContext<Record<string, unknown>, WebhookOutboxStatus>,
    signal: AbortSignal
  ): Promise<{ ok: true } | { ok: false; error: NormalizedOutboxError }> {
    const { row, mutateIfOwned } = context;
    const event = await db
      .select()
      .from(webhookOutbox)
      .where(and(eq(webhookOutbox.id, row.id), eq(webhookOutbox.tenantId, row.tenantId)))
      .get();
    if (!event) {
      return failure('WEBHOOK_EVENT_MISSING', false);
    }
    const subscriptions = await db
      .select()
      .from(webhookSubscriptions)
      .where(
        and(
          eq(webhookSubscriptions.tenantId, event.tenantId),
          eq(webhookSubscriptions.enabled, true),
          isNull(webhookSubscriptions.revokedAt)
        )
      )
      .all();
    const targets = subscriptions.filter(subscription =>
      subscription.eventTypes.includes(event.eventType)
    );
    let recoverableFailure: string | null = null;
    let permanentFailure: string | null = null;
    for (const subscription of targets) {
      const prior = await db
        .select()
        .from(webhookDeliveries)
        .where(
          and(
            eq(webhookDeliveries.outboxId, event.id),
            eq(webhookDeliveries.subscriptionId, subscription.id),
            eq(webhookDeliveries.tenantId, event.tenantId)
          )
        )
        .get();
      if (prior?.status === 'delivered') continue;
      if (prior?.status === 'dead_letter') {
        permanentFailure ??= prior.lastErrorCode ?? 'WEBHOOK_DELIVERY_FAILED';
        continue;
      }

      const now = new Date().toISOString();
      try {
        const destination = await resolvePublicWebhookDestination(
          subscription.destinationUrl,
          resolver
        );
        if (!mutateIfOwned(() => undefined)) return failure('OUTBOX_CLAIM_LOST', true);
        if (!subscription.sealedSecret) throw new Error('WEBHOOK_SECRET_REVOKED');
        const secret = openWebhookSecret(subscription.sealedSecret);
        const body = JSON.stringify({
          id: event.id,
          type: event.eventType,
          version: event.eventVersion,
          occurredAt: event.createdAt,
          data: event.payload,
        });
        const signature = signWebhookPayload(secret, now, body);
        const response = await transport({
          url: destination.url,
          pinnedAddress: destination.addresses[0]!,
          timeoutMs: 10_000,
          headers: {
            'content-type': 'application/json',
            'user-agent': 'Puntovivo-Webhooks/1.0',
            'idempotency-key': `${event.id}:${subscription.id}`,
            'x-puntovivo-event-id': event.id,
            'x-puntovivo-event-type': event.eventType,
            'x-puntovivo-timestamp': now,
            'x-puntovivo-signature': signature,
          },
          body,
          signal,
        });
        const responseOk = response.status >= 200 && response.status < 300;
        if (!responseOk) {
          const recoverable =
            response.status === 408 || response.status === 429 || response.status >= 500;
          if (
            !mutateIfOwned(tx => {
              upsertDelivery(tx, event.tenantId, event.id, subscription.id, {
                status: recoverable ? 'retrying' : 'dead_letter',
                responseStatus: response.status,
                errorCode: `WEBHOOK_HTTP_${response.status}`,
                now,
              });
            })
          )
            return failure('OUTBOX_CLAIM_LOST', true);
          if (recoverable) recoverableFailure ??= `WEBHOOK_HTTP_${response.status}`;
          else permanentFailure ??= `WEBHOOK_HTTP_${response.status}`;
          continue;
        }
        if (
          !mutateIfOwned(tx => {
            upsertDelivery(tx, event.tenantId, event.id, subscription.id, {
              status: 'delivered',
              responseStatus: response.status,
              errorCode: null,
              now,
            });
          })
        )
          return failure('OUTBOX_CLAIM_LOST', true);
      } catch (error) {
        const code = error instanceof Error ? error.message : 'WEBHOOK_DELIVERY_FAILED';
        const permanent =
          code.includes('PRIVATE') ||
          code.includes('HTTPS_REQUIRED') ||
          code.includes('INVALID') ||
          code.includes('REVOKED');
        if (
          !mutateIfOwned(tx => {
            upsertDelivery(tx, event.tenantId, event.id, subscription.id, {
              status: permanent ? 'dead_letter' : 'retrying',
              responseStatus: null,
              errorCode: normalizeErrorCode(code),
              now,
            });
          })
        )
          return failure('OUTBOX_CLAIM_LOST', true);
        if (permanent) permanentFailure ??= normalizeErrorCode(code);
        else recoverableFailure ??= normalizeErrorCode(code);
      }
    }
    // Always attempt every destination. A failing subscriber must not prevent
    // independent subscribers from receiving the same immutable event.
    if (recoverableFailure) return failure(recoverableFailure, true);
    if (permanentFailure) return failure(permanentFailure, false);
    return { ok: true };
  }

  async function tickOnceRaw(tenantId: string, signal: AbortSignal) {
    if (stopped) return { processed: false as const, reason: 'idle' as const };
    const result = await tickOutbox(db, tenantId, {
      kernel: webhookKernel,
      workerId,
      loggerLabel: 'webhook-worker',
      process: context => processRow(context, signal),
      onSettled: (tx, outcome) => {
        try {
          tx.transaction(metadataTx => {
            if (outcome === 'completed')
              recordSuccess(metadataTx, { tenantId, outboxKind: 'webhook' });
            if (outcome === 'dead_letter')
              recordFailure(metadataTx, { tenantId, outboxKind: 'webhook' });
          });
        } catch (err) {
          log.debug({ err, tenantId }, 'webhook outbox metadata write failed (non-blocking)');
        }
      },
    });
    return result;
  }

  function tickOnce(tenantId: string): ReturnType<WebhookWorker['tickOnce']> {
    return (
      activity.tryRun(signal => tickOnceRaw(tenantId, signal)) ??
      Promise.resolve({ processed: false as const, reason: 'idle' as const })
    );
  }

  /**
   * Requeue rows left `submitting` by a process that died mid-delivery. The
   * kernel only claims unclaimed rows and manual retry only accepts dead
   * letters, so without this sweep such an event would never be delivered.
   */
  async function sweepStaleClaims(): Promise<void> {
    const cutoff = new Date(Date.now() - STALE_CLAIM_MS).toISOString();
    try {
      await db
        .update(webhookOutbox)
        .set({
          claimToken: null,
          lockedAt: null,
          status: sql`CASE WHEN ${webhookOutbox.status} = 'submitting' THEN 'queued' ELSE ${webhookOutbox.status} END`,
          updatedAt: new Date().toISOString(),
        })
        .where(and(isNotNull(webhookOutbox.lockedAt), lte(webhookOutbox.lockedAt, cutoff)));
    } catch (error) {
      log.warn({ error: normalizeErrorCode(String(error)) }, 'webhook stale-claim sweep failed');
    }
  }

  async function tickAll(): Promise<void> {
    if (active) return active;
    const run = activity.tryRun(async signal => {
      if (stopped) return;
      // The sweep and the tenant list miss a lone claim dated in the future.
      webhookKernel.realignAfterClockStep(db);
      await sweepStaleClaims();
      const rows = await db
        .selectDistinct({ tenantId: webhookOutbox.tenantId })
        .from(webhookOutbox)
        .where(or(eq(webhookOutbox.status, 'queued'), eq(webhookOutbox.status, 'retrying')))
        .all();
      for (const row of rows) {
        if (stopped) return;
        await tickOnceRaw(row.tenantId, signal);
      }
    });
    if (!run) return;
    active = run;
    void run.then(
      () => {
        active = null;
      },
      () => {
        active = null;
      }
    );
    return active;
  }

  return {
    start() {
      if (timer) return;
      activity.reopen();
      stopped = false;
      void tickAll().catch(error =>
        log.warn({ error: normalizeErrorCode(String(error)) }, 'webhook tick failed')
      );
      timer = setInterval(() => {
        void tickAll().catch(error =>
          log.warn({ error: normalizeErrorCode(String(error)) }, 'webhook tick failed')
        );
      }, intervalMs);
      timer.unref?.();
    },
    async stop() {
      stopped = true;
      if (timer) clearInterval(timer);
      timer = null;
      await activity.stop();
    },
    tickOnce,
    tickAll,
  };
}

function failure(
  errorCode: string,
  recoverable: boolean
): { ok: false; error: NormalizedOutboxError } {
  return {
    ok: false,
    error: { errorCode, providerMessage: errorCode, recoverable, details: null },
  };
}

function normalizeErrorCode(value: string): string {
  const known = value.match(/WEBHOOK_[A-Z0-9_]+/)?.[0];
  return known ?? 'WEBHOOK_DELIVERY_FAILED';
}

function upsertDelivery(
  db: DatabaseInstance,
  tenantId: string,
  outboxId: string,
  subscriptionId: string,
  result: {
    status: 'delivered' | 'retrying' | 'dead_letter';
    responseStatus: number | null;
    errorCode: string | null;
    now: string;
  }
): void {
  db.insert(webhookDeliveries)
    .values({
      id: nanoid(),
      tenantId,
      outboxId,
      subscriptionId,
      status: result.status,
      attempts: 1,
      responseStatus: result.responseStatus,
      lastErrorCode: result.errorCode,
      lastAttemptAt: result.now,
      deliveredAt: result.status === 'delivered' ? result.now : null,
      createdAt: result.now,
      updatedAt: result.now,
    })
    .onConflictDoUpdate({
      target: [webhookDeliveries.outboxId, webhookDeliveries.subscriptionId],
      set: {
        status: result.status,
        attempts: sql`${webhookDeliveries.attempts} + 1`,
        responseStatus: result.responseStatus,
        lastErrorCode: result.errorCode,
        lastAttemptAt: result.now,
        deliveredAt: result.status === 'delivered' ? result.now : null,
        updatedAt: result.now,
      },
    })
    .run();
}
