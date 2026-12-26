import i18next from 'i18next';
import { formatCurrency, formatDateTime, formatNumber } from '@/lib/utils';
import {
  AUTO_PRINT_SCRIPT,
  buildBusinessHeaderHtml,
  buildReceiptStyleTag,
  escapeHtml,
  printHtmlDocument,
  resolveSummaryFractionDigits,
} from '@/lib/receiptDocumentPrint';
import type { Order } from '@/types';

/**
 * printable purchase order.
 *
 * The escaping, the receipt stylesheet shell, the auto-print snippet and the
 * Electron/browser print bridge are shared with
 * `features/quotations/quotationPrinter.ts` through `@/lib/receiptDocumentPrint`, so a
 * fix there lands in both documents. This file owns what is specific to a
 * supplier request:
 *   - No prices-first framing: the document is a supplier request, so the
 *     provider, the requesting site and the receipt progress lead.
 *   - Received / pending columns appear only once something has arrived
 *     (`partial_received`), which is when "still to receive" is meaningful.
 *   - Copy is translated through the `orders` namespace.
 *
 * There is no letter/A4 paginated variant: the document stays on the shared
 * receipt shell (no `@page` rule), widened slightly so 5- or 7-column order
 * tables keep readable column spacing; the browser print dialog's "Save as PDF"
 * is the established path to a PDF.
 */

const ORDER_PRINT_WINDOW_FEATURES = 'noopener,noreferrer,width=700,height=780';

type PrintableOrder = Pick<
  Order,
  | 'orderNumber'
  | 'providerName'
  | 'siteName'
  | 'companyName'
  | 'companyTaxId'
  | 'companyAddress'
  | 'companyPhone'
  | 'companyEmail'
  | 'status'
  | 'notes'
  | 'subtotal'
  | 'total'
  | 'createdAt'
  | 'updatedAt'
  | 'items'
>;

type OrderStatusForPrint = Order['status'];

interface OrderHtmlOptions {
  autoPrint: boolean;
}

type OrderPrintErrorCode = 'notPrintable' | 'popupBlocked' | 'desktopBridgeFailed' | 'unknown';

export class OrderPrintError extends Error {
  code: OrderPrintErrorCode;

  constructor(code: OrderPrintErrorCode, message: string) {
    super(message);
    this.code = code;
    this.name = 'OrderPrintError';
  }
}

/**
 * An order only means something to a supplier once it left `draft`. `received`
 * and `voided` orders are closed, so printing them as a request would be
 * misleading — the receipt/purchase is the document at that point.
 */
const PRINTABLE_ORDER_STATUSES: readonly OrderStatusForPrint[] = ['submitted', 'partial_received'];

export function canPrintOrder(order: Pick<Order, 'status'> | null | undefined): boolean {
  return !!order && PRINTABLE_ORDER_STATUSES.includes(order.status);
}

function buildOrderRows(
  order: PrintableOrder,
  showReceiptProgress: boolean,
  fractionDigits?: number
): string {
  return (order.items ?? [])
    .map(item => {
      const productLabel = item.productName || item.productSku || item.productId;
      const unitLabel = item.unitName ?? item.unitAbbreviation ?? null;
      const received = item.receivedQuantity ?? 0;
      const pending = item.remainingQuantity ?? item.quantity;

      const progressCells = showReceiptProgress
        ? `
          <td class="item-received">${escapeHtml(formatNumber(received))}</td>
          <td class="item-pending">${escapeHtml(formatNumber(pending))}</td>
        `
        : '';

      // The supplier reads quantities and costs in the unit the order used —
      // two boxes of twelve are not "2" — so the unit travels with the
      // quantity, falling back exactly like the order details table.
      const unitCell = unitLabel
        ? `<br /><span class="item-unit">${escapeHtml(unitLabel)}</span>`
        : '';

      return `
        <tr>
          <td class="item-name">${escapeHtml(productLabel)}</td>
          <td class="item-code">${escapeHtml(item.productSku ?? '')}</td>
          <td class="item-qty">${escapeHtml(formatNumber(item.quantity))}${unitCell}</td>
          ${progressCells}
          <td class="item-cost">${escapeHtml(formatCurrency(item.costPerUnit, undefined, undefined, fractionDigits))}</td>
          <td class="item-total">${escapeHtml(formatCurrency(item.total, undefined, undefined, fractionDigits))}</td>
        </tr>
      `;
    })
    .join('');
}

export function buildOrderDocumentHtmlSync(
  order: PrintableOrder,
  { autoPrint }: OrderHtmlOptions = { autoPrint: false }
): string {
  const t = i18next.getFixedT(null, ['orders', 'common']);
  const language = i18next.resolvedLanguage ?? i18next.language ?? 'en';
  const items = order.items ?? [];
  const showReceiptProgress = order.status === 'partial_received';
  const summaryFractionDigits = resolveSummaryFractionDigits([
    ...items.flatMap(item => [item.costPerUnit, item.total]),
    order.subtotal,
    order.total,
  ]);
  const formatSummaryMoney = (amount: number) =>
    escapeHtml(formatCurrency(amount, undefined, undefined, summaryFractionDigits));
  const businessHeader = buildBusinessHeaderHtml(order, {
    fallbackBrand: order.siteName,
    formatTaxId: value => t('orders:print.taxId', { value }),
  });
  const notesSection = order.notes
    ? `
      <section class="notes">
        <div class="section-label">${escapeHtml(t('orders:print.notes'))}</div>
        <p>${escapeHtml(order.notes)}</p>
      </section>
    `
    : '';

  // Only the table width and item columns differ from the quotation receipt.
  const styleTag = buildReceiptStyleTag(`
          .receipt { max-width: ${showReceiptProgress ? '640px' : '540px'}; }
          th { letter-spacing: 0.06em; }
          .item-name { width: auto; min-width: 140px; padding-right: 12px; }
          .item-code { color: #475569; white-space: nowrap; padding-right: 12px; }
          .item-unit { color: #64748b; font-size: 10px; }
          .item-qty, .item-received, .item-pending, .item-cost, .item-total {
            text-align: right;
            white-space: nowrap;
            padding-left: 10px;
          }
`);

  return `
    <!DOCTYPE html>
    <html lang="${escapeHtml(language)}">
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>${escapeHtml(t('orders:print.title', { orderNumber: order.orderNumber }))}</title>${styleTag}
      </head>
      <body>
        <main class="receipt">
          <header class="header">
            <div class="kicker">${escapeHtml(t('orders:print.kicker'))}</div>
            ${businessHeader}
            <div class="receipt-number">${escapeHtml(order.orderNumber)}</div>
            <div class="muted">${escapeHtml(formatDateTime(order.createdAt))}</div>
          </header>

          <section class="meta">
            <span class="section-label">${escapeHtml(t('orders:print.info'))}</span>
            <div class="meta-grid">
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('orders:print.provider'))}</span>
                <span>${escapeHtml(order.providerName ?? '—')}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('orders:print.site'))}</span>
                <span>${escapeHtml(order.siteName ?? '—')}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('orders:print.status'))}</span>
                <span>${escapeHtml(t(`orders:status.${order.status}`))}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('orders:print.createdAt'))}</span>
                <span>${escapeHtml(formatDateTime(order.createdAt))}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('orders:print.updatedAt'))}</span>
                <span>${escapeHtml(formatDateTime(order.updatedAt))}</span>
              </div>
            </div>
          </section>

          <table>
            <thead>
              <tr>
                <th class="item-name">${escapeHtml(t('orders:print.columns.item'))}</th>
                <th class="item-code">${escapeHtml(t('orders:print.columns.code'))}</th>
                <th class="item-qty">${escapeHtml(t('orders:print.columns.quantity'))}</th>
                ${
                  showReceiptProgress
                    ? `<th class="item-received">${escapeHtml(t('orders:print.columns.received'))}</th>
                <th class="item-pending">${escapeHtml(t('orders:print.columns.pending'))}</th>`
                    : ''
                }
                <th class="item-cost">${escapeHtml(t('orders:print.columns.unitCost'))}</th>
                <th class="item-total">${escapeHtml(t('orders:print.columns.total'))}</th>
              </tr>
            </thead>
            <tbody>
              ${buildOrderRows(order, showReceiptProgress, summaryFractionDigits)}
            </tbody>
          </table>

          <section class="summary">
            <span class="section-label">${escapeHtml(t('orders:print.totalsLabel'))}</span>
            <div class="summary-grid">
              <div class="summary-row">
                <span class="muted">${escapeHtml(t('orders:print.totals.subtotal'))}</span>
                <span>${formatSummaryMoney(order.subtotal)}</span>
              </div>
              <div class="summary-row total-row">
                <span>${escapeHtml(t('orders:print.totals.total'))}</span>
                <span>${formatSummaryMoney(order.total)}</span>
              </div>
            </div>
          </section>

          ${notesSection}

          <footer class="footer">
            <p>${escapeHtml(t('orders:print.itemCount', { count: items.length }))}</p>
            <p>${escapeHtml(t('orders:print.footer'))}</p>
          </footer>
        </main>
${autoPrint ? AUTO_PRINT_SCRIPT : ''}
      </body>
    </html>
  `;
}

export async function buildOrderDocumentHtml(
  order: PrintableOrder,
  options: OrderHtmlOptions = { autoPrint: false }
): Promise<string> {
  if (!i18next.hasLoadedNamespace('orders')) {
    await i18next.loadNamespaces(['orders', 'common']);
  }
  return buildOrderDocumentHtmlSync(order, options);
}

export async function printOrderDocument(order: PrintableOrder): Promise<void> {
  if (!canPrintOrder(order)) {
    throw new OrderPrintError(
      'notPrintable',
      'Only a submitted or partially received order can be printed'
    );
  }

  const hasNamespace = i18next.hasLoadedNamespace('orders');
  await printHtmlDocument({
    buildHtml: options =>
      hasNamespace
        ? buildOrderDocumentHtmlSync(order, options)
        : buildOrderDocumentHtml(order, options),
    createError: (code, message) => new OrderPrintError(code, message),
    desktopBridgeFailedMessage: 'Unable to print the purchase order',
    unknownErrorMessage: 'Unable to print the purchase order',
    // Closing the native print dialog is an operator choice, not a printer
    // failure — mirror the sale receipt printer, which returns quietly.
    cancelledDialogIsSuccess: true,
    windowFeatures: ORDER_PRINT_WINDOW_FEATURES,
  });
}
