import { useCallback, useSyncExternalStore } from 'react';
import { calendarDayAt } from '@/lib/utils';

const VISIBLE_CLOCK_REFRESH_MS = 60_000;

function subscribeVisibleClock(onStoreChange: () => void): () => void {
  const refreshIfVisible = () => {
    if (!document.hidden) onStoreChange();
  };
  const interval = window.setInterval(refreshIfVisible, VISIBLE_CLOCK_REFRESH_MS);
  window.addEventListener('focus', refreshIfVisible);
  document.addEventListener('visibilitychange', refreshIfVisible);
  return () => {
    window.clearInterval(interval);
    window.removeEventListener('focus', refreshIfVisible);
    document.removeEventListener('visibilitychange', refreshIfVisible);
  };
}

/** Pure calendar day (YYYY-MM-DD) for the active timezone, re-rendering only on day or zone change. */
export function useCalendarToday(timeZone: string): string {
  const getSnapshot = useCallback(() => calendarDayAt(new Date(), timeZone), [timeZone]);
  return useSyncExternalStore(subscribeVisibleClock, getSnapshot, getSnapshot);
}
