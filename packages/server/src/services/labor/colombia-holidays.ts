import { addCalendarDays } from './timezone.js';

/** Month and day of the holidays that never move. */
const FIXED = ['01-01', '05-01', '07-20', '08-07', '12-08', '12-25'] as const;
/** Holidays that Ley 51 of 1983 moves to the following Monday. */
const MOVED_TO_MONDAY = ['01-06', '03-19', '06-29', '08-15', '10-12', '11-01', '11-11'] as const;
/** Ley 2578 of 2026 adds this one, under the same Monday rule. */
const CHIQUINQUIRA = { monthDay: '07-09', firstYear: 2026 } as const;
/**
 * Days from Easter Sunday: Maundy Thursday and Good Friday, then the Mondays that observe
 * Ascension, Corpus Christi and the Sacred Heart.
 */
const EASTER_OFFSETS = [-3, -2, 43, 64, 71] as const;

/** Easter Sunday in the Gregorian calendar (Meeus/Jones/Butcher). */
function easterSunday(year: number): string {
  const a = year % 19;
  const b = Math.floor(year / 100);
  const c = year % 100;
  const d = Math.floor(b / 4);
  const g = Math.floor((8 * b + 13) / 25);
  const h = (19 * a + b - d - g + 15) % 30;
  const l = (32 + 2 * (b % 4) + 2 * Math.floor(c / 4) - h - (c % 4)) % 7;
  const m = Math.floor((a + 11 * h + 22 * l) / 451);
  const n = h + l - 7 * m + 114;
  const month = String(Math.floor(n / 31)).padStart(2, '0');
  const day = String((n % 31) + 1).padStart(2, '0');
  return `${year}-${month}-${day}`;
}

function followingMonday(date: string): string {
  const weekday = new Date(`${date}T00:00:00.000Z`).getUTCDay();
  return addCalendarDays(date, (8 - weekday) % 7);
}

function holidaysOf(year: number): ReadonlySet<string> {
  const easter = easterSunday(year);
  const moved: string[] = [...MOVED_TO_MONDAY];
  if (year >= CHIQUINQUIRA.firstYear) moved.push(CHIQUINQUIRA.monthDay);
  return new Set([
    ...FIXED.map(monthDay => `${year}-${monthDay}`),
    ...moved.map(monthDay => followingMonday(`${year}-${monthDay}`)),
    ...EASTER_OFFSETS.map(days => addCalendarDays(easter, days)),
  ]);
}

const byYear = new Map<number, ReadonlySet<string>>();

/**
 * Whether a Colombian local date (`YYYY-MM-DD`) is a national paid holiday.
 * Rules, not a yearly table: a law that changes the calendar needs a change here.
 */
export function isColombiaHoliday(localDate: string): boolean {
  const year = Number(localDate.slice(0, 4));
  let holidays = byYear.get(year);
  if (!holidays) {
    holidays = holidaysOf(year);
    byYear.set(year, holidays);
  }
  return holidays.has(localDate);
}
