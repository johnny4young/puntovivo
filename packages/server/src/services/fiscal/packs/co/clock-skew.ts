import { eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../../../db/index.js';
import { tenants } from '../../../../db/schema.js';
import { mergeCoFiscalSettingsIntoTenantSettings, readCoFiscalSettings } from './settings.js';

export const DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS = 300;
export const DEFAULT_CLOCK_SKEW_WARN_SECONDS = 60;
export const DEFAULT_CLOCK_SKEW_STALENESS_MS = 15 * 60_000;
export const DEFAULT_CLOCK_SKEW_MAX_FORWARD_JUMP_MS = 7 * 24 * 60 * 60_000;
export const CLOCK_SKEW_BACKWARD_GRACE_MS = 60_000;
export const CLOCK_SKEW_MIN_PERSIST_DELTA_MS = 5_000;

export interface DianClockSkewSample {
  serverDateIso: string;
  /** Signed local minus server time in milliseconds (`localMidpointMs - serverDateMs`). */
  clockSkewMs: number;
  measuredAtIso: string;
}

export type ClockSkewState = 'ok' | 'warn' | 'blocked' | 'unknown';

export type ClockSkewBlockReason =
  'skew_exceeded' | 'clock_jumped_backward' | 'clock_jumped_forward';

export interface ClockSkewEvaluation {
  state: ClockSkewState;
  stale: boolean;
  reason?: ClockSkewBlockReason | undefined;
  absSkewMs?: number | undefined;
}

export interface EvaluateFiscalClockSkewInput {
  lastClockSkewMs: number | null;
  lastClockSkewMeasuredAt: string | null;
  thresholdSeconds?: number | undefined;
  warnSeconds?: number | undefined;
  stalenessMs?: number | undefined;
  maxForwardJumpMs?: number | undefined;
  nowMs?: number | undefined;
}

/**
 * Pure local-vs-DIAN clock-skew evaluator: keeps purely offline unmeasured tills unblocked,
 * blocks on skew or backward/forward clock jumps, and preserves severity across staleness.
 */
export function evaluateFiscalClockSkew(input: EvaluateFiscalClockSkewInput): ClockSkewEvaluation {
  if (input.lastClockSkewMs === null || !input.lastClockSkewMeasuredAt) {
    return { state: 'unknown', stale: false };
  }
  const measuredAtMs = Date.parse(input.lastClockSkewMeasuredAt);
  if (!Number.isFinite(measuredAtMs) || !Number.isFinite(input.lastClockSkewMs)) {
    return { state: 'unknown', stale: false };
  }

  const nowMs = input.nowMs ?? Date.now();
  const thresholdMs = (input.thresholdSeconds ?? DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS) * 1_000;
  const warnMs = Math.min(
    (input.warnSeconds ?? DEFAULT_CLOCK_SKEW_WARN_SECONDS) * 1_000,
    thresholdMs
  );
  const stalenessMs = input.stalenessMs ?? DEFAULT_CLOCK_SKEW_STALENESS_MS;
  const maxForwardJumpMs = input.maxForwardJumpMs ?? DEFAULT_CLOCK_SKEW_MAX_FORWARD_JUMP_MS;
  const absSkewMs = Math.abs(input.lastClockSkewMs);

  if (measuredAtMs > nowMs + CLOCK_SKEW_BACKWARD_GRACE_MS) {
    return { state: 'blocked', stale: true, reason: 'clock_jumped_backward', absSkewMs };
  }
  const elapsedMs = nowMs - measuredAtMs;
  if (elapsedMs > maxForwardJumpMs) {
    return { state: 'blocked', stale: true, reason: 'clock_jumped_forward', absSkewMs };
  }

  const stale = elapsedMs > stalenessMs;
  if (absSkewMs > thresholdMs) {
    return { state: 'blocked', stale, reason: 'skew_exceeded', absSkewMs };
  }
  if (absSkewMs > warnMs) {
    return { state: 'warn', stale, absSkewMs };
  }
  return { state: 'ok', stale, absSkewMs };
}

/**
 * Persists a server-measured clock skew sample into `tenants.settings.fiscal.co`
 * inside an immediate transaction, re-reading the latest settings row so
 * concurrent admin edits are never clobbered. Skips no-op writes unless forced.
 */
export function recordCoClockSkewMeasurement(
  db: DatabaseInstance,
  tenantId: string,
  sample: DianClockSkewSample,
  opts?: { force?: boolean | undefined; nowMs?: number | undefined }
): boolean {
  return db.transaction(
    tx => {
      const tenant = tx
        .select({ settings: tenants.settings })
        .from(tenants)
        .where(eq(tenants.id, tenantId))
        .get();
      if (!tenant) return false;
      const settings = (tenant.settings ?? {}) as Record<string, unknown>;
      const current = readCoFiscalSettings(settings);
      const nowMs = opts?.nowMs ?? Date.parse(sample.measuredAtIso);

      if (!opts?.force && current.lastClockSkewMs !== null && current.lastClockSkewMeasuredAt) {
        const prevEval = evaluateFiscalClockSkew({
          lastClockSkewMs: current.lastClockSkewMs,
          lastClockSkewMeasuredAt: current.lastClockSkewMeasuredAt,
          thresholdSeconds: current.clockSkewThresholdSeconds,
          nowMs,
        });
        const nextEval = evaluateFiscalClockSkew({
          lastClockSkewMs: sample.clockSkewMs,
          lastClockSkewMeasuredAt: sample.measuredAtIso,
          thresholdSeconds: current.clockSkewThresholdSeconds,
          nowMs,
        });
        const deltaMs = Math.abs(sample.clockSkewMs - current.lastClockSkewMs);
        if (
          prevEval.state === nextEval.state &&
          !prevEval.stale &&
          deltaMs < CLOCK_SKEW_MIN_PERSIST_DELTA_MS
        ) {
          return false;
        }
      }

      const nextSettings = mergeCoFiscalSettingsIntoTenantSettings(settings, {
        lastClockSkewMs: sample.clockSkewMs,
        lastClockSkewMeasuredAt: sample.measuredAtIso,
      });
      tx.update(tenants)
        .set({ settings: nextSettings, updatedAt: sample.measuredAtIso })
        .where(eq(tenants.id, tenantId))
        .run();
      return true;
    },
    { behavior: 'immediate' }
  );
}
