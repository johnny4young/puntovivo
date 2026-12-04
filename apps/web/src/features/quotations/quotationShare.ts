import { formatCalendarDay, formatCurrency, formatDate, formatNumber } from '@/lib/utils';
import type { QuotationDetail } from '@/types';

// Windows shell.openExternal enforces a 2,081-character total URL limit ('https://wa.me/?text=' is 20 chars).
export const MAX_QUOTATION_WHATSAPP_ENCODED_CHARS = 1_900;

export function formatQuotationValidity(validUntil: string): string {
  const trimmed = validUntil.trim();
  if (!trimmed) return '';
  const calendarDayPrefix = trimmed.match(/^(\d{4}-\d{2}-\d{2})/)?.[1];
  if (calendarDayPrefix) {
    const formattedDay = formatCalendarDay(calendarDayPrefix);
    // Reject impossible ISO calendar dates (e.g. 2026-02-30) before V8 Date rolls them over.
    if (!formattedDay) return '';
    if (/^\d{4}-\d{2}-\d{2}(?:T(?:00:00:00|23:59:59)(?:\.\d{3})?Z)?$/.test(trimmed)) {
      return formattedDay;
    }
  }
  return formatDate(trimmed);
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
  const formattedValidity = quotation.validUntil
    ? formatQuotationValidity(quotation.validUntil)
    : '';
  lines.push(`${labels.validity}: ${formattedValidity || labels.openValidity}`);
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

  // Even 0 items exceeded budget (e.g. pathological customer/site strings): drop the
  // optional customer/site metadata first. Only if the fixed lines alone still overflow
  // does the tail (Total, Validity, Disclaimer) get truncated.
  const minimal = composeQuotationShareText(
    { ...quotation, customerName: null, siteName: '' },
    labels,
    0
  );
  const safe = truncateCodePointsEncoded(minimal, maxEncodedChars);
  return `https://wa.me/?text=${encodeURIComponent(safe)}`;
}
