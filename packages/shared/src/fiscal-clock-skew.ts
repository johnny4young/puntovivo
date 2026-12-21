export const DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS = 300;
export const MIN_CLOCK_SKEW_THRESHOLD_SECONDS = 30;
export const MAX_CLOCK_SKEW_THRESHOLD_SECONDS = 3600;
export const DEFAULT_CLOCK_SKEW_WARN_SECONDS = 60;
export const DEFAULT_CLOCK_SKEW_STALENESS_MS = 15 * 60_000;
export const CLOCK_SKEW_BACKWARD_GRACE_MS = 60_000;

export type ClockSkewState = 'ok' | 'warn' | 'blocked' | 'unknown';

export type ClockSkewBlockReason = 'skew_exceeded' | 'clock_jumped_backward';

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
  nowMs?: number | undefined;
}

/**
 * Classifies the last local-vs-DIAN clock measurement. An unmeasured till is
 * never blocked, and an old measurement keeps its severity: only a skew over
 * the threshold or a clock now earlier than the measurement blocks signing.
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
  const absSkewMs = Math.abs(input.lastClockSkewMs);

  // Earlier than both the local and the DIAN time of the measurement: a clock
  // corrected toward DIAN time is not a backward jump.
  const earliestMeasurementMs = Math.min(measuredAtMs, measuredAtMs - input.lastClockSkewMs);
  if (earliestMeasurementMs > nowMs + CLOCK_SKEW_BACKWARD_GRACE_MS) {
    return { state: 'blocked', stale: true, reason: 'clock_jumped_backward', absSkewMs };
  }

  const stale = nowMs - measuredAtMs > stalenessMs;
  if (absSkewMs > thresholdMs) {
    return { state: 'blocked', stale, reason: 'skew_exceeded', absSkewMs };
  }
  if (absSkewMs > warnMs) {
    return { state: 'warn', stale, absSkewMs };
  }
  return { state: 'ok', stale, absSkewMs };
}
