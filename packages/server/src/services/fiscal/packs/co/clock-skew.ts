import { eq } from 'drizzle-orm';
import {
  evaluateFiscalClockSkew,
  type ClockSkewEvaluation,
} from '@puntovivo/shared/fiscal-clock-skew';
import type { DatabaseInstance } from '../../../../db/index.js';
import { tenants } from '../../../../db/schema.js';
import {
  mergeCoFiscalSettingsIntoTenantSettings,
  readCoFiscalSettings,
  type CoFiscalSettings,
} from './settings.js';

export {
  DEFAULT_CLOCK_SKEW_WARN_SECONDS,
  evaluateFiscalClockSkew,
  type ClockSkewEvaluation,
} from '@puntovivo/shared/fiscal-clock-skew';

export const CLOCK_SKEW_MIN_PERSIST_DELTA_MS = 5_000;

export interface DianClockSkewSample {
  serverDateIso: string;
  /** Signed local minus server time in milliseconds (`localMidpointMs - serverDateMs`). */
  clockSkewMs: number;
  measuredAtIso: string;
}

type CoClockSkewSettings = Pick<
  CoFiscalSettings,
  'lastClockSkewMs' | 'lastClockSkewMeasuredAt' | 'clockSkewThresholdSeconds'
>;

/** Evaluates the stored Colombian clock measurement against its configured threshold. */
export function evaluateCoClockSkew(co: CoClockSkewSettings, nowMs?: number): ClockSkewEvaluation {
  return evaluateFiscalClockSkew({
    lastClockSkewMs: co.lastClockSkewMs,
    lastClockSkewMeasuredAt: co.lastClockSkewMeasuredAt,
    thresholdSeconds: co.clockSkewThresholdSeconds,
    nowMs,
  });
}

/** Error details shared by every gate that refuses to sign on clock skew. */
export function clockSkewBlockDetails(co: CoClockSkewSettings, evaluation: ClockSkewEvaluation) {
  return {
    clockSkewMs: co.lastClockSkewMs,
    thresholdSeconds: co.clockSkewThresholdSeconds,
    measuredAt: co.lastClockSkewMeasuredAt,
    reason: evaluation.reason,
  };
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
        const prevEval = evaluateCoClockSkew(current, nowMs);
        const nextEval = evaluateCoClockSkew(
          {
            ...current,
            lastClockSkewMs: sample.clockSkewMs,
            lastClockSkewMeasuredAt: sample.measuredAtIso,
          },
          nowMs
        );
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
