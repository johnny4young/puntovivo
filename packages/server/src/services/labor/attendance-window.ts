/** Shared interval-clipping math for attendance reports and operational labor costing. */

export interface AttendanceBreakInterval {
  startedAt: string;
  endedAt: string | null;
}

export interface ClippedIntervalDurations {
  effectiveStart: string;
  effectiveEnd: string;
  elapsedMs: number;
  breakMs: number;
  workedMs: number;
  elapsedSeconds: number;
  breakSeconds: number;
  workedSeconds: number;
}

export interface WindowedAttendanceMeasurement extends ClippedIntervalDurations {
  totalElapsedSeconds: number;
  totalBreakSeconds: number;
  totalWorkedSeconds: number;
  clipped: boolean;
}

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.min(maximum, Math.max(minimum, value));
}

/** Truncate an ISO timestamp down to whole seconds so report and costing math share identical boundaries. */
export function truncateToWholeSecond(iso: string): string {
  return new Date(Math.floor(Date.parse(iso) / 1_000) * 1_000).toISOString();
}

function mergeBreakIntervals(
  breaks: readonly AttendanceBreakInterval[],
  defaultEndMs: number,
  windowStartMs: number,
  windowEndMs: number
): Array<{ startMs: number; endMs: number }> {
  const clamped = breaks
    .map(item => ({
      startMs: clamp(Date.parse(item.startedAt), windowStartMs, windowEndMs),
      endMs: clamp(
        item.endedAt === null ? defaultEndMs : Date.parse(item.endedAt),
        windowStartMs,
        windowEndMs
      ),
    }))
    .filter(item => item.endMs > item.startMs)
    .sort((left, right) => left.startMs - right.startMs || left.endMs - right.endMs);

  const merged: Array<{ startMs: number; endMs: number }> = [];
  for (const item of clamped) {
    const previous = merged.at(-1);
    if (previous && item.startMs <= previous.endMs) {
      previous.endMs = Math.max(previous.endMs, item.endMs);
    } else {
      merged.push({ ...item });
    }
  }
  return merged;
}

/** Clip one attendance interval and its merged breaks to [windowStart, windowEnd]. */
export function clipIntervalToWindow(args: {
  startedAt: string;
  endedAt: string;
  breaks: readonly AttendanceBreakInterval[];
  windowStart: string;
  windowEnd: string;
}): ClippedIntervalDurations {
  const startMs = Date.parse(args.startedAt);
  const endMs = Date.parse(args.endedAt);
  const windowStartMs = Date.parse(args.windowStart);
  const windowEndMs = Date.parse(args.windowEnd);
  const clippedStartMs = Math.max(startMs, windowStartMs);
  const clippedEndMs = Math.min(endMs, windowEndMs);

  if (clippedEndMs <= clippedStartMs) {
    const effective = new Date(clippedStartMs).toISOString();
    return {
      effectiveStart: effective,
      effectiveEnd: effective,
      elapsedMs: 0,
      breakMs: 0,
      workedMs: 0,
      elapsedSeconds: 0,
      breakSeconds: 0,
      workedSeconds: 0,
    };
  }

  const mergedBreaks = mergeBreakIntervals(args.breaks, endMs, clippedStartMs, clippedEndMs);
  const elapsedMs = clippedEndMs - clippedStartMs;
  const breakMs = mergedBreaks.reduce((sum, item) => sum + (item.endMs - item.startMs), 0);
  const workedMs = Math.max(0, elapsedMs - breakMs);

  return {
    effectiveStart: new Date(clippedStartMs).toISOString(),
    effectiveEnd: new Date(clippedEndMs).toISOString(),
    elapsedMs,
    breakMs,
    workedMs,
    elapsedSeconds: Math.floor(elapsedMs / 1_000),
    breakSeconds: Math.floor(breakMs / 1_000),
    workedSeconds: Math.floor(workedMs / 1_000),
  };
}

/** Measure both period-clipped and full-shift durations for one attendance row. */
export function measureAttendanceForWindow(args: {
  clockedInAt: string;
  clockedOutAt: string | null;
  breaks: readonly AttendanceBreakInterval[];
  windowStart: string;
  windowEnd: string;
  observedAt: string;
}): WindowedAttendanceMeasurement {
  const observedEnd = args.clockedOutAt ?? args.observedAt;
  const period = clipIntervalToWindow({
    startedAt: args.clockedInAt,
    endedAt: observedEnd,
    breaks: args.breaks,
    windowStart: args.windowStart,
    windowEnd: args.windowEnd,
  });
  const total = clipIntervalToWindow({
    startedAt: args.clockedInAt,
    endedAt: observedEnd,
    breaks: args.breaks,
    windowStart: args.clockedInAt,
    windowEnd: observedEnd,
  });
  const clipped =
    Date.parse(args.clockedInAt) < Date.parse(args.windowStart) ||
    Date.parse(observedEnd) > Date.parse(args.windowEnd);

  return {
    ...period,
    totalElapsedSeconds: total.elapsedSeconds,
    totalBreakSeconds: total.breakSeconds,
    totalWorkedSeconds: total.workedSeconds,
    clipped,
  };
}
