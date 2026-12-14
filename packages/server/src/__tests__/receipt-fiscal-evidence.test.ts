import { describe, expect, it } from 'vitest';
import type { SaleFiscalDocumentRow } from '../application/sales/sale-read.js';
import {
  buildEscPosBytes,
  buildSaleReceiptDocument,
} from '../services/peripherals/escpos/byte-builder.js';
import {
  buildPreviewData,
  localizeRenderFiscal,
  renderReceipt,
  renderReceiptPlainText,
} from '../services/receipt-renderer/index.js';
import { DEFAULT_RECEIPT_RENDER_LABELS } from '../services/receipt-renderer/labels.js';
import { toSaleReceiptFiscalDocuments } from '../trpc/routers/peripherals/helpers.js';
import type { ReceiptLayout } from '../trpc/schemas/receiptTemplates.js';

function makeFiscalRow(overrides: Partial<SaleFiscalDocumentRow> = {}): SaleFiscalDocumentRow {
  return {
    id: 'fd-1',
    source: 'sale',
    kind: 'FEV',
    cufe: 'a'.repeat(96),
    documentNumber: 'FEV0000000001',
    ordinaryDocumentNumber: null,
    contingencyType: null,
    status: 'accepted',
    maturity: 'certified',
    qrPayload: 'https://catalogo-vpfe.dian.gov.co/document/searchqr?documentkey=aaaa',
    xmlRef: null,
    resolution: 'DIAN 18764000001',
    emittedAt: '2026-12-14T10:00:00.000Z',
    countryCode: 'CO',
    ...overrides,
  };
}

function decodeAscii(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString('latin1');
}

/** Bytes of the receipt printed without a template, decoded as text. */
function directReceiptText(row: SaleFiscalDocumentRow): string {
  const directDoc = buildSaleReceiptDocument({
    header: { tenantName: 'Mi Tienda S.A.S.' },
    saleNumber: 'V-001',
    items: [{ name: 'Café', quantity: 1, unitPrice: 10000, total: 10000 }],
    subtotal: 10000,
    totalLabel: 'Total',
    total: 10000,
    formatCurrency: value => `$${value}`,
    fiscalDocuments: toSaleReceiptFiscalDocuments([row]),
  });
  return decodeAscii(buildEscPosBytes(directDoc, { paperWidth: '80mm', characterSet: 'cp858' }));
}

describe('fiscal receipt evidence parity (direct ESC/POS vs template)', () => {
  const layoutWithoutQr: ReceiptLayout = {
    paperWidth: '80mm',
    blocks: [
      { type: 'text', value: '{{company.name}}', style: 'title', align: 'center' },
      {
        type: 'text',
        value: '{{fiscal.identifierLabel}} {{fiscal.cufe}}',
        style: 'monospace',
        align: 'center',
      },
    ],
  };

  const layoutWithQr: ReceiptLayout = {
    paperWidth: '80mm',
    blocks: [
      { type: 'text', value: '{{company.name}}', style: 'title', align: 'center' },
      { type: 'qr', source: '{{fiscal.qrUrl}}', sizeMm: 25 },
      {
        type: 'text',
        value: '{{fiscal.identifierLabel}} {{fiscal.cufe}}',
        style: 'monospace',
        align: 'center',
      },
    ],
  };

  it('matches direct ESC/POS identifier labels (CUFE for FEV, CUDE for DEE and contingency 03) and QR payload on certified docs', () => {
    for (const [kind, contingencyType, expectedLabel] of [
      ['FEV', null, 'CUFE'],
      ['FEV', '04', 'CUFE'],
      ['FEV', '03', 'CUDE'],
      ['DEE', null, 'CUDE'],
    ] as const) {
      const row = makeFiscalRow({
        kind,
        contingencyType,
        documentNumber: `${kind}0000000001`,
      });

      const directText = directReceiptText(row);
      const localized = localizeRenderFiscal(row, 'es');
      const data = {
        ...buildPreviewData('fiscal_dee'),
        fiscal: localized,
        fiscalDocuments: [localized],
      };
      const rendered = renderReceipt(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS);
      const templateEscpos = decodeAscii(rendered.escpos);
      const plainText = renderReceiptPlainText(
        layoutWithoutQr,
        data,
        DEFAULT_RECEIPT_RENDER_LABELS
      );

      // Direct ESC/POS and template ESC/POS both carry the exact authority identifier label and legend.
      expect(directText).toContain(`${expectedLabel}:`);
      expect(directText.replace(/\n/g, '')).toContain(row.cufe);
      expect(directText).toContain('Verifique en DIAN');
      expect(directText).toContain(row.qrPayload!);

      expect(templateEscpos).toContain(`${expectedLabel}:`);
      expect(templateEscpos.replace(/\n/g, '')).toContain(row.cufe);
      expect(templateEscpos).toContain('Verifique en DIAN');
      expect(templateEscpos).toContain(row.qrPayload!);

      expect(rendered.html).toContain(`<span>${expectedLabel}</span>`);
      expect(rendered.html).toContain(`data-qr-source="${row.qrPayload}"`);
      expect(rendered.html).toContain('Verifique en DIAN');

      expect(plainText).toContain(`${expectedLabel}: ${row.cufe}`);
      expect(plainText).toContain(row.qrPayload!);
      expect(plainText).toContain('Verifique en DIAN');
    }
  });

  it('prints the mandatory QR when a fiscal_dee template omits the qr block, and deduplicates when it includes one', () => {
    const row = makeFiscalRow({ kind: 'DEE' });
    const localized = localizeRenderFiscal(row, 'es');
    const data = {
      ...buildPreviewData('fiscal_dee'),
      fiscal: localized,
      fiscalDocuments: [localized],
    };

    const withoutQr = renderReceipt(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS);
    const withQr = renderReceipt(layoutWithQr, data, DEFAULT_RECEIPT_RENDER_LABELS);

    const qrAttr = `data-qr-source="${row.qrPayload}"`;
    // Both layouts produce exactly one QR code in HTML (never 0, never 2).
    expect(withoutQr.html.split(qrAttr).length - 1).toBe(1);
    expect(withQr.html.split(qrAttr).length - 1).toBe(1);

    // Same deduplication invariant in ESC/POS bytes and plain text.
    expect(decodeAscii(withoutQr.escpos).split(row.qrPayload!).length - 1).toBe(1);
    expect(decodeAscii(withQr.escpos).split(row.qrPayload!).length - 1).toBe(1);
    const plainWithQr = renderReceiptPlainText(layoutWithQr, data, DEFAULT_RECEIPT_RENDER_LABELS);
    expect(plainWithQr.split(row.qrPayload!).length - 1).toBe(1);

    // The legend is mandatory evidence: it prints once, whoever printed the QR.
    for (const output of [
      withoutQr.html,
      withQr.html,
      decodeAscii(withoutQr.escpos),
      decodeAscii(withQr.escpos),
      plainWithQr,
    ]) {
      expect(output.split('Verifique en DIAN').length - 1).toBe(1);
    }
  });

  it('gives the appendix QR the same 25 mm as the template block, above the 20 mm DIAN asks for', () => {
    const localized = localizeRenderFiscal(makeFiscalRow(), 'es');
    const data = {
      ...buildPreviewData('fiscal_dee'),
      fiscal: localized,
      fiscalDocuments: [localized],
    };

    const { html } = renderReceipt(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS);
    expect(html).toMatch(/class="fiscal-evidence-qr"><div [^>]*style="width: 25mm; height: 25mm;"/);
  });

  it('keeps a hostile QR scheme and its legend out of the direct receipt and the appendix', () => {
    const row = makeFiscalRow({ qrPayload: 'javascript:alert(1)' });
    const direct = directReceiptText(row);
    expect(direct).not.toContain('javascript:');
    expect(direct).not.toContain('Verifique en DIAN');

    const localized = localizeRenderFiscal(row, 'es');
    const data = {
      ...buildPreviewData('fiscal_dee'),
      fiscal: localized,
      fiscalDocuments: [localized],
    };
    const rendered = renderReceipt(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS);

    expect(rendered.html).not.toContain('javascript:');
    expect(rendered.html).not.toContain('Verifique en DIAN');
    expect(decodeAscii(rendered.escpos)).not.toContain('javascript:');
    expect(
      renderReceiptPlainText(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS)
    ).not.toContain('javascript:');
  });

  it('uses 58mm QR moduleSize 4 and handles NC, MX, CL, and multi-document receipts', () => {
    const ncRow = makeFiscalRow({ kind: 'NC', documentNumber: 'NC0000000001' });
    const mxRow = makeFiscalRow({
      countryCode: 'MX',
      kind: 'FEV',
      documentNumber: 'CFDI-1',
      qrPayload: 'https://verificacfdi.facturaelectronica.sat.gob.mx/default.aspx?id=1',
    });
    const clRow = makeFiscalRow({
      countryCode: 'CL',
      kind: 'DEE',
      documentNumber: 'DTE-1',
      qrPayload: 'https://www4.sii.cl/consdcvinternetui/1',
    });

    const localizedDocs = [ncRow, mxRow, clRow].map(row => localizeRenderFiscal(row, 'es'));
    expect(localizedDocs[0]!.identifierLabel).toBe('CUDE');
    expect(localizedDocs[1]!.identifierLabel).toBe('Folio fiscal UUID');
    expect(localizedDocs[1]!.verificationLegend).toBe('Verifique en SAT');
    expect(localizedDocs[2]!.identifierLabel).toBe('TED');
    expect(localizedDocs[2]!.verificationLegend).toBe('Verifique en SII');

    const layout58: ReceiptLayout = {
      paperWidth: '58mm',
      blocks: [{ type: 'text', value: '{{company.name}}' }],
    };
    const rendered = renderReceipt(
      layout58,
      {
        ...buildPreviewData('fiscal_dee'),
        fiscal: localizedDocs[0]!,
        fiscalDocuments: localizedDocs,
      },
      DEFAULT_RECEIPT_RENDER_LABELS
    );
    // GS ( k pL=3 pH=0 cn=49 fn=67 n=4 (moduleSize 4 for 58mm paper)
    const moduleSize4Seq = Buffer.from([0x1d, 0x28, 0x6b, 0x03, 0x00, 0x31, 0x43, 0x04]);
    expect(Buffer.from(rendered.escpos).includes(moduleSize4Seq)).toBe(true);
    expect(rendered.html).toContain('Verifique en DIAN');
    expect(rendered.html).toContain('Verifique en SAT');
    expect(rendered.html).toContain('Verifique en SII');
  });

  it('keeps local identifier label and non-transmitted notice (with no QR) for draft documents', () => {
    const draftRow = makeFiscalRow({
      kind: 'FEV',
      maturity: 'draft',
      qrPayload: 'https://catalogo-vpfe.dian.gov.co/should-not-print',
    });
    const localized = localizeRenderFiscal(draftRow, 'es');
    const data = {
      ...buildPreviewData('fiscal_dee'),
      fiscal: localized,
      fiscalDocuments: [localized],
    };

    const rendered = renderReceipt(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS);
    const plain = renderReceiptPlainText(layoutWithoutQr, data, DEFAULT_RECEIPT_RENDER_LABELS);

    expect(localized.identifierLabel).toBe('Identificador fiscal local');
    expect(localized.qrUrl).toBeNull();
    expect(rendered.html).toContain('Identificador fiscal local');
    expect(rendered.html).toContain('no se transmitió a DIAN');
    expect(rendered.html).not.toContain('should-not-print');
    expect(rendered.html).not.toContain('Verifique en DIAN');
    expect(plain).toContain('Identificador fiscal local');
    expect(plain).not.toContain('should-not-print');
  });
});
