/**
 * Day boundaries for DIAN numbering validity windows.
 *
 * @module services/fiscal/numbering/day-boundary
 */

/** Colombia has a fixed offset (no DST); date-only inputs are read as local days. */
const COLOMBIA_OFFSET = '-05:00';
const DATE_ONLY = /^(\d{4})-(\d{2})-(\d{2})$/u;

function isValidCalendarDate(value: string): boolean {
  const match = DATE_ONLY.exec(value);
  if (!match) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const utc = new Date(Date.UTC(year, month - 1, day));
  return (
    utc.getUTCFullYear() === year && utc.getUTCMonth() === month - 1 && utc.getUTCDate() === day
  );
}

/**
 * A date-only value becomes the first (or last) millisecond of that day in
 * Colombia; a full timestamp passes through. Returns null when unparseable.
 */
export function toColombianDayBoundary(value: string, edge: 'start' | 'end'): string | null {
  const ms = validityBoundaryMs(value, edge);
  return Number.isFinite(ms) ? new Date(ms).toISOString() : null;
}

/**
 * Epoch milliseconds of a validity bound, NaN when unparseable. The numbering
 * form sends date-only values; read as UTC midnight they would close the range
 * five hours before its last legal day even starts.
 */
export function validityBoundaryMs(value: string, edge: 'start' | 'end'): number {
  const trimmed = value.trim();
  if (DATE_ONLY.test(trimmed)) {
    if (!isValidCalendarDate(trimmed)) return Number.NaN;
    return Date.parse(
      `${trimmed}T${edge === 'start' ? '00:00:00.000' : '23:59:59.999'}${COLOMBIA_OFFSET}`
    );
  }
  return Date.parse(trimmed);
}

const COLOMBIA_OFFSET_MS = -5 * 60 * 60 * 1000;

/**
 * The Colombian calendar day (`YYYY-MM-DD`) a validity bound falls on, null
 * when unparseable. Use it wherever a bound is compared or shown as a date:
 * the stored instant of a last legal day is already the next day in UTC.
 */
export function colombianDay(value: string): string | null {
  const trimmed = value.trim();
  if (DATE_ONLY.test(trimmed)) return isValidCalendarDate(trimmed) ? trimmed : null;
  const ms = Date.parse(trimmed);
  return Number.isFinite(ms) ? new Date(ms + COLOMBIA_OFFSET_MS).toISOString().slice(0, 10) : null;
}
