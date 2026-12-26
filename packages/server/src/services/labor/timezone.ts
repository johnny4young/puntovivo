/**
 * deterministic conversion between tenant wall time and UTC.
 *
 * Schedules are entered in the tenant's IANA timezone, not the browser or
 * server machine timezone. Intl is used instead of process-local Date parsing
 * so a manager travelling in another country still creates the intended
 * store shift. Non-existent DST wall times fail closed; repeated wall times
 * choose the earliest matching instant deterministically.
 */

const DATE_PATTERN = /^(\d{4})-(\d{2})-(\d{2})$/;
const TIME_PATTERN = /^([01]\d|2[0-3]):([0-5]\d)$/;

/** Parsed ISO calendar minute, independent of the host time zone. */
interface WallTimeParts {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
}

function parseWallTime(date: string, time: string): WallTimeParts {
  const dateMatch = DATE_PATTERN.exec(date);
  const timeMatch = TIME_PATTERN.exec(time);
  if (!dateMatch || !timeMatch) throw new Error('Invalid schedule wall time');

  const parts = {
    year: Number(dateMatch[1]),
    month: Number(dateMatch[2]),
    day: Number(dateMatch[3]),
    hour: Number(timeMatch[1]),
    minute: Number(timeMatch[2]),
  };
  const probe = new Date(
    Date.UTC(parts.year, parts.month - 1, parts.day, parts.hour, parts.minute)
  );
  if (
    probe.getUTCFullYear() !== parts.year ||
    probe.getUTCMonth() !== parts.month - 1 ||
    probe.getUTCDate() !== parts.day
  ) {
    throw new Error('Invalid schedule calendar date');
  }
  return parts;
}

function createWallTimeFormatter(timeZone: string): Intl.DateTimeFormat {
  return new Intl.DateTimeFormat('en-CA-u-ca-iso8601', {
    timeZone,
    calendar: 'iso8601',
    numberingSystem: 'latn',
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  });
}

function partsAt(instantMs: number, formatter: Intl.DateTimeFormat): WallTimeParts {
  const formatted = formatter.formatToParts(new Date(instantMs));
  const value = (type: Intl.DateTimeFormatPartTypes) => {
    const raw = formatted.find(part => part.type === type)?.value;
    if (!raw) throw new Error(`Unable to resolve ${type} in schedule timezone`);
    return Number(raw);
  };
  return {
    year: value('year'),
    month: value('month'),
    day: value('day'),
    hour: value('hour'),
    minute: value('minute'),
  };
}

function wallEpoch(parts: WallTimeParts): number {
  return Date.UTC(parts.year, parts.month - 1, parts.day, parts.hour, parts.minute);
}

function sameWallTime(left: WallTimeParts, right: WallTimeParts): boolean {
  return (
    left.year === right.year &&
    left.month === right.month &&
    left.day === right.day &&
    left.hour === right.hour &&
    left.minute === right.minute
  );
}

/** Reusable converter for one frozen zone. It retains a formatter, never inputs or results. */
export type ScheduleWallTimeResolver = (date: string, time: string) => string;

function resolveWallTimeCandidates(
  date: string,
  time: string,
  timeZone: string,
  formatter: Intl.DateTimeFormat
): number[] {
  const desired = parseWallTime(date, time);
  const desiredEpoch = wallEpoch(desired);

  // Iterate the observed zone offset to a fixed point. Two passes are enough
  // for ordinary offsets; four keep transitions and historical offsets safe.
  let candidate = desiredEpoch;
  for (let attempt = 0; attempt < 4; attempt += 1) {
    const observed = partsAt(candidate, formatter);
    const delta = desiredEpoch - wallEpoch(observed);
    if (delta === 0) break;
    candidate += delta;
  }

  // Around a fall-back transition the same wall minute has two valid UTC
  // instants. Search a bounded window and return every match in UTC order.
  const matches: number[] = [];
  for (let offsetMinutes = -180; offsetMinutes <= 180; offsetMinutes += 15) {
    const possible = candidate + offsetMinutes * 60_000;
    if (sameWallTime(partsAt(possible, formatter), desired)) matches.push(possible);
  }
  if (matches.length === 0) {
    throw new Error(`The local time ${date} ${time} does not exist in ${timeZone}`);
  }
  return matches.sort((left, right) => left - right);
}

/**
 * Reuse ICU formatting state within a bounded operation. This is deliberately a
 * factory, not a process-wide timezone/result cache: recurrence can release all
 * formatting state when the request ends. Manual and batch shifts use identical
 * gap rejection and earliest-repeated-minute semantics.
 */
export function createScheduleWallTimeResolver(timeZone: string): ScheduleWallTimeResolver {
  const formatter = createWallTimeFormatter(timeZone);
  return (date, time) => {
    const matches = resolveWallTimeCandidates(date, time, timeZone, formatter);
    return new Date(matches[0]!).toISOString();
  };
}

/** Return every UTC instant (ms, ascending) matching a tenant-local wall minute. */
export function zonedWallTimeCandidatesMs(date: string, time: string, timeZone: string): number[] {
  return resolveWallTimeCandidates(date, time, timeZone, createWallTimeFormatter(timeZone));
}

/** Convert one tenant-local minute to a canonical UTC ISO timestamp. */
export function zonedWallTimeToIso(date: string, time: string, timeZone: string): string {
  return createScheduleWallTimeResolver(timeZone)(date, time);
}

/** Return YYYY-MM-DD for an instant in a frozen schedule timezone. */
export function calendarDateInTimeZone(iso: string, timeZone: string): string {
  const instant = Date.parse(iso);
  if (!Number.isFinite(instant)) throw new Error('Invalid schedule instant');
  const parts = partsAt(instant, createWallTimeFormatter(timeZone));
  return `${String(parts.year).padStart(4, '0')}-${String(parts.month).padStart(2, '0')}-${String(
    parts.day
  ).padStart(2, '0')}`;
}

/** Calendar-day arithmetic that never inherits the host machine timezone. */
export function addCalendarDays(date: string, days: number): string {
  const parts = parseWallTime(date, '00:00');
  const value = new Date(Date.UTC(parts.year, parts.month - 1, parts.day + days));
  return `${String(value.getUTCFullYear()).padStart(4, '0')}-${String(
    value.getUTCMonth() + 1
  ).padStart(2, '0')}-${String(value.getUTCDate()).padStart(2, '0')}`;
}
