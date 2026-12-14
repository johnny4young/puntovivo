/**
 * Customer-facing plain-text receipt renderer.
 *
 * The output follows the same immutable layout, labels, and render data used
 * by HTML and ESC/POS. It intentionally has no access to sale costs, margins,
 * audit events, recovery state, or any other operator-only record.
 */
import type { ReceiptBlock, ReceiptLayout } from '../../trpc/schemas/receiptTemplates.js';
import { APP_FOOTER_METADATA, WORDMARK_TAGLINE } from './labels.js';
import { resolvePlain } from './escape-resolve.js';
import {
  formatItemCell,
  formatReceiptAmount,
  formatWholeCount,
  itemColumnLabel,
  tenderMethodLabel,
  totalsRows,
} from './format-helpers.js';
import {
  collectRenderedQrPayloads,
  safeResolvedScannerSource,
  safeScannerValue,
} from './scanner-urls.js';
import type { ReceiptRenderLabels, RenderData } from './types.js';

function renderFiscalEvidenceText(
  data: RenderData,
  renderedQrPayloads: ReadonlySet<string>
): string[] {
  const documents = data.fiscalDocuments ?? (data.fiscal ? [data.fiscal] : []);
  const emittedQrPayloads = new Set(renderedQrPayloads);
  return documents.flatMap(document => {
    const labels = document.evidenceLabels ?? {
      document: 'Document',
      status: 'Status',
      maturity: 'Maturity',
      resolution: 'Resolution',
      identifier: document.identifierLabel ?? 'Fiscal identifier',
    };
    const extra: string[] = [];
    if (!document.nonCertifiedNotice && document.maturity === 'certified' && document.qrUrl) {
      const safeQr = safeScannerValue(document.qrUrl).trim();
      if (safeQr) {
        if (!emittedQrPayloads.has(safeQr)) {
          emittedQrPayloads.add(safeQr);
          extra.push(safeQr);
          if (document.verificationLegend) {
            extra.push(document.verificationLegend);
          }
        }
      }
    }
    return [
      '------------------------',
      document.documentNumber ? `${labels.document}: ${document.documentNumber}` : '',
      document.statusLabel ? `${labels.status}: ${document.statusLabel}` : '',
      document.maturityLabel ? `${labels.maturity}: ${document.maturityLabel}` : '',
      document.resolution ? `${labels.resolution}: ${document.resolution}` : '',
      document.cufe ? `${labels.identifier}: ${document.cufe}` : '',
      document.nonCertifiedNotice ?? '',
      ...extra,
    ].filter(Boolean);
  });
}

function renderBlockText(
  block: ReceiptBlock,
  data: RenderData,
  labels: ReceiptRenderLabels
): string[] {
  switch (block.type) {
    case 'text':
      return [resolvePlain(block.value, data)];
    case 'logo':
      return [];
    case 'itemsTable': {
      const header =
        block.showHeader === false
          ? []
          : [block.columns.map(column => itemColumnLabel(column, labels)).join(' | ')];
      // A promoted line prints the rule that priced it directly beneath
      // itself. The discounted total alone is not evidence of which promotion
      // produced it, and a reprint after the rule changes has to still show
      // the frozen one.
      const rows = data.sale.items.flatMap(item => [
        block.columns.map(column => formatItemCell(column, item, data.locale)).join(' | '),
        ...(item.promotions ?? []).map(
          promotion =>
            `  ${promotion.name} (v${promotion.version}) -${formatReceiptAmount(promotion.discountAmount, data.locale)}`
        ),
      ]);
      return [...header, ...rows];
    }
    case 'totalsBlock':
      return totalsRows(block.show, data, labels).map(
        row => `${row.label}: ${formatReceiptAmount(row.value, data.locale)}`
      );
    case 'tendersTable': {
      const rows = data.sale.tenders.map(tender =>
        [
          tenderMethodLabel(tender.method, labels),
          // The point count, not just the money it was worth: that is the
          // number a customer disputes.
          tender.points ? `${formatWholeCount(tender.points)} ${labels.tendersTable.points}` : '',
          tender.reference ?? '',
          formatReceiptAmount(tender.amount, data.locale),
        ]
          .filter(Boolean)
          .join(' | ')
      );
      if (block.showChange && data.sale.cashReceived != null) {
        rows.push(
          `${labels.tendersTable.received ?? labels.tendersTable.amount}: ${formatReceiptAmount(data.sale.cashReceived, data.locale)}`
        );
      }
      if (block.showChange && data.sale.changeDue && data.sale.changeDue > 0) {
        rows.push(
          `${labels.tendersTable.change}: ${formatReceiptAmount(data.sale.changeDue, data.locale)}`
        );
      }
      return rows;
    }
    case 'qr':
    case 'barcode128': {
      const source = safeResolvedScannerSource(block.source, data);
      return source ? [source] : [];
    }
    case 'separator':
      return [(block.char ?? '-').repeat(32)];
    case 'appFooter':
      return block.show === false
        ? []
        : [APP_FOOTER_METADATA.appName, APP_FOOTER_METADATA.appUrl, APP_FOOTER_METADATA.appSupport];
    case 'wordmark':
      return block.show === false
        ? []
        : [APP_FOOTER_METADATA.appName.toLowerCase(), WORDMARK_TAGLINE];
    case 'metaTable':
      return block.rows.flatMap(row => {
        const value = resolvePlain(row.value, data);
        return value ? [`${resolvePlain(row.key, data)}: ${value}`] : [];
      });
    default: {
      const _exhaustive: never = block;
      void _exhaustive;
      return [];
    }
  }
}

export function renderReceiptPlainText(
  layout: ReceiptLayout,
  data: RenderData,
  labels: ReceiptRenderLabels
): string {
  const renderedQrPayloads = collectRenderedQrPayloads(layout.blocks, data);
  return [
    ...layout.blocks.flatMap(block => renderBlockText(block, data, labels)),
    ...renderFiscalEvidenceText(data, renderedQrPayloads),
  ]
    .map(line => line.trim())
    .filter(Boolean)
    .join('\n');
}
