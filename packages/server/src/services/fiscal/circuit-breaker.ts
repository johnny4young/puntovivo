/**
 * Per-tenant circuit breaker for the fiscal provider: after an outage, the
 * following documents do not wait for their own network timeout.
 *
 * @module services/fiscal/circuit-breaker
 */

import type { DianContingencyCause } from './packs/co/settings.js';

export type FiscalCircuitState = 'closed' | 'open' | 'half_open';

export interface FiscalCircuitSnapshot {
  state: FiscalCircuitState;
  probeInFlight: boolean;
  outageStartedAt: string | null;
  outageEndedAt: string | null;
  nextProbeAtIso: string | null;
  lastFailureReason: string | null;
  failureCount: number;
}

export type FiscalCircuitCheckResult =
  | {
      allowRequest: true;
      state: 'closed' | 'half_open';
      isProbe: boolean;
      outageStartedAt: string | null;
    }
  | {
      allowRequest: false;
      state: 'open' | 'half_open';
      outageStartedAt: string;
      nextProbeAtIso: string;
      reason: string;
      /** Null when the failure never proved which side was down. */
      cause: DianContingencyCause | null;
    };

export interface FiscalCircuitFailureResult {
  transitionedToOpen: boolean;
  outageStartedAt: string;
  nextProbeAtIso: string;
  failureCount: number;
}

export interface FiscalCircuitSuccessResult {
  transitionedToClosed: boolean;
  outageStartedAt: string | null;
  outageEndedAt: string | null;
}

interface CircuitEntry {
  state: FiscalCircuitState;
  openedAtMs: number | null;
  outageStartedAt: string | null;
  outageEndedAt: string | null;
  lastFailureReason: string | null;
  cause: DianContingencyCause | null;
  failureCount: number;
  probeInFlight: boolean;
}

const DEFAULT_COOLDOWN_MS = 60_000;

export class FiscalCircuitBreaker {
  private readonly entries = new Map<string, CircuitEntry>();
  private readonly cooldownMs: number;
  private readonly now: () => number;

  constructor(opts?: { cooldownMs?: number | undefined; now?: (() => number) | undefined }) {
    this.cooldownMs = Math.max(100, opts?.cooldownMs ?? DEFAULT_COOLDOWN_MS);
    this.now = opts?.now ?? (() => Date.now());
  }

  private key(tenantId: string, providerId: string): string {
    return `${tenantId}::${providerId}`;
  }

  check(tenantId: string, providerId: string, nowMs = this.now()): FiscalCircuitCheckResult {
    const entry = this.entries.get(this.key(tenantId, providerId));
    if (!entry || entry.state === 'closed') {
      return {
        allowRequest: true,
        state: 'closed',
        isProbe: false,
        outageStartedAt: null,
      };
    }

    const openedAt = entry.openedAtMs ?? nowMs;
    const nextProbeMs = openedAt + this.cooldownMs;
    const nextProbeAtIso = new Date(nextProbeMs).toISOString();
    const outageStartedAt = entry.outageStartedAt ?? new Date(openedAt).toISOString();
    const reason = entry.lastFailureReason ?? 'PROVIDER_UNAVAILABLE';

    if (entry.state === 'open') {
      // A failure dated after now came from a clock that has since moved back: probe again.
      if (nowMs >= openedAt && nowMs < nextProbeMs) {
        return {
          allowRequest: false,
          state: 'open',
          outageStartedAt,
          nextProbeAtIso,
          reason,
          cause: entry.cause,
        };
      }
      entry.state = 'half_open';
      entry.probeInFlight = true;
      return {
        allowRequest: true,
        state: 'half_open',
        isProbe: true,
        outageStartedAt,
      };
    }

    // Half-open: allow only one concurrent probe so bursts do not stampede DIAN.
    if (entry.probeInFlight) {
      return {
        allowRequest: false,
        state: 'half_open',
        outageStartedAt,
        nextProbeAtIso: new Date(nowMs + Math.min(this.cooldownMs, 5_000)).toISOString(),
        reason,
        cause: entry.cause,
      };
    }

    entry.probeInFlight = true;
    return {
      allowRequest: true,
      state: 'half_open',
      isProbe: true,
      outageStartedAt,
    };
  }

  recordFailure(
    tenantId: string,
    providerId: string,
    reason: string,
    nowMs = this.now(),
    cause: DianContingencyCause | null = null,
    /** Start the signed documents remember, for an outage older than this process. */
    storedStartedAt: string | null = null
  ): FiscalCircuitFailureResult {
    const k = this.key(tenantId, providerId);
    const existing = this.entries.get(k);
    const nowIso = new Date(nowMs).toISOString();
    const nextProbeAtIso = new Date(nowMs + this.cooldownMs).toISOString();
    const earliest = (iso: string) =>
      storedStartedAt && Date.parse(storedStartedAt) < Date.parse(iso) ? storedStartedAt : iso;

    if (!existing || existing.state === 'closed') {
      const outageStartedAt = earliest(nowIso);
      const next: CircuitEntry = {
        state: 'open',
        openedAtMs: nowMs,
        outageStartedAt,
        outageEndedAt: null,
        lastFailureReason: reason,
        cause,
        failureCount: 1,
        probeInFlight: false,
      };
      this.entries.set(k, next);
      return {
        transitionedToOpen: true,
        outageStartedAt,
        nextProbeAtIso,
        failureCount: 1,
      };
    }

    existing.state = 'open';
    existing.openedAtMs = nowMs;
    const startedAt = existing.outageStartedAt;
    existing.outageStartedAt = earliest(startedAt && startedAt < nowIso ? startedAt : nowIso);
    existing.outageEndedAt = null;
    existing.lastFailureReason = reason;
    existing.cause = cause;
    existing.failureCount += 1;
    existing.probeInFlight = false;
    return {
      transitionedToOpen: false,
      outageStartedAt: existing.outageStartedAt,
      nextProbeAtIso,
      failureCount: existing.failureCount,
    };
  }

  recordSuccess(
    tenantId: string,
    providerId: string,
    nowMs = this.now()
  ): FiscalCircuitSuccessResult {
    const k = this.key(tenantId, providerId);
    const existing = this.entries.get(k);
    if (!existing || existing.state === 'closed') {
      return {
        transitionedToClosed: false,
        outageStartedAt: existing?.outageStartedAt ?? null,
        outageEndedAt: existing?.outageEndedAt ?? null,
      };
    }

    const endedAtIso = new Date(nowMs).toISOString();
    const startedAt = existing.outageStartedAt;
    existing.state = 'closed';
    existing.openedAtMs = null;
    existing.outageEndedAt = endedAtIso;
    existing.failureCount = 0;
    existing.probeInFlight = false;
    return {
      transitionedToClosed: true,
      outageStartedAt: startedAt,
      outageEndedAt: endedAtIso,
    };
  }

  releaseProbe(tenantId: string, providerId: string): void {
    const existing = this.entries.get(this.key(tenantId, providerId));
    if (existing) {
      existing.probeInFlight = false;
    }
  }

  /**
   * Allow an immediate probe for `tenantId` (e.g. operator-initiated manual retry)
   * without erasing `outageStartedAt` so a subsequent recovery still emits `outage_ended`.
   */
  allowProbeNow(tenantId: string): void {
    const prefix = `${tenantId}::`;
    for (const [key, entry] of this.entries.entries()) {
      if (key.startsWith(prefix) && entry.state === 'open') {
        entry.state = 'half_open';
        entry.probeInFlight = false;
      }
    }
  }

  getSnapshot(tenantId: string, providerId: string): FiscalCircuitSnapshot {
    const existing = this.entries.get(this.key(tenantId, providerId));
    if (!existing) {
      return {
        state: 'closed',
        probeInFlight: false,
        outageStartedAt: null,
        outageEndedAt: null,
        nextProbeAtIso: null,
        lastFailureReason: null,
        failureCount: 0,
      };
    }
    return {
      state: existing.state,
      probeInFlight: existing.probeInFlight,
      outageStartedAt: existing.outageStartedAt,
      outageEndedAt: existing.outageEndedAt,
      nextProbeAtIso:
        existing.openedAtMs !== null
          ? new Date(existing.openedAtMs + this.cooldownMs).toISOString()
          : null,
      lastFailureReason: existing.lastFailureReason,
      failureCount: existing.failureCount,
    };
  }

  reset(tenantId?: string): void {
    if (!tenantId) {
      this.entries.clear();
      return;
    }
    const prefix = `${tenantId}::`;
    for (const key of this.entries.keys()) {
      if (key.startsWith(prefix)) {
        this.entries.delete(key);
      }
    }
  }
}
