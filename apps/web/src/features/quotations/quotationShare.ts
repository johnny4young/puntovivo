import { formatCalendarDay, formatCurrency, formatDate, formatNumber } from '@/lib/utils';
import type { QuotationDetail } from '@/types';

export const MAX_QUOTATION_WHATSAPP_ENCODED_CHARS = 3_600;

export function formatQuotationValidity(validUntil: string): string {
  const calendarDayPrefix = validUntil.match(/^(\d{4}-\d{2}-\d{2})/)?.[1];
  // Bare dates and end-of-day/midnight UTC timestamps from date pickers represent
  // a calendar date; format the calendar day directly when no sub-day shift is intended.
  if (calendarDayPrefix && /^\d{4}-\d{2}-\d{2}(?:T00:00:00(?:\.000)?Z)?$/.test(validUntil)) {
    const formatted = formatCalendarDay(calendarDayPrefix);
    if (formatted) return formatted;
  }
  return formatDate(validUntil);
}

export type ShareableQuotation = Pick<
  QuotationDetail,
  | 'quotationNumber'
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
  discount: string;
  tax: string;
  total: string;
  validity: string;
  openValidity: string;
  disclaimer: string;
  formatMoreLines: (count: number) => string;
}

function formatLineItem(item: ShareableQuotation['items'][number], unnamedItem: string): string {
  const name = item.productName.trim() || item.productSku.trim() || unnamedItem;
  const unit = item.unitAbbreviation?.trim() ? ` ${item.unitAbbreviation.trim()}` : '';
  const unitDetailParts: string[] = [];
  if (item.quantity !== 1 || item.discount > 0) {
    unitDetailParts.push(formatCurrency(item.unitPrice));
  }
  if (item.discount > 0) {
    unitDetailParts.push(`-${formatNumber(item.discount)}%`);
  }
  const detail = unitDetailParts.length > 0 ? ` (${unitDetailParts.join(', ')})` : '';
  return `• ${name} × ${formatNumber(item.quantity)}${unit}${detail} — ${formatCurrency(item.total)}`;
}

function composeQuotationShareText(
  quotation: ShareableQuotation,
  labels: QuotationShareLabels,
  visibleItemsCount: number
): string {
  const headerParts = [`${labels.header} ${quotation.quotationNumber}`];
  if (quotation.siteName.trim()) {
    headerParts.push(quotation.siteName.trim());
  }
  const lines: string[] = [headerParts.join(' · ')];
  const customer = quotation.customerName?.trim();
  if (customer) {
    lines.push(`${labels.customer}: ${customer}`);
  }

  const itemLines = quotation.items
    .slice(0, visibleItemsCount)
    .map(item => formatLineItem(item, labels.unnamedItem));
  const omittedCount = Math.max(0, quotation.items.length - visibleItemsCount);
  if (omittedCount > 0) {
    itemLines.push(labels.formatMoreLines(omittedCount));
  }
  if (itemLines.length > 0) {
    lines.push('', ...itemLines);
  }

  lines.push('');
  if (quotation.discountAmount > 0 || quotation.taxAmount > 0) {
    lines.push(`${labels.subtotal}: ${formatCurrency(quotation.subtotal)}`);
    if (quotation.discountAmount > 0) {
      lines.push(`${labels.discount}: -${formatCurrency(quotation.discountAmount)}`);
    }
    if (quotation.taxAmount > 0) {
      lines.push(`${labels.tax}: ${formatCurrency(quotation.taxAmount)}`);
    }
  }
  lines.push(`${labels.total}: ${formatCurrency(quotation.total)}`);
  lines.push(
    `${labels.validity}: ${quotation.validUntil ? formatQuotationValidity(quotation.validUntil) : labels.openValidity}`
  );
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
  labels: QuotationShareLabels
): string {
  return composeQuotationShareText(quotation, labels, quotation.items.length);
}

export function buildQuotationWhatsAppUrl(
  quotation: ShareableQuotation,
  labels: QuotationShareLabels,
  maxEncodedChars = MAX_QUOTATION_WHATSAPP_ENCODED_CHARS
): string {
  const full = composeQuotationShareText(quotation, labels, quotation.items.length);
  if (encodeURIComponent(full).length <= maxEncodedChars) {
    return `https://wa.me/?text=${encodeURIComponent(full)}`;
  }

  let low = 0;
  let high = Math.max(0, quotation.items.length - 1);
  let best: string | null = null;
  while (low <= high) {
    const mid = Math.floor((low + high) / 2);
    const candidate = composeQuotationShareText(quotation, labels, mid);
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

  // Even 0 items exceeded budget (e.g. pathological customer/site strings);
  // drop optional customer/site metadata first so Total + Validity + Disclaimer survive.
  const minimal = composeQuotationShareText(
    { ...quotation, customerName: null, siteName: '' },
    labels,
    0
  );
  const safe = truncateCodePointsEncoded(minimal, maxEncodedChars);
  return `https://wa.me/?text=${encodeURIComponent(safe)}`;
}
