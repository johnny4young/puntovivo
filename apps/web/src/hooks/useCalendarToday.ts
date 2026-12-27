import { calendarDayAt } from '@/lib/utils';
import { useLiveNow } from './useLiveNow';

/** Pure calendar day (YYYY-MM-DD) for the active timezone, advancing on live clock ticks. */
export function useCalendarToday(timeZone: string): string {
  const { now } = useLiveNow();
  return calendarDayAt(new Date(now), timeZone);
}
