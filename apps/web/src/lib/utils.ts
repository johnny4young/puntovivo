import { clsx, type ClassValue } from 'clsx';
import { extendTailwindMerge } from 'tailwind-merge';
import i18next from '@/i18n';
import { dateTimeFormatter } from './dateTimeFormatter';

// Configure tailwind-merge for custom color palettes
// In tailwind-merge v3, custom theme values are added per-scale
const twMerge = extendTailwindMerge({
  extend: {
    theme: {
      // Custom color scales for bg-*, text-*, border-*, etc.
      color: [
        'primary',
        'primary-50',
        'primary-100',
        'primary-200',
        'primary-300',
        'primary-400',
        'primary-500',
        'primary-600',
        'primary-700',
        'primary-800',
        'primary-900',
        'primary-950',
        'secondary',
        'secondary-50',
        'secondary-100',
        'secondary-200',
        'secondary-300',
        'secondary-400',
        'secondary-500',
        'secondary-600',
        'secondary-700',
        'secondary-800',
        'secondary-900',
        'secondary-950',
        'success-50',
        'success-500',
        'success-700',
        'warning-50',
        'warning-500',
        'warning-700',
        'danger-50',
        'danger-500',
        'danger-600',
        'danger-700',
        'surface',
        'surface-2',
        'surface-3',
        'line',
        'line-strong',
        'ink',
        'ink-soft',
        'border',
        'input',
        'ring',
        'background',
        'foreground',
        'card',
        'card-foreground',
        'popover',
        'popover-foreground',
        'muted',
        'muted-foreground',
        'accent',
        'accent-foreground',
        'destructive',
        'destructive-foreground',
      ],
    },
  },
});

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

function getActiveLocale(): string {
  if (typeof i18next.resolvedLanguage === 'string' && i18next.resolvedLanguage.length > 0) {
    return i18next.resolvedLanguage;
  }

  if (typeof navigator !== 'undefined') {
    return navigator.languages?.[0] ?? navigator.language ?? 'en-US';
  }

  return 'en-US';
}

// module-level locale singleton. `LocaleProvider` calls
// `setActiveTenantLocale` when the tenant's resolved locale mutates,
// and the formatters below read from this cell when the caller did
// not pass explicit args. Avoids touching the ~140 existing call
// sites of `formatCurrency(amount)` — they keep the same shape, the
// default currency just stops being hardcoded `USD`.
interface ActiveTenantLocaleSnapshot {
  locale: string;
  currency: string;
  displayDecimals: number;
  timezone: string;
  dateFormatShort: string;
}

let activeTenantLocale: ActiveTenantLocaleSnapshot | null = null;

/**
 * Update the process-wide default locale used by `formatCurrency`,
 * `formatDate`, and `formatDateTime` when called without arguments.
 * Invoked by `LocaleProvider` on mount and on tenant switch. Pass
 * `null` to revert to the hardcoded USA fallback (e.g. during logout).
 */
export function setActiveTenantLocale(snapshot: ActiveTenantLocaleSnapshot | null): void {
  activeTenantLocale = snapshot;
}

/** Read-only accessor used by `useResolvedLocale` for SSR-safe access. */
export function getActiveTenantLocale(): ActiveTenantLocaleSnapshot | null {
  return activeTenantLocale;
}

// `Intl.NumberFormat` construction is expensive (~0.1-1ms each); the touch
// POS renders one price per product tile per cart tick, so an uncached
// formatter dominates the grid's re-render cost. Formatters are immutable,
// so cache per (locale, currency, decimals). Bounded: tenants use a handful
// of combinations, but cap defensively against pathological inputs.
const currencyFormatterCache = new Map<string, Intl.NumberFormat>();
const CURRENCY_FORMATTER_CACHE_CAP = 32;

function cachedCurrencyFormatter(
  cacheKey: string,
  locale: string,
  options: Intl.NumberFormatOptions
): Intl.NumberFormat {
  let formatter = currencyFormatterCache.get(cacheKey);
  if (!formatter) {
    if (currencyFormatterCache.size >= CURRENCY_FORMATTER_CACHE_CAP) {
      currencyFormatterCache.clear();
    }
    formatter = new Intl.NumberFormat(locale, options);
    currencyFormatterCache.set(cacheKey, formatter);
  }
  return formatter;
}

/** Evidence surfaces may pin precision without changing ordinary tenant/currency defaults. */
export function formatCurrency(
  amount: number,
  currency?: string,
  locale?: string,
  fractionDigits?: number
): string {
  const resolvedCurrency = currency ?? activeTenantLocale?.currency ?? 'USD';
  const resolvedLocale = locale ?? activeTenantLocale?.locale ?? getActiveLocale();
  const displayDecimals =
    fractionDigits ?? (currency === undefined ? activeTenantLocale?.displayDecimals : undefined);
  return cachedCurrencyFormatter(
    `${resolvedLocale}|${resolvedCurrency}|${displayDecimals ?? ''}`,
    resolvedLocale,
    {
      style: 'currency',
      currency: resolvedCurrency,
      ...(displayDecimals !== undefined
        ? { minimumFractionDigits: displayDecimals, maximumFractionDigits: displayDecimals }
        : {}),
    }
  ).format(amount);
}

/** Drops the symbol `formatCurrency` writes for this tenant; anything else returns unchanged. */
export function stripCurrencySymbol(value: string): string {
  const symbol = formatCurrency(0)
    .replace(/0(?:[.,]0+)?/, '')
    .trim();
  const amount = value.trim().replace(symbol, '').trim();
  return /^\d[\d.,\s]*$/.test(amount) ? amount : value;
}

/** A rounded figure for a glance, such as an expected day: $7,9 M. */
export function formatCurrencyCompact(amount: number): string {
  const currency = activeTenantLocale?.currency ?? 'USD';
  const locale = activeTenantLocale?.locale ?? getActiveLocale();
  return cachedCurrencyFormatter(`compact|${locale}|${currency}`, locale, {
    style: 'currency',
    currency,
    notation: 'compact',
    maximumFractionDigits: 1,
  }).format(amount);
}

const numberFormatterCache = new Map<string, Intl.NumberFormat>();
const percentFormatterCache = new Map<string, Intl.NumberFormat>();

/** Quantities and counts in the same locale as money on the screen; blank when absent. */
export function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined) return '';
  const locale = activeTenantLocale?.locale ?? getActiveLocale();
  let formatter = numberFormatterCache.get(locale);
  if (!formatter) {
    if (numberFormatterCache.size >= CURRENCY_FORMATTER_CACHE_CAP) numberFormatterCache.clear();
    formatter = new Intl.NumberFormat(locale);
    numberFormatterCache.set(locale, formatter);
  }
  return formatter.format(value);
}

/** Takes whole percentage points, so 28.9 reads as 28,9 % under es-CO. */
export function formatPercent(points: number, fractionDigits = 1): string {
  const locale = activeTenantLocale?.locale ?? getActiveLocale();
  const key = `${locale}|${fractionDigits}`;
  let formatter = percentFormatterCache.get(key);
  if (!formatter) {
    if (percentFormatterCache.size >= CURRENCY_FORMATTER_CACHE_CAP) percentFormatterCache.clear();
    formatter = new Intl.NumberFormat(locale, {
      style: 'percent',
      minimumFractionDigits: fractionDigits,
      maximumFractionDigits: fractionDigits,
    });
    percentFormatterCache.set(key, formatter);
  }
  return formatter.format(points / 100);
}

/**
 * The calendar day an instant falls on IN A GIVEN TIME ZONE, as the
 * YYYY-MM-DD shape every tenant-local report input expects.
 *
 * Building the day from the browser's own clock instead shifts a
 * Colombian shop's "today" by five hours at both edges, which is how a
 * sale made at 8pm lands on tomorrow's close. The ISO-8601 calendar is
 * pinned explicitly so a viewer whose OS uses another calendar system
 * still gets Gregorian parts.
 */
export function calendarDayAt(instant: Date, timeZone: string): string {
  const parts = dateTimeFormatter('en-CA-u-ca-iso8601', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(instant);
  const value = (type: Intl.DateTimeFormatPartTypes) =>
    parts.find(part => part.type === type)?.value ?? '';
  return `${value('year')}-${value('month')}-${value('day')}`;
}

/**
 * Format an ISO calendar day without interpreting it as an instant.
 *
 * `new Date('2026-08-31')` is midnight UTC, which renders as August 30 for a
 * Colombian tenant. Supplier documents and similar business records carry a
 * day rather than a timestamp, so pin formatting to UTC while still honoring
 * the tenant's locale and configured short-date pattern.
 */
export function formatCalendarDay(day: string, locale?: string): string {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(day)) return '';
  const date = new Date(`${day}T00:00:00.000Z`);
  if (!Number.isFinite(date.getTime()) || date.toISOString().slice(0, 10) !== day) return '';

  const resolvedLocale = locale ?? activeTenantLocale?.locale ?? getActiveLocale();
  if (!locale && activeTenantLocale?.dateFormatShort) {
    return formatDateByPattern(date, activeTenantLocale.dateFormatShort, 'UTC');
  }
  return dateTimeFormatter(resolvedLocale, {
    timeZone: 'UTC',
    dateStyle: 'medium',
  }).format(date);
}

export function formatDate(
  date: Date | string,
  options?: Intl.DateTimeFormatOptions,
  locale?: string
): string {
  // Defensive null/undefined check: while the public type is `Date | string`,
  // many callers pass `String(value ?? '')` from JSON payloads where `value`
  // is genuinely null at runtime, and a few pass a `Date` constructed from
  // invalid input. Returning '' on any non-Date / non-finite input keeps
  // downstream export pipelines from throwing inside `Intl.DateTimeFormat`.
  if (date === null || date === undefined) return '';
  const d = date instanceof Date ? date : new Date(date as string);
  if (!Number.isFinite(d.getTime())) return '';
  const resolvedLocale = locale ?? activeTenantLocale?.locale ?? getActiveLocale();
  const resolvedTimezone = activeTenantLocale?.timezone;

  if (!options && !locale && activeTenantLocale?.dateFormatShort) {
    return formatDateByPattern(d, activeTenantLocale.dateFormatShort, activeTenantLocale.timezone);
  }

  return dateTimeFormatter(resolvedLocale, {
    ...(resolvedTimezone ? { timeZone: resolvedTimezone } : {}),
    dateStyle: 'medium',
    ...options,
  }).format(d);
}

export function formatDateTime(date: Date | string, locale?: string): string {
  // See formatDate above for rationale; same null/undefined guard.
  if (date === null || date === undefined) return '';
  const d = date instanceof Date ? date : new Date(date as string);
  if (!Number.isFinite(d.getTime())) return '';
  const resolvedLocale = locale ?? activeTenantLocale?.locale ?? getActiveLocale();

  if (!locale && activeTenantLocale?.dateFormatShort) {
    const time = dateTimeFormatter(resolvedLocale, {
      timeStyle: 'short',
      timeZone: activeTenantLocale.timezone,
    }).format(d);
    return `${formatDateByPattern(
      d,
      activeTenantLocale.dateFormatShort,
      activeTenantLocale.timezone
    )} ${time}`;
  }

  return dateTimeFormatter(resolvedLocale, {
    ...(activeTenantLocale?.timezone ? { timeZone: activeTenantLocale.timezone } : {}),
    dateStyle: 'medium',
    timeStyle: 'short',
  }).format(d);
}

function formatDateByPattern(date: Date, pattern: string, timeZone: string): string {
  const parts = dateTimeFormatter('en-US', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(date);
  const values = new Map(
    parts.filter(part => part.type !== 'literal').map(part => [part.type, part.value])
  );
  const year = values.get('year') ?? '0000';
  const month = values.get('month') ?? '01';
  const day = values.get('day') ?? '01';

  switch (pattern) {
    case 'dd/MM/yyyy':
      return `${day}/${month}/${year}`;
    case 'MM/dd/yyyy':
      return `${month}/${day}/${year}`;
    case 'yyyy-MM-dd':
      return `${year}-${month}-${day}`;
    default:
      return dateTimeFormatter(getActiveLocale(), {
        dateStyle: 'medium',
        timeZone,
      }).format(date);
  }
}

export function generateId(): string {
  return crypto.randomUUID();
}

export function isOnline(): boolean {
  return typeof navigator !== 'undefined' ? navigator.onLine : true;
}

export function getErrorMessage(error: unknown, fallback: string): string {
  return error instanceof Error ? error.message : fallback;
}
