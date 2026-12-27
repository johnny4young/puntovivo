import { useCallback, useSyncExternalStore } from 'react';
import { calendarDayAt } from '@/lib/utils';

const VISIBLE_CLOCK_REFRESH_MS = 60_000;

const clockListeners = new Set<() => void>();
let snapshotNow: Date | null = null;
let stopClock: (() => void) | null = null;

function notifyClockListeners() {
  if (document.hidden) return;
  snapshotNow = new Date();
  for (const listener of clockListeners) {
    listener();
  }
}

function subscribeVisibleClock(onStoreChange: () => void): () => void {
  if (clockListeners.size === 0) {
    snapshotNow ??= new Date();
    const interval = window.setInterval(notifyClockListeners, VISIBLE_CLOCK_REFRESH_MS);
    window.addEventListener('focus', notifyClockListeners);
    document.addEventListener('visibilitychange', notifyClockListeners);
    stopClock = () => {
      window.clearInterval(interval);
      window.removeEventListener('focus', notifyClockListeners);
      document.removeEventListener('visibilitychange', notifyClockListeners);
      stopClock = null;
      snapshotNow = null;
    };
  }
  clockListeners.add(onStoreChange);
  return () => {
    clockListeners.delete(onStoreChange);
    if (clockListeners.size === 0) {
      stopClock?.();
    }
  };
}

function getClockSnapshot(): Date {
  snapshotNow ??= new Date();
  return snapshotNow;
}

/** Pure calendar day (YYYY-MM-DD) for the active timezone, re-rendering only on day or zone change. */
export function useCalendarToday(timeZone: string): string {
  const getSnapshot = useCallback(() => calendarDayAt(getClockSnapshot(), timeZone), [timeZone]);
  return useSyncExternalStore(subscribeVisibleClock, getSnapshot, getSnapshot);
}
