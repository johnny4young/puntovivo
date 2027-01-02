import {
  calendarDayAt,
  formatCalendarDay,
  formatCurrency,
  formatDate,
  formatNumber,
} from '@/lib/utils';
import { resolveSummaryFractionDigits } from '@/lib/receiptDocumentPrint';
import type { QuotationDetail, QuotationStatus } from '@/types';

// Windows shell.openExternal enforces a 2,081-character total URL limit ('https://wa.me/?text=' is 20 chars).
export const MAX_QUOTATION_WHATSAPP_ENCODED_CHARS = 1_900;

const CALENDAR_DAY_VALIDITY = /^\d{4}-\d{2}-\d{2}(?:T(?:00:00:00|23:59:59)(?:\.\d{3})?Z)?$/;

export function formatQuotationValidity(validUntil: string): string {
  const trimmed = validUntil.trim();
  if (!trimmed) return '';
  const calendarDayPrefix = trimmed.match(/^(\d{4}-\d{2}-\d{2})/)?.[1];
  if (calendarDayPrefix) {
    const formattedDay = formatCalendarDay(calendarDayPrefix);
    // Reject impossible ISO calendar dates (e.g. 2026-02-30) before V8 Date rolls them over.
    if (!formattedDay) return '';
    if (CALENDAR_DAY_VALIDITY.test(trimmed)) {
      return formattedDay;
    }
  }
  return formatDate(trimmed);
}

export interface QuotationShareContext {
  timeZone: string;
  now?: Date;
}

export type QuotationValidity =
  { kind: 'none' | 'unreadable'; formatted: '' } | { kind: 'active' | 'past'; formatted: string };

/**
 * Classifies the validity by calendar day in the business time zone, so a
 * quotation valid through today is still active. A value that cannot be read
 * is `unreadable`, never treated as open-ended.
 */
export function resolveQuotationValidity(
  validUntil: string | null,
  { timeZone, now = new Date() }: QuotationShareContext
): QuotationValidity {
  const trimmed = validUntil?.trim();
  if (!trimmed) return { kind: 'none', formatted: '' };
  const formatted = formatQuotationValidity(trimmed);
  if (!formatted) return { kind: 'unreadable', formatted: '' };

  let day: string;
  if (CALENDAR_DAY_VALIDITY.test(trimmed)) {
    day = trimmed.slice(0, 10);
  } else {
    const instant = new Date(trimmed);
    if (Number.isNaN(instant.getTime())) return { kind: 'unreadable', formatted: '' };
    day = calendarDayAt(instant, timeZone);
  }
  return { kind: day < calendarDayAt(now, timeZone) ? 'past' : 'active', formatted };
}

/** Rejected and converted quotations are closed: sharing them as an offer would mislead. */
export function isQuotationShareable(status: QuotationStatus): boolean {
  return status !== 'rejected' && status !== 'converted';
}

export function isQuotationExpired(
  quotation: Pick<ShareableQuotation, 'status' | 'validUntil'>,
  context: QuotationShareContext
): boolean {
  return (
    quotation.status === 'expired' ||
    resolveQuotationValidity(quotation.validUntil, context).kind === 'past'
  );
}

export type ShareableQuotation = Pick<
  QuotationDetail,
  | 'quotationNumber'
  | 'status'
  | 'companyName'
  | 'siteName'
  | 'customerName'
  | 'subtotal'
  | 'discountAmount'
  | 'taxAmount'
  | 'total'
  | 'validUntil'
  | 'items'
>;

export interface QuotationShareLabels {
  header: string;
  customer: string;
  unnamedItem: string;
  subtotal: string;
  tax: string;
  total: string;
  validity: string;
  openValidity: string;
  unreadableValidity: string;
  expired: string;
  disclaimer: string;
  formatMoreLines: (count: number) => string;
}

function formatLineItem(
  item: ShareableQuotation['items'][number],
  unnamedItem: string,
  fractionDigits?: number
): string {
  const name = item.productName.trim() || item.productSku.trim() || unnamedItem;
  const unit = item.unitAbbreviation?.trim() ? ` ${item.unitAbbreviation.trim()}` : '';
  const unitDetailParts: string[] = [];
  if (item.quantity !== 1 || item.discount > 0) {
    unitDetailParts.push(formatCurrency(item.unitPrice, undefined, undefined, fractionDigits));
  }
  if (item.discount > 0) {
    unitDetailParts.push(`-${formatNumber(item.discount)}%`);
  }
  const detail = unitDetailParts.length > 0 ? ` (${unitDetailParts.join(', ')})` : '';
  return `• ${name} × ${formatNumber(item.quantity)}${unit}${detail} — ${formatCurrency(item.total, undefined, undefined, fractionDigits)}`;
}

function composeQuotationShareText(
  quotation: ShareableQuotation,
  labels: QuotationShareLabels,
  context: QuotationShareContext,
  visibleItemsCount: number
): string {
  const headerParts = [`${labels.header} ${quotation.quotationNumber}`];
  const companyName = quotation.companyName?.trim() ?? '';
  const siteName = quotation.siteName.trim();
  if (companyName) {
    headerParts.push(companyName);
  }
  if (siteName && siteName.toLowerCase() !== companyName.toLowerCase()) {
    headerParts.push(siteName);
  }
  const lines: string[] = [headerParts.join(' · ')];
  const validity = resolveQuotationValidity(quotation.validUntil, context);
  if (isQuotationExpired(quotation, context)) {
    lines.push(labels.expired);
  }
  const customer = quotation.customerName?.trim();
  if (customer) {
    lines.push(`${labels.customer}: ${customer}`);
  }

  const summaryFractionDigits = resolveSummaryFractionDigits([
    ...quotation.items.flatMap(item => [item.unitPrice, item.total]),
    ...(quotation.taxAmount > 0 ? [quotation.subtotal, quotation.taxAmount] : []),
    quotation.total,
  ]);

  const itemLines = quotation.items
    .slice(0, visibleItemsCount)
    .map(item => formatLineItem(item, labels.unnamedItem, summaryFractionDigits));
  const omittedCount = Math.max(0, quotation.items.length - visibleItemsCount);
  if (omittedCount > 0) {
    itemLines.push(labels.formatMoreLines(omittedCount));
  }
  if (itemLines.length > 0) {
    lines.push('', ...itemLines);
  }

  lines.push('');
  if (quotation.taxAmount > 0) {
    lines.push(
      `${labels.subtotal}: ${formatCurrency(quotation.subtotal, undefined, undefined, summaryFractionDigits)}`
    );
    lines.push(
      `${labels.tax}: ${formatCurrency(quotation.taxAmount, undefined, undefined, summaryFractionDigits)}`
    );
    lines.push(
      `${labels.total}: ${formatCurrency(quotation.total, undefined, undefined, summaryFractionDigits)}`
    );
  } else {
    lines.push(
      `${labels.total}: ${formatCurrency(quotation.total, undefined, undefined, summaryFractionDigits)}`
    );
  }
  const validityText =
    validity.kind === 'none'
      ? labels.openValidity
      : validity.kind === 'unreadable'
        ? labels.unreadableValidity
        : validity.formatted;
  lines.push(`${labels.validity}: ${validityText}`);
  lines.push(labels.disclaimer);
  return lines.join('\n');
}

function truncateCodePointsEncoded(text: string, maxEncodedChars: number): string {
  if (maxEncodedChars <= 0) return '';
  if (encodeURIComponent(text).length <= maxEncodedChars) return text;
  const ellipsis = encodeURIComponent('…').length <= maxEncodedChars ? '…' : '';
  const codePoints = Array.from(text);
  let low = 0;
  let high = codePoints.length;
  while (low < high) {
    const mid = Math.ceil((low + high) / 2);
    const candidate = `${codePoints.slice(0, mid).join('')}${ellipsis}`;
    if (encodeURIComponent(candidate).length <= maxEncodedChars) {
      low = mid;
    } else {
      high = mid - 1;
    }
  }
  return `${codePoints.slice(0, low).join('')}${ellipsis}`;
}

/**
 * Formats a customer-safe plain-text summary of a quotation. Internal notes,
 * customer credit limits, receivable balances, stock levels, internal IDs, and
 * cost/margin fields are excluded by contract.
 */
export function buildQuotationShareText(
  quotation: ShareableQuotation,
  labels: QuotationShareLabels,
  context: QuotationShareContext
): string {
  return composeQuotationShareText(quotation, labels, context, quotation.items.length);
}

export function buildQuotationWhatsAppUrl(
  quotation: ShareableQuotation,
  labels: QuotationShareLabels,
  context: QuotationShareContext,
  maxEncodedChars = MAX_QUOTATION_WHATSAPP_ENCODED_CHARS
): string {
  const full = composeQuotationShareText(quotation, labels, context, quotation.items.length);
  if (encodeURIComponent(full).length <= maxEncodedChars) {
    return `https://wa.me/?text=${encodeURIComponent(full)}`;
  }

  let low = 0;
  let high = Math.max(0, quotation.items.length - 1);
  let best: string | null = null;
  while (low <= high) {
    const mid = Math.floor((low + high) / 2);
    const candidate = composeQuotationShareText(quotation, labels, context, mid);
    if (encodeURIComponent(candidate).length <= maxEncodedChars) {
      best = candidate;
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }
  if (best !== null) {
    return `https://wa.me/?text=${encodeURIComponent(best)}`;
  }

  // Even 0 items exceeded budget (e.g. pathological customer/site strings): drop the
  // optional customer/site metadata first. Only if the fixed lines alone still overflow
  // does the tail (Total, Validity, Disclaimer) get truncated.
  const minimal = composeQuotationShareText(
    { ...quotation, companyName: null, customerName: null, siteName: '' },
    labels,
    context,
    0
  );
  const safe = truncateCodePointsEncoded(minimal, maxEncodedChars);
  return `https://wa.me/?text=${encodeURIComponent(safe)}`;
}
