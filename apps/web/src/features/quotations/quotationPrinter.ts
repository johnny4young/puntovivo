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
import type { QuotationDetail } from '@/types';
import { formatQuotationValidity } from './quotationShare';
import { formatQuotationTaxLabel } from './quotationTaxLabel';

const QUOTATION_PRINT_WINDOW_FEATURES = 'noopener,noreferrer,width=700,height=760';

/**
 * Customer-safe quotation print contract. Internal notes and price tier are
 * excluded by type and never rendered on the printed document.
 */
type PrintableQuotation = Pick<
  QuotationDetail,
  | 'quotationNumber'
  | 'customerName'
  | 'siteName'
  | 'companyName'
  | 'companyTaxId'
  | 'companyAddress'
  | 'companyPhone'
  | 'companyEmail'
  | 'subtotal'
  | 'taxAmount'
  | 'total'
  | 'status'
  | 'createdAt'
  | 'validUntil'
  | 'items'
>;

interface ReceiptHtmlOptions {
  autoPrint: boolean;
}

interface TaxSummaryRow {
  label: string;
  amount: number;
}

export class QuotationPrintError extends Error {
  code: 'popupBlocked' | 'desktopBridgeFailed' | 'unknown';

  constructor(code: 'popupBlocked' | 'desktopBridgeFailed' | 'unknown', message: string) {
    super(message);
    this.code = code;
    this.name = 'QuotationPrintError';
  }
}

function buildQuotationRows(
  items: PrintableQuotation['items'],
  hasLineDiscounts: boolean,
  fractionDigits?: number
): string {
  return items
    .map(item => {
      const productLabel = item.productName || item.productSku || item.productId;
      const description = escapeHtml(productLabel);
      const quantity = escapeHtml(formatNumber(item.quantity));
      const unitPrice = escapeHtml(
        formatCurrency(item.unitPrice, undefined, undefined, fractionDigits)
      );
      const discountCell = hasLineDiscounts
        ? `\n          <td class="item-discount">${escapeHtml(
            item.discount > 0 ? `${formatNumber(item.discount)}%` : '—'
          )}</td>`
        : '';
      const taxLabel = formatQuotationTaxLabel(item);
      const total = escapeHtml(formatCurrency(item.total, undefined, undefined, fractionDigits));

      return `
        <tr>
          <td class="item-name">${description}</td>
          <td class="item-qty">${quantity}</td>
          <td class="item-price">${unitPrice}</td>${discountCell}
          <td class="item-tax">${escapeHtml(taxLabel)}</td>
          <td class="item-total">${total}</td>
        </tr>
      `;
    })
    .join('');
}

function buildTaxSummaryRows(
  quotation: PrintableQuotation,
  fallbackTaxLabel: string
): TaxSummaryRow[] {
  if (quotation.taxAmount <= 0) {
    return [{ label: fallbackTaxLabel, amount: quotation.taxAmount }];
  }

  const centsByKind: Record<'iva' | 'inc', number> = { iva: 0, inc: 0 };
  for (const item of quotation.items ?? []) {
    const components =
      item.taxComponents && item.taxComponents.length > 0
        ? item.taxComponents
        : [{ taxKind: item.taxKind, taxAmount: item.taxAmount }];
    for (const component of components) {
      if (component.taxKind === 'iva' || component.taxKind === 'inc') {
        centsByKind[component.taxKind] += Math.round(component.taxAmount * 100);
      }
    }
  }

  const componentSumCents = centsByKind.iva + centsByKind.inc;
  if (componentSumCents === Math.round(quotation.taxAmount * 100)) {
    const rows = (['iva', 'inc'] as const)
      .filter(kind => centsByKind[kind] !== 0)
      .map(kind => ({ label: kind.toUpperCase(), amount: centsByKind[kind] / 100 }));
    if (rows.length > 0) {
      return rows;
    }
  }

  return [{ label: fallbackTaxLabel, amount: quotation.taxAmount }];
}

export function buildQuotationReceiptHtmlSync(
  quotation: PrintableQuotation,
  { autoPrint }: ReceiptHtmlOptions = { autoPrint: false }
): string {
  const t = i18next.getFixedT(null, ['quotations', 'common']);
  const language = i18next.resolvedLanguage ?? i18next.language ?? 'en';
  const items = quotation.items ?? [];
  const hasLineDiscounts = items.some(item => item.discount > 0);
  const rawValidUntil = quotation.validUntil?.trim() ?? '';
  const formattedValidUntil = rawValidUntil ? formatQuotationValidity(rawValidUntil) : '';
  const validityLabel = !rawValidUntil
    ? '—'
    : formattedValidUntil || t('quotations:details.validityUnavailable');
  const validityFooter = formattedValidUntil
    ? t('quotations:print.validUntilFooter', { date: formattedValidUntil })
    : t('quotations:print.openValidityFooter');

  const taxRows = buildTaxSummaryRows(quotation, t('quotations:print.totals.tax'));
  const summaryFractionDigits = resolveSummaryFractionDigits([
    ...items.flatMap(item => [item.unitPrice, item.total]),
    quotation.subtotal,
    ...taxRows.map(row => row.amount),
    quotation.total,
  ]);
  const formatSummaryMoney = (amount: number) =>
    escapeHtml(formatCurrency(amount, undefined, undefined, summaryFractionDigits));

  const businessHeader = buildBusinessHeaderHtml(quotation, {
    fallbackBrand: quotation.siteName,
    formatTaxId: value => t('quotations:print.taxId', { value }),
  });

  const styleTag = buildReceiptStyleTag(`
          .receipt { max-width: ${hasLineDiscounts ? '560px' : '480px'}; }
          th { letter-spacing: 0.06em; }
          .item-name { width: auto; min-width: 140px; padding-right: 12px; }
          .item-qty, .item-price, .item-discount, .item-tax, .item-total {
            text-align: right;
            white-space: nowrap;
            padding-left: 10px;
          }
`);

  const taxRowsHtml = taxRows
    .map(
      row => `
              <div class="summary-row">
                <span class="muted">${escapeHtml(row.label)}</span>
                <span>${formatSummaryMoney(row.amount)}</span>
              </div>`
    )
    .join('');

  return `
    <!DOCTYPE html>
    <html lang="${escapeHtml(language)}">
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>${escapeHtml(t('quotations:print.title', { quotationNumber: quotation.quotationNumber }))}</title>${styleTag}
      </head>
      <body>
        <main class="receipt">
          <header class="header">
            <div class="kicker">${escapeHtml(t('quotations:print.kicker'))}</div>
            ${businessHeader}
            <div class="receipt-number">${escapeHtml(quotation.quotationNumber)}</div>
            <div class="muted">${escapeHtml(formatDateTime(quotation.createdAt))}</div>
          </header>

          <section class="meta">
            <span class="section-label">${escapeHtml(t('quotations:print.info'))}</span>
            <div class="meta-grid">
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('quotations:print.customer'))}</span>
                <span>${escapeHtml(quotation.customerName ?? t('quotations:print.walkIn'))}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('quotations:print.site'))}</span>
                <span>${escapeHtml(quotation.siteName)}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('quotations:print.validity'))}</span>
                <span>${escapeHtml(validityLabel)}</span>
              </div>
              <div class="meta-row">
                <span class="muted">${escapeHtml(t('quotations:print.status'))}</span>
                <span>${escapeHtml(t(`quotations:status.${quotation.status}`))}</span>
              </div>
            </div>
          </section>

          <table>
            <thead>
              <tr>
                <th class="item-name">${escapeHtml(t('quotations:print.columns.item'))}</th>
                <th class="item-qty">${escapeHtml(t('quotations:print.columns.quantity'))}</th>
                <th class="item-price">${escapeHtml(t('quotations:print.columns.unitPrice'))}</th>
                ${
                  hasLineDiscounts
                    ? `<th class="item-discount">${escapeHtml(t('quotations:print.columns.discount'))}</th>`
                    : ''
                }
                <th class="item-tax">${escapeHtml(t('quotations:print.columns.tax'))}</th>
                <th class="item-total">${escapeHtml(t('quotations:print.columns.total'))}</th>
              </tr>
            </thead>
            <tbody>
              ${buildQuotationRows(items, hasLineDiscounts, summaryFractionDigits)}
            </tbody>
          </table>

          <section class="summary">
            <span class="section-label">${escapeHtml(t('quotations:print.totalsLabel'))}</span>
            <div class="summary-grid">
              <div class="summary-row">
                <span class="muted">${escapeHtml(t('quotations:print.totals.subtotal'))}</span>
                <span>${formatSummaryMoney(quotation.subtotal)}</span>
              </div>${taxRowsHtml}
              <div class="summary-row total-row">
                <span>${escapeHtml(t('quotations:print.totals.total'))}</span>
                <span>${formatSummaryMoney(quotation.total)}</span>
              </div>
            </div>
          </section>

          <footer class="footer">
            <p>${escapeHtml(t('quotations:print.itemCount', { count: items.length }))}</p>
            <p>${escapeHtml(validityFooter)}</p>
            <p>${escapeHtml(t('quotations:print.nonFiscalFooter'))}</p>
          </footer>
        </main>
${autoPrint ? AUTO_PRINT_SCRIPT : ''}
      </body>
    </html>
  `;
}

export async function buildQuotationReceiptHtml(
  quotation: PrintableQuotation,
  options: ReceiptHtmlOptions = { autoPrint: false }
): Promise<string> {
  if (!i18next.hasLoadedNamespace('quotations')) {
    await i18next.loadNamespaces(['quotations', 'common']);
  }
  return buildQuotationReceiptHtmlSync(quotation, options);
}

export async function printQuotationReceipt(quotation: PrintableQuotation): Promise<void> {
  const hasNamespace = i18next.hasLoadedNamespace('quotations');
  await printHtmlDocument({
    buildHtml: options =>
      hasNamespace
        ? buildQuotationReceiptHtmlSync(quotation, options)
        : buildQuotationReceiptHtml(quotation, options),
    createError: (code, message) => new QuotationPrintError(code, message),
    desktopBridgeFailedMessage: 'Unable to print the quotation',
    unknownErrorMessage: 'Unable to print the quotation',
    cancelledDialogIsSuccess: true,
    windowFeatures: QUOTATION_PRINT_WINDOW_FEATURES,
  });
}
