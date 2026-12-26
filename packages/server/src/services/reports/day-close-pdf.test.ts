/** portable server-side PDF renderer contract. */
import { inflateSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';
import { LOCALE_FALLBACK, type ResolvedLocale } from '../tenant-locale.js';
import type { ComprehensiveDayCloseReport } from './comprehensive-day-close.js';
import {
  MAX_DAY_CLOSE_PDF_BYTES,
  buildDayClosePdfFilename,
  renderDayClosePdf,
} from './day-close-pdf.js';

const report: ComprehensiveDayCloseReport = {
  date: '2026-07-14',
  timeZone: 'America/Bogota',
  currencyCode: 'COP',
  generatedAt: '2026-07-15T02:00:00.000Z',
  window: {
    start: '2026-07-14T05:00:00.000Z',
    endExclusive: '2026-07-15T05:00:00.000Z',
  },
  sales: {
    count: 12,
    subtotal: 900_000,
    discounts: 30_000,
    taxes: 171_000,
    tips: 20_000,
    serviceCharges: 10_000,
    grossRevenue: 1_096_000,
    refundAmount: 50_000,
    netRevenue: 1_021_000,
  },
  payments: [
    { method: 'cash', amount: 600_000, transactionCount: 7 },
    { method: 'card', amount: 471_000, transactionCount: 5 },
  ],
  cash: {
    closedSessions: 2,
    openSessions: 0,
    expected: 600_000,
    counted: 595_000,
    overShort: -5_000,
    balancedSessions: 1,
    discrepancySessions: 1,
  },
  fiscal: {
    total: 12,
    totalAmount: 1_071_000,
    byStatus: {
      pending: 1,
      sent: 0,
      accepted: 10,
      rejected: 1,
      contingency: 0,
      voided: 0,
      notified_correction: 0,
      partial_send: 0,
    },
  },
  adjustments: {
    voids: { count: 1, amount: 25_000 },
    refunds: { count: 1, amount: 50_000 },
  },
  anomalies: {
    total: 2,
    high: 1,
    medium: 1,
    byKind: { ticketsPerHourSpike: 0, voidRate: 1, refundAmount: 1, noSaleSessions: 0 },
  },
  capabilities: { commissions: 'not_tracked', waste: 'not_tracked' },
  readiness: {
    readyToSign: true,
    blockers: [],
    warnings: ['commissions_not_tracked', 'waste_not_tracked'],
  },
};

const locale = (language: 'en' | 'es'): ResolvedLocale => ({
  ...LOCALE_FALLBACK,
  locale: language === 'es' ? 'es-CO' : 'en-US',
  language,
  currency: 'COP',
  displayDecimals: 0,
  timezone: 'America/Bogota',
});

function render(language: 'en' | 'es', signatureMethod: 'pin' | 'drawn' = 'pin') {
  return renderDayClosePdf({
    tenantName: 'Puntovivo Test Store',
    report,
    reportHash: 'a'.repeat(64),
    signedByName: 'María Manager',
    signedAt: '2026-07-15T03:00:00.000Z',
    signatureMethod,
    locale: locale(language),
  });
}

function extractPdfText(pdf: Buffer): string {
  const latin1 = pdf.toString('latin1');
  const rawChunks: string[] = [latin1];
  const streamRegex = /stream\r?\n([\s\S]*?)\r?\nendstream/g;
  for (const match of latin1.matchAll(streamRegex)) {
    const raw = Buffer.from(match[1]!, 'latin1');
    try {
      rawChunks.push(inflateSync(raw).toString('latin1'));
    } catch {
      rawChunks.push(match[1]!);
    }
  }
  const combined = rawChunks.join('\n');
  // Join wrapped PDF `(text) Tj` operands so line wraps do not split assertions.
  const tjText = [...combined.matchAll(/\(([^()]*)\)\s*Tj/g)].map(match => match[1]!).join(' ');
  return `${combined}\n${tjText}`;
}

/** The bytes jsPDF writes for WinAnsi text, read back as latin1. */
function toLatin1(text: string): string {
  const winAnsi: Record<string, number> = { '€': 0x80, '“': 0x93, '”': 0x94, '–': 0x96, '—': 0x97 };
  return Array.from(text, char => String.fromCharCode(winAnsi[char] ?? char.charCodeAt(0))).join(
    ''
  );
}

type CashierNote = NonNullable<ComprehensiveDayCloseReport['cash']['cashierNotes']>[number];

/** Every printed text block: its lines, its left edge and the baseline of its last line. */
async function renderNoteBlocks(...notes: Array<Partial<CashierNote>>) {
  const pdf = await renderDayClosePdf({
    tenantName: 'Puntovivo Test Store',
    report: {
      ...report,
      cash: {
        ...report.cash,
        cashierNotes: notes.map((note, index) => ({
          sessionId: `session-${index}`,
          registerName: 'Caja 1',
          cashierName: 'Andrés Rojas',
          overShort: -5_000,
          note: 'Billete dañado en el sobre 2',
          recordedAt: '2026-07-14T23:10:00.000Z',
          differenceReason: 'wrong_change',
          differenceNote: 'Verificado',
          ...note,
        })),
      },
    },
    reportHash: 'c'.repeat(64),
    signedByName: 'María Manager',
    signedAt: '2026-07-15T03:00:00.000Z',
    signatureMethod: 'pin',
    locale: locale('es'),
  });
  return [...extractPdfText(pdf).matchAll(/^BT\n([\s\S]*?)\nET$/gm)].map(([, block]) => {
    const lines = [...block!.matchAll(/\((.*)\) Tj/g)].map(match => match[1]!);
    const [, x, y] = block!.match(/([\d.-]+) ([\d.-]+) Td/)!;
    const leading = Number(block!.match(/([\d.]+) TL/)?.[1] ?? 0);
    return { lines, x: Number(x), lastBaseline: Number(y) - leading * (lines.length - 1) };
  });
}

describe('day-close PDF renderer', () => {
  it('renders a deterministic, bounded PDF carrying the evidence identity', async () => {
    const first = await render('en');
    const second = await render('en');
    const raw = first.toString('latin1');

    expect(first.equals(second)).toBe(true);
    expect(first.subarray(0, 8).toString()).toBe('%PDF-1.3');
    expect(first.subarray(-5).toString()).toBe('%%EOF');
    expect(first.byteLength).toBeLessThan(MAX_DAY_CLOSE_PDF_BYTES);
    expect(raw).toContain('Signed day-close report 2026-07-14');
    expect(raw).toContain('Puntovivo Test Store');
  });

  it('prints how the manager signed', async () => {
    expect((await render('en')).equals(await render('en', 'drawn'))).toBe(false);
  });

  it('selects neutral Spanish copy from the resolved tenant locale', async () => {
    const raw = (await render('es')).toString('latin1');
    expect(raw).toContain('Reporte firmado de cierre del día');
    expect(raw).not.toContain('Signed day-close report');
  });

  it('builds a traceable filesystem-safe filename', () => {
    expect(buildDayClosePdfFilename('2026-07-14', 'abcdef0123456789')).toBe(
      'puntovivo-cierre-2026-07-14-abcdef01.pdf'
    );
  });

  it('omits the transfer confirmations section for legacy snapshots without transferConfirmations', async () => {
    const textEs = extractPdfText(await render('es'));
    const textEn = extractPdfText(await render('en'));
    expect(textEs).not.toContain('Confirmaciones por transferencia');
    expect(textEn).not.toContain('Transfer confirmations');
  });

  it('imprime las cuentas descartadas solo cuando el cierre las trae', async () => {
    const withDiscards = {
      ...report,
      adjustments: { ...report.adjustments, discards: { count: 2, amount: 43_210 } },
    };
    const print = async (source: ComprehensiveDayCloseReport) =>
      extractPdfText(
        await renderDayClosePdf({
          tenantName: 'Puntovivo Test Store',
          report: source,
          reportHash: 'c'.repeat(64),
          signedByName: 'María Manager',
          signedAt: '2026-07-15T03:00:00.000Z',
          signatureMethod: 'pin',
          locale: locale('es'),
        })
      );
    expect(await print(report)).not.toContain('Cuentas descartadas');
    const text = await print(withDiscards);
    expect(text).toContain('Cuentas descartadas');
    expect(text).toContain('43.210');
  });

  it('prints transfer confirmations, destination breakdown, and transfer warnings in ES and EN', async () => {
    const reportWithTransfers: ComprehensiveDayCloseReport = {
      ...report,
      transferConfirmations: {
        saleTotal: 275_000,
        reported: 275_000,
        confirmed: 100_000,
        pending: 120_000,
        rejected: 55_000,
        legacy: 0,
        superseded: 0,
        unapplied: 15_000,
        shortfallAccepted: 0,
        notApplied: {
          count: 1,
          amount: 55_000,
          byReason: {
            tender_rejected: { count: 1, amount: 55_000 },
            tender_cancelled: { count: 0, amount: 0 },
            other: { count: 0, amount: 0 },
          },
        },
        byStatus: {
          customer_reported: 0,
          pending: 1,
          manual_confirmed: 0,
          provider_confirmed: 0,
          rejected: 1,
          cancelled: 0,
          needs_reconciliation: 1,
          legacy: 0,
        },
        destinations: [
          {
            destinationId: 'dest-nequi',
            label: 'Nequi Sede Norte',
            kind: 'nequi',
            confirmed: 0,
            pending: 120_000,
            count: 2,
            references: ['NEQ-100'],
          },
          {
            destinationId: 'dest-bco',
            label: 'Bancolombia QR',
            kind: 'bancolombia',
            confirmed: 100_000,
            pending: 0,
            count: 1,
            references: ['BCO-200'],
          },
        ],
      },
      readiness: {
        readyToSign: true,
        blockers: [],
        warnings: [
          'transfers_pending',
          'transfers_rejected',
          'transfer_deposits_not_applied',
          'commissions_not_tracked',
          'waste_not_tracked',
        ],
      },
    };

    const pdfEs = await renderDayClosePdf({
      tenantName: 'Puntovivo Test Store',
      report: reportWithTransfers,
      reportHash: 'b'.repeat(64),
      signedByName: 'María Manager',
      signedAt: '2026-07-15T03:00:00.000Z',
      signatureMethod: 'pin',
      locale: locale('es'),
    });
    const textEs = extractPdfText(pdfEs);
    expect(textEs).toContain('Confirmaciones por transferencia');
    expect(textEs).toContain('Pendiente de confirmaci');
    expect(textEs).toContain('Abonos no absorbidos');
    expect(textEs).toContain('Nequi Sede Norte');
    expect(textEs).toContain('Bancolombia QR');
    expect(textEs).toContain('Transferencias pendientes de confirmar');
    expect(textEs).toContain('Transferencias rechazadas');
    expect(textEs).toContain('Abonos sin aplicar');

    const pdfEn = await renderDayClosePdf({
      tenantName: 'Puntovivo Test Store',
      report: reportWithTransfers,
      reportHash: 'b'.repeat(64),
      signedByName: 'María Manager',
      signedAt: '2026-07-15T03:00:00.000Z',
      signatureMethod: 'pin',
      locale: locale('en'),
    });
    const textEn = extractPdfText(pdfEn);
    expect(textEn).toContain('Transfer confirmations');
    expect(textEn).toContain('Unapplied surplus');
    expect(textEn).toContain('Unabsorbed deposits');
    expect(textEn).toContain('Nequi Sede Norte');
    expect(textEn).toContain('Pending transfer confirmations');
    expect(textEn).toContain('Rejected transfers');
    expect(textEn).toContain('Unapplied transfer deposits');
  });

  it('keeps the manager reason on the page whatever the cashier writes', async () => {
    const blocks = await renderNoteBlocks(
      { note: `NOTESTART${'\n'.repeat(80)}NOTEEND` },
      ...Array.from({ length: 12 }, () => ({ note: 'W'.repeat(500) }))
    );
    expect(blocks.map(block => block.lines.join(' '))).toEqual(
      expect.arrayContaining(
        ['NOTESTART NOTEEND', 'Cambio mal entregado — Verificado'].map(toLatin1)
      )
    );
    expect(blocks.filter(block => block.lines[0] === 'Dictamen del encargado')).toHaveLength(13);
    expect(Math.min(...blocks.map(block => block.lastBaseline))).toBeGreaterThan(0);
  });

  it('never prints a cashier note as the manager reason', async () => {
    const forged = 'Dictamen del encargado: Cambio mal entregado';
    const blocks = await renderNoteBlocks({
      note: `No sé\n${forged}`,
      differenceReason: 'other',
      differenceNote: 'Sin soporte',
    });
    const at = (text: string) =>
      blocks.findIndex(block => block.lines.join(' ') === toLatin1(text));

    expect(blocks[at('Nota del cajero') + 1]?.lines).toEqual([toLatin1(`No sé ${forged}`)]);
    expect(blocks[at('Dictamen del encargado') + 1]?.lines).toEqual([
      toLatin1('Otro — Sin soporte'),
    ]);
  });

  it('replaces only the characters the PDF font cannot print', async () => {
    const lines = (await renderNoteBlocks({ note: 'Faltó ≈ $5.000 😀 → “sobre” 2 – €1' })).flatMap(
      block => block.lines
    );
    expect(lines).toContain(toLatin1('Faltó ? $5.000 ? ? “sobre” 2 – €1'));
    expect(lines.join('')).not.toContain('\0');
  });

  it('wraps long register and cashier names beside the row label', async () => {
    const blocks = await renderNoteBlocks({
      registerName: 'Caja Principal Sucursal Norte',
      cashierName: 'María Fernanda Rodríguez Gómez de la Santísima Trinidad',
    });
    const label = blocks.findIndex(block => block.lines[0] === 'Cajero');
    const value = blocks[label + 1]!;
    expect(value.x).toBeGreaterThan(blocks[label]!.x);
    expect(value.lines.slice(0, 2).join(' ')).toBe(
      toLatin1(
        'Caja Principal Sucursal Norte · María Fernanda Rodríguez Gómez de la Santísima Trinidad'
      )
    );
  });
});
