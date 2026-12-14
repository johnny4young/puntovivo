/**
 * Receipt renderer ESC/POS byte builders + block renderer.
 *
 * Text fields wrap to the configured character columns without truncating
 * receipt evidence. Interpolated text cannot emit control commands; binary
 * QR/barcode commands remain owned by their dedicated encoders.
 *
 * @module services/receipt-renderer/escpos
 */
import type { ReceiptBlock, ReceiptLayout } from '../../trpc/schemas/receiptTemplates.js';
import { encodeCode128EscposBytes } from '../barcode128-encoder.js';
import { encodeQrEscposBytes } from '../qr-encoder.js';
import {
  encodeForCharset,
  wrapToColumns,
  type EscPosCharset,
} from '../peripherals/escpos/byte-builder.js';
import type { ReceiptRenderLabels, RenderData } from './types.js';
import { APP_FOOTER_METADATA, WORDMARK_TAGLINE } from './labels.js';
import { resolvePlain } from './escape-resolve.js';
import {
  formatItemCell,
  itemColumnLabel,
  formatReceiptAmount,
  formatWholeCount,
  tenderMethodLabel,
  totalsRows,
} from './format-helpers.js';
import { safeResolvedScannerSource, safeScannerValue } from './scanner-urls.js';

export const ESC = 0x1b;
const GS = 0x1d;
export const LF = 0x0a;

function bytesFromString(value: string, characterSet?: EscPosCharset): number[] {
  // Interpolated text must not become printer commands. Commands are emitted
  // only by the byte builders, never by product/customer/template strings.
  value = Array.from(value, character => {
    const code = character.charCodeAt(0);
    return (code < 32 && code !== LF) || code === 127 || character === '\u00a0' ? ' ' : character;
  }).join('');
  if (characterSet) {
    return Array.from(encodeForCharset(value, characterSet));
  }
  const out: number[] = [];
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    out.push(code < 128 ? code : 0x3f); // non-ASCII collapses to '?'
  }
  return out;
}

function textLines(value: string, cols: number, characterSet?: EscPosCharset): number[] {
  // Lines that already fit keep their column padding; only overflow is re-wrapped.
  return value
    .split('\n')
    .flatMap(line => (line.length <= cols ? [line] : wrapToColumns(line, cols)))
    .flatMap(line => [...bytesFromString(line, characterSet), LF]);
}

const CHARSET_CODES: Record<EscPosCharset, number> = {
  cp437: 0,
  cp850: 2,
  cp858: 19,
  pc858_euro: 19,
};

export function escposCharsetSelect(characterSet: EscPosCharset): number[] {
  return [ESC, 0x74, CHARSET_CODES[characterSet]];
}

function escposAlign(align: string | undefined): number[] {
  // ESC a n — 0=left, 1=center, 2=right
  const n = align === 'center' ? 1 : align === 'right' ? 2 : 0;
  return [ESC, 0x61, n];
}

function escposBoldOn(): number[] {
  return [ESC, 0x45, 0x01];
}
function escposBoldOff(): number[] {
  return [ESC, 0x45, 0x00];
}
export function escposCut(): number[] {
  return [GS, 0x56, 0x00];
}
function escposLine(): number[] {
  return [LF];
}

export function renderFiscalEvidenceEscPos(
  data: RenderData,
  characterSet?: EscPosCharset,
  paperWidthChars = 48,
  renderedQrPayloads: ReadonlySet<string> = new Set()
): number[] {
  const documents = data.fiscalDocuments ?? (data.fiscal ? [data.fiscal] : []);
  if (documents.length === 0) return [];

  const emittedQrPayloads = new Set(renderedQrPayloads);
  const out: number[] = [...escposAlign('left')];
  for (const document of documents) {
    const evidenceLabels = document.evidenceLabels ?? {
      document: 'Document',
      status: 'Status',
      maturity: 'Maturity',
      resolution: 'Resolution',
      identifier: document.identifierLabel ?? 'Fiscal identifier',
    };
    out.push(...bytesFromString('-'.repeat(24), characterSet), ...escposLine());
    for (const [label, value] of [
      [evidenceLabels.document, document.documentNumber],
      [evidenceLabels.status, document.statusLabel],
      [evidenceLabels.maturity, document.maturityLabel],
      [evidenceLabels.resolution, document.resolution],
      [evidenceLabels.identifier, document.cufe],
    ] as const) {
      if (!value) continue;
      out.push(...textLines(`${label}: ${value}`, paperWidthChars, characterSet));
    }
    if (document.nonCertifiedNotice) {
      out.push(...escposBoldOn());
      out.push(...textLines(document.nonCertifiedNotice, paperWidthChars, characterSet));
      out.push(...escposBoldOff());
    } else if (document.maturity === 'certified' && document.qrUrl) {
      const safeQr = safeScannerValue(document.qrUrl).trim();
      if (safeQr) {
        if (!emittedQrPayloads.has(safeQr)) {
          emittedQrPayloads.add(safeQr);
          const qrBytes = encodeQrEscposBytes(safeQr, {
            moduleSize: paperWidthChars <= 32 ? 4 : 6,
          });
          if (qrBytes) {
            out.push(...escposAlign('center'), ...qrBytes, ...escposLine());
          } else {
            out.push(
              ...escposAlign('center'),
              ...bytesFromString(`[QR: ${safeQr}]`, characterSet),
              ...escposLine()
            );
          }
          if (document.verificationLegend) {
            out.push(
              ...escposAlign('center'),
              ...textLines(document.verificationLegend, paperWidthChars, characterSet)
            );
          }
          out.push(...escposAlign('left'));
        }
      }
    }
  }
  return out;
}

export function renderBlockEscPos(
  block: ReceiptBlock,
  data: RenderData,
  paperWidthChars: number,
  labels: ReceiptRenderLabels,
  characterSet?: EscPosCharset
): number[] {
  switch (block.type) {
    case 'text': {
      const text = resolvePlain(block.value, data);
      const out: number[] = [];
      out.push(...escposAlign(block.align));
      const bold = block.bold || block.style === 'title' || block.style === 'subtitle';
      if (bold) out.push(...escposBoldOn());
      out.push(...textLines(text, paperWidthChars, characterSet));
      if (bold) out.push(...escposBoldOff());
      return out;
    }
    case 'logo': {
      // Logo emission requires raster mode bytes the upstream driver in
      // Iter 4 will supply (the renderer cannot decode the PNG without
      // a binary dependency). For now the logo space prints a blank
      // line so the layout cadence matches HTML preview.
      return [...escposLine()];
    }
    case 'itemsTable': {
      const out: number[] = [];
      out.push(...escposAlign('left'));
      for (const item of data.sale.items) {
        // Thermal receipts have too few columns for a full name plus several
        // monetary values. Preserve configured fields and complete evidence
        // as labelled lines instead of silently slicing names or amounts.
        for (const column of block.columns) {
          const value = formatItemCell(column, item, data.locale);
          const line = column === 'name' ? value : `${itemColumnLabel(column, labels)}: ${value}`;
          out.push(...textLines(line, paperWidthChars, characterSet));
        }
        // The rule that priced the line, beneath the line. A discounted total
        // on its own is not evidence of which promotion produced it, and a
        // reprint after the rule changes must still show the frozen one.
        for (const promotion of item.promotions ?? []) {
          const amount = formatReceiptAmount(promotion.discountAmount, data.locale);
          out.push(
            ...textLines(
              `${promotion.name} (v${promotion.version}) -${amount}`,
              paperWidthChars,
              characterSet
            )
          );
        }
      }
      return out;
    }
    case 'totalsBlock': {
      const out: number[] = [];
      out.push(...escposAlign('right'));
      for (const row of totalsRows(block.show, data, labels)) {
        const value = formatReceiptAmount(row.value, data.locale);
        const padded = `${row.label}: ${value}`;
        out.push(...textLines(padded, paperWidthChars, characterSet));
      }
      return out;
    }
    case 'tendersTable': {
      const out: number[] = [];
      out.push(...escposAlign('left'));
      for (const tender of data.sale.tenders) {
        // A loyalty tender carries the point count beside its money: the
        // amount alone does not say how many points were spent.
        const methodLabel = tender.points
          ? `${tenderMethodLabel(tender.method, labels)} ${formatWholeCount(tender.points)}${labels.tendersTable.points}`
          : tenderMethodLabel(tender.method, labels);
        out.push(
          ...textLines(
            `${methodLabel.padEnd(14)} ${formatReceiptAmount(tender.amount, data.locale).padStart(10)}`,
            paperWidthChars,
            characterSet
          )
        );
        if (tender.reference) {
          out.push(
            ...textLines(
              `${labels.tendersTable.reference}: ${tender.reference}`,
              paperWidthChars,
              characterSet
            )
          );
        }
      }
      if (block.showChange && data.sale.cashReceived != null) {
        out.push(
          ...textLines(
            `${labels.tendersTable.received ?? labels.tendersTable.amount}: ${formatReceiptAmount(data.sale.cashReceived, data.locale)}`,
            paperWidthChars,
            characterSet
          )
        );
      }
      if (block.showChange && data.sale.changeDue && data.sale.changeDue > 0) {
        out.push(
          ...textLines(
            `${labels.tendersTable.change.padEnd(8)} ${formatReceiptAmount(data.sale.changeDue, data.locale).padStart(10)}`,
            paperWidthChars,
            characterSet
          )
        );
      }
      return out;
    }
    case 'qr': {
      // emit the real Epson Standard Mode `GS ( k` QR
      // sequence so the printed code scans. Falls through to a
      // placeholder line when the source is empty or the encoder
      // rejects the payload (too long for the chosen EC level) — the
      // receipt stays printable instead of throwing mid-flush. Same
      // scheme guard as the HTML branch keeps hostile resolved values
      // (`javascript:`, `data:`, …) off the printer.
      const resolved = safeResolvedScannerSource(block.source, data);
      const qrBytes = encodeQrEscposBytes(resolved, {
        moduleSize: paperWidthChars <= 32 ? 4 : 6,
      });
      if (qrBytes) {
        return [...escposAlign('center'), ...qrBytes, ...escposLine(), ...escposAlign('left')];
      }
      return [
        ...escposAlign('center'),
        ...bytesFromString(resolved ? `[QR: ${resolved}]` : '', characterSet),
        ...escposLine(),
        ...escposAlign('left'),
      ];
    }
    case 'separator': {
      const char = block.char ?? '-';
      return [
        ...escposAlign('left'),
        ...bytesFromString(char.repeat(paperWidthChars), characterSet),
        ...escposLine(),
      ];
    }
    case 'barcode128': {
      const resolved = safeResolvedScannerSource(block.source, data);
      const barcodeBytes = encodeCode128EscposBytes(resolved, {
        heightDots: (block.heightMm ?? 12) * 8,
        maxWidthDots: paperWidthChars <= 32 ? 384 : 576,
      });
      if (barcodeBytes) {
        return [...escposAlign('center'), ...barcodeBytes, ...escposLine(), ...escposAlign('left')];
      }
      return [
        ...escposAlign('center'),
        ...bytesFromString(resolved ? `[BC: ${resolved}]` : '', characterSet),
        ...escposLine(),
        ...escposAlign('left'),
      ];
    }
    case 'appFooter': {
      // pass 1 (item #5) — 3 centered lines of Puntovivo branding.
      if (block.show === false) return [];
      const { appName, appUrl, appSupport } = APP_FOOTER_METADATA;
      const out: number[] = [...escposAlign(block.align ?? 'center')];
      for (const line of [appName, appUrl, appSupport]) {
        out.push(...bytesFromString(line, characterSet));
        out.push(...escposLine());
      }
      return out;
    }
    case 'wordmark': {
      // centered brand lockup. ESC/POS lacks the
      // mixed-weight typography the HTML preview ships, so the wordmark
      // collapses to a bold lowercase `puntovivo` line plus the handoff
      // tagline on the printed strip.
      if (block.show === false) return [];
      const out: number[] = [
        ...escposAlign(block.align ?? 'center'),
        ...escposBoldOn(),
        ...bytesFromString(APP_FOOTER_METADATA.appName.toLowerCase(), characterSet),
        ...escposBoldOff(),
        ...escposLine(),
        ...bytesFromString(WORDMARK_TAGLINE, characterSet),
        ...escposLine(),
      ];
      return out;
    }
    case 'metaTable': {
      // render each `{key, value}` row as a left-padded label
      // and a right-aligned interpolated value so the strip stays
      // readable on 32/48-char paper. Empty resolved values drop the
      // row entirely.
      const out: number[] = [...escposAlign('left')];
      for (const row of block.rows) {
        const resolvedValue = resolvePlain(row.value, data);
        if (!resolvedValue) continue;
        const resolvedKey = resolvePlain(row.key, data);
        const gap = Math.max(1, paperWidthChars - resolvedKey.length - resolvedValue.length);
        const line = `${resolvedKey}${' '.repeat(gap)}${resolvedValue}`;
        if (line.length <= paperWidthChars) {
          out.push(...bytesFromString(line, characterSet), LF);
        } else {
          out.push(...textLines(`${resolvedKey}: ${resolvedValue}`, paperWidthChars, characterSet));
        }
      }
      return out;
    }
    default: {
      const _exhaustive: never = block;
      void _exhaustive;
      return [];
    }
  }
}

export function paperWidthCharsFor(width: ReceiptLayout['paperWidth']): number {
  switch (width) {
    case '58mm':
      return 32;
    case '80mm':
      return 48;
    case 'letter':
    case 'a4':
      return 80;
    default:
      return 48;
  }
}
