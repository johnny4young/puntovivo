/**
 * Column-contract + balance tests for the accountant hand-off
 * builders. These pin what an accountant's importer actually sees, so
 * a refactor cannot silently reorder or drop a template column.
 */

import { describe, expect, it } from 'vitest';
import {
  buildGenericVoucherRows,
  buildJournalEntries as buildJournalEntriesWithAccounts,
  buildSiigoInvoiceRows,
  chunkSiigoRows,
  countInvoiceExportExclusions,
  findSiigoConsecutiveCollisions,
  siigoConsecutive,
  summarizeAccountingVouchers,
  SIIGO_INVOICE_COLUMNS,
  SIIGO_MAX_ROWS_PER_FILE,
  type AccountingVoucher,
  type AccountingPucAccounts,
} from './accountingExportFormats';

const TEST_PUC_ACCOUNTS: AccountingPucAccounts = {
  paymentMethods: {
    cash: '110505',
    card: '111005',
    transfer: '111005',
    credit: '130505',
    other: '110505',
  },
  income: '413595',
  iva: '240802',
  inc: '246205',
  tips: '238095',
  receivable: '130505',
  storeCredit: '280505',
  loyalty: '280505',
  refunds: '417595',
  rounding: '429581',
  transferShortfall: '539595',
  transferSurplus: '429505',
};

function buildJournalEntries(vouchers: AccountingVoucher[]) {
  return buildJournalEntriesWithAccounts(vouchers, TEST_PUC_ACCOUNTS);
}

function makeVoucher(overrides: Partial<AccountingVoucher> = {}): AccountingVoucher {
  return {
    kind: 'sale',
    eventId: 'sale-event-123',
    saleNumber: 'VTA-N-000123',
    createdAt: '2026-07-15T14:30:00.000Z',
    localDate: '2026-07-15',
    siteNameSnapshot: 'Sede Norte',
    customerNameSnapshot: 'Panadería La Espiga',
    customerTaxIdSnapshot: '900123456',
    currencyCode: 'COP',
    subtotal: 100,
    discountAmount: 0,
    taxAmount: 27,
    tipAmount: 0,
    serviceChargeAmount: 0,
    total: 127,
    ivaAmount: 19,
    incAmount: 8,
    lines: [
      {
        productNameSnapshot: 'Pan francés',
        productSkuSnapshot: 'PAN-001',
        quantity: 2,
        unitPrice: 50,
        discount: 0,
        taxRate: 19,
        taxKind: 'iva',
        taxAmount: 19,
        total: 119,
      },
      {
        productNameSnapshot: 'Almuerzo del día',
        productSkuSnapshot: 'ALM-001',
        quantity: 1,
        unitPrice: 100,
        discount: 0,
        taxRate: 8,
        taxKind: 'inc',
        taxAmount: 8,
        total: 108,
      },
    ],
    payments: [
      { method: 'cash', amount: 100 },
      { method: 'card', amount: 27 },
    ],
    fiscalDocumentNumber: 'SETP-990000001',
    fiscalCufe: 'abc123',
    fiscalStatus: 'accepted',
    refundAmount: 0,
    taxReconciled: true,
    paymentReconciled: true,
    ...overrides,
  } as AccountingVoucher;
}

describe('Siigo invoice rows', () => {
  it('emits the 31 documented template columns in order', () => {
    // The count is the contract: the page maps one CSV column per
    // entry, so a drift here changes what Siigo receives.
    expect(SIIGO_INVOICE_COLUMNS).toHaveLength(31);
    expect(SIIGO_INVOICE_COLUMNS[0]).toBe('Tipo de comprobante');
    expect(SIIGO_INVOICE_COLUMNS[1]).toBe('Consecutivo');
    expect(SIIGO_INVOICE_COLUMNS[5]).toBe('Fecha de elaboración');
    expect(SIIGO_INVOICE_COLUMNS[SIIGO_INVOICE_COLUMNS.length - 1]).toBe('Observaciones');
  });

  it('produces one row per sale line with the documented cell layout', () => {
    const rows = buildSiigoInvoiceRows([makeVoucher()]);
    expect(rows).toHaveLength(2);
    const [first] = rows;
    expect(first!.cells).toHaveLength(SIIGO_INVOICE_COLUMNS.length);
    // Consecutivo is digits-only (Siigo rejects prefixed values).
    expect(first!.cells[1]).toBe('123');
    expect(first!.cells[2]).toBe('900123456');
    // Dated from the tenant-local day the server resolved.
    expect(first!.cells[5]).toBe('15/07/2026');
    expect(first!.cells[13]).toBe('PAN-001');
    expect(first!.cells[14]).toBe('Pan francés');
    expect(first!.cells[17]).toBe('2');
    expect(first!.cells[18]).toBe('50');
    // Company-specific codes stay blank rather than guessed.
    expect(first!.cells[0]).toBe('');
    expect(first!.cells[22]).toBe('');
    expect(first!.cells[27]).toBe('');
    // Valor forma de pago is a per-row allocation: first row carries
    // the tender, continuation rows are blank (repeating it would
    // register the payment once per line).
    expect(first!.cells[28]).toBe('127');
    expect(rows[1]!.cells[28]).toBe('');
    expect(first!.cells[30]).toContain('VTA-N-000123');
  });

  it('falls back to the consumidor final id when the sale has no customer', () => {
    const rows = buildSiigoInvoiceRows([makeVoucher({ customerTaxIdSnapshot: null })]);
    expect(rows[0]!.cells[2]).toBe('222222222222');
  });

  it('leaves the currency blank for COP and names it otherwise', () => {
    expect(buildSiigoInvoiceRows([makeVoucher()])[0]!.cells[6]).toBe('');
    expect(buildSiigoInvoiceRows([makeVoucher({ currencyCode: 'USD' })])[0]!.cells[6]).toBe('USD');
  });

  it('chunks past the 500-row limit without splitting an invoice', () => {
    // 200 sales x 3 lines = 600 rows: the split must land on an
    // invoice boundary, never mid-invoice.
    const vouchers = Array.from({ length: 200 }, (_, index) =>
      makeVoucher({
        saleNumber: `VTA-${String(index + 1).padStart(6, '0')}`,
        lines: [makeVoucher().lines[0]!, makeVoucher().lines[1]!, makeVoucher().lines[0]!],
      })
    );
    const chunks = chunkSiigoRows(buildSiigoInvoiceRows(vouchers));
    expect(chunks.length).toBeGreaterThan(1);
    for (const chunk of chunks) {
      // Hard cap: Siigo rejects an over-limit file outright.
      expect(chunk.length).toBeLessThanOrEqual(SIIGO_MAX_ROWS_PER_FILE);
    }
    const consecutivesPerChunk = chunks.map(chunk => new Set(chunk.map(row => row.cells[1] ?? '')));
    const seen = new Set<string>();
    for (const set of consecutivesPerChunk) {
      for (const consecutive of set) {
        expect(seen.has(consecutive)).toBe(false);
        seen.add(consecutive);
      }
    }
  });
});

describe('oversized single invoice', () => {
  it('splits one invoice past the limit rather than emitting a rejected file', () => {
    const line = makeVoucher().lines[0]!;
    const rows = chunkSiigoRows(
      buildSiigoInvoiceRows([makeVoucher({ lines: Array.from({ length: 620 }, () => line) })])
    );
    expect(rows.length).toBe(2);
    expect(rows[0]!.length).toBe(SIIGO_MAX_ROWS_PER_FILE);
    expect(rows[1]!.length).toBe(120);
  });
});

describe('journal entries', () => {
  it('uses an explicitly configured account map', () => {
    const rows = buildJournalEntriesWithAccounts([makeVoucher()], {
      ...TEST_PUC_ACCOUNTS,
      paymentMethods: { ...TEST_PUC_ACCOUNTS.paymentMethods, cash: '110510' },
      income: '413596',
    });
    expect(rows.some(row => row.account === '110510')).toBe(true);
    expect(rows.some(row => row.account === '413596')).toBe(true);
  });

  it('balances debits against credits for every sale', () => {
    const rows = buildJournalEntries([makeVoucher()]);
    const debit = rows.reduce((sum, row) => sum + row.debit, 0);
    const credit = rows.reduce((sum, row) => sum + row.credit, 0);
    expect(debit).toBeCloseTo(credit, 2);
    expect(debit).toBeCloseTo(127, 2);
  });

  it('posts one debit per tender and separate tax credits', () => {
    const rows = buildJournalEntries([makeVoucher()]);
    const accounts = rows.map(row => row.account);
    // cash + card debits, IVA + INC credits, income remainder.
    expect(accounts).toContain('110505');
    expect(accounts).toContain('111005');
    expect(accounts).toContain('240802');
    expect(accounts).toContain('246205');
    const income = rows.find(row => row.account === '413595');
    expect(income?.credit).toBeCloseTo(100, 2);
  });

  it('still balances with tips and a single implicit tender', () => {
    const rows = buildJournalEntries([
      makeVoucher({
        payments: [],
        tipAmount: 10,
        total: 137,
        ivaAmount: 19,
        incAmount: 8,
      }),
    ]);
    const debit = rows.reduce((sum, row) => sum + row.debit, 0);
    const credit = rows.reduce((sum, row) => sum + row.credit, 0);
    expect(debit).toBeCloseTo(credit, 2);
    expect(rows.find(row => row.account === '238095')?.credit).toBeCloseTo(10, 2);
  });

  it('balances a sale with a negative (refund) tender row', () => {
    const rows = buildJournalEntries([
      makeVoucher({
        payments: [
          { method: 'cash', amount: 150 },
          { method: 'cash', amount: -23 },
        ],
      }),
    ]);
    const debit = rows.reduce((sum, row) => sum + row.debit, 0);
    const credit = rows.reduce((sum, row) => sum + row.credit, 0);
    expect(debit).toBeCloseTo(credit, 2);
  });

  it('uses the consumidor final third party when the sale has no customer', () => {
    const rows = buildJournalEntries([
      makeVoucher({ customerTaxIdSnapshot: null, customerNameSnapshot: null }),
    ]);
    expect(rows[0]!.thirdPartyId).toBe('222222222222');
    expect(rows[0]!.thirdPartyName).toBe('Consumidor final');
  });
});

describe('per-site invoice identity', () => {
  it('detects two sites whose invoice numbers collapse to one consecutive', () => {
    // AGENTS.md mandates per-site prefixes because the numeric body is
    // only unique per site, and Siigo groups by Consecutivo — merging
    // them would fuse two invoices into one document. The export
    // refuses instead of guessing a branch code.
    const collisions = findSiigoConsecutiveCollisions([
      makeVoucher({ saleNumber: 'VTA-N-000123' }),
      makeVoucher({ saleNumber: 'VTA-S-000123' }),
    ]);
    expect(collisions).toEqual(['123']);
  });

  it('reports no collision for one site', () => {
    expect(
      findSiigoConsecutiveCollisions([
        makeVoucher({ saleNumber: 'VTA-N-000123' }),
        makeVoucher({ saleNumber: 'VTA-N-000124' }),
      ])
    ).toEqual([]);
  });

  it('never promotes prefix digits into the consecutive', () => {
    // A DIAN resolution prefix like FE1 would otherwise turn
    // FE1000123 into consecutive 1000123: the body is the LAST six
    // digits, never the whole trailing run.
    expect(siigoConsecutive('FE1000123')).toBe('123');
    expect(siigoConsecutive('VTA-N-000123')).toBe('123');
  });
});

describe('invoice-level amounts', () => {
  it('carries the header discount so the invoice total matches DIAN', () => {
    const rows = buildSiigoInvoiceRows([makeVoucher({ discountAmount: 20000 })]);
    // Header discount rides the FIRST line, once.
    expect(rows[0]!.cells[19]).toBe('20000');
    expect(rows[1]!.cells[19]).toBe('');
  });

  it('converts the frozen line discount percentage to a monetary amount', () => {
    const line = makeVoucher().lines[0]!;
    const rows = buildSiigoInvoiceRows([
      makeVoucher({
        discountAmount: 20,
        lines: [{ ...line, quantity: 2, unitPrice: 50, discount: 10 }],
      }),
    ]);
    // 10 percent of the 100 gross line + 20 header discount.
    expect(rows[0]!.cells[19]).toBe('30');
  });

  it('rounds the tender total instead of serializing float noise', () => {
    const rows = buildSiigoInvoiceRows([
      makeVoucher({
        payments: [
          { method: 'cash', amount: 33.33 },
          { method: 'cash', amount: 33.33 },
          { method: 'cash', amount: 33.34 },
        ],
        lines: [makeVoucher().lines[0]!],
      }),
    ]);
    expect(rows[0]!.cells[28]).toBe('100');
  });
});

describe('journal entries for partial and refunded sales', () => {
  it('posts the unpaid remainder as a receivable instead of shrinking income', () => {
    const rows = buildJournalEntries([makeVoucher({ payments: [{ method: 'cash', amount: 50 }] })]);
    const debit = rows.reduce((sum, row) => sum + row.debit, 0);
    const credit = rows.reduce((sum, row) => sum + row.credit, 0);
    expect(debit).toBeCloseTo(credit, 2);
    // Full invoice value is booked: 50 cash + 77 receivable.
    expect(rows.find(row => row.account === '130505')?.debit).toBeCloseTo(77, 2);
    expect(rows.find(row => row.account === '413595')?.credit).toBeCloseTo(100, 2);
  });

  it('offsets a refunded sale instead of declaring tax on returned money', () => {
    const rows = buildJournalEntries([
      makeVoucher({
        kind: 'refund',
        eventId: 'return-event-456',
        createdAt: '2026-08-02T14:30:00.000Z',
        localDate: '2026-08-02',
        refundAmount: 127,
      }),
    ]);
    const debit = rows.reduce((sum, row) => sum + row.debit, 0);
    const credit = rows.reduce((sum, row) => sum + row.credit, 0);
    expect(debit).toBeCloseTo(credit, 2);
    expect(rows.find(row => row.account === '417595')?.debit).toBeCloseTo(100, 2);
    expect(rows.find(row => row.account === '240802')?.debit).toBeCloseTo(19, 2);
    expect(rows.find(row => row.account === '246205')?.debit).toBeCloseTo(8, 2);
    expect(rows.every(row => row.date === '02/08/2026')).toBe(true);
    expect(rows.every(row => row.voucher.includes('DEV'))).toBe(true);
  });

  it('credits the store-credit liability instead of the original tender account', () => {
    const rows = buildJournalEntries([
      makeVoucher({
        kind: 'refund',
        eventId: 'return-store-credit',
        refundAmount: 127,
        payments: [{ method: 'card', destination: 'store_credit', amount: 127 }],
      }),
    ]);

    expect(rows.find(row => row.account === '280505')).toMatchObject({ debit: 0, credit: 127 });
    expect(rows.some(row => row.account === '111005' && row.credit > 0)).toBe(false);
    expect(rows.reduce((sum, row) => sum + row.debit, 0)).toBeCloseTo(
      rows.reduce((sum, row) => sum + row.credit, 0),
      2
    );
  });

  it('uses exact persisted refund destinations without rescaling them', () => {
    const rows = buildJournalEntries([
      makeVoucher({
        kind: 'refund',
        eventId: 'return-split-destinations',
        subtotal: 100,
        taxAmount: 0,
        total: 100,
        ivaAmount: 0,
        incAmount: 0,
        refundAmount: 100,
        payments: [
          { method: 'cash', destination: 'cash', amount: 40 },
          { method: 'credit', destination: 'receivable', amount: 60 },
        ],
      }),
    ]);

    expect(rows.find(row => row.account === '110505' && row.credit > 0)?.credit).toBe(40);
    expect(rows.find(row => row.account === '130505' && row.credit > 0)?.credit).toBe(60);
  });

  it('credits cash or store-credit accounts when a collected credit sale is refunded beyond remaining debt', () => {
    const voucher = makeVoucher({
      kind: 'refund',
      eventId: 'return-collected-credit-split',
      subtotal: 20_000,
      taxAmount: 0,
      total: 20_000,
      ivaAmount: 0,
      incAmount: 0,
      refundAmount: 20_000,
      payments: [
        { method: 'credit', destination: 'receivable', amount: 5_000 },
        { method: 'credit', destination: 'store_credit', amount: 10_000 },
        { method: 'credit', destination: 'cash', amount: 5_000 },
      ],
    });
    const rows = buildJournalEntries([voucher]);

    expect(rows.find(row => row.account === '130505' && row.credit > 0)?.credit).toBe(5_000);
    expect(rows.find(row => row.account === '280505' && row.credit > 0)?.credit).toBe(10_000);
    expect(rows.find(row => row.account === '110505' && row.credit > 0)?.credit).toBe(5_000);
    expect(buildGenericVoucherRows([voucher])[0]?.paymentMethods).toBe(
      'receivable:-5000 | store_credit:-10000 | cash:-5000'
    );
  });

  it('books void-issued store credit as a receivable-to-liability reclassification', () => {
    const voucher = makeVoucher({
      kind: 'void_store_credit',
      eventId: 'movement-void-credit-0001',
      subtotal: 0,
      discountAmount: 0,
      taxAmount: 0,
      tipAmount: 0,
      total: 0,
      ivaAmount: 0,
      incAmount: 0,
      refundAmount: 0,
      lines: [],
      payments: [{ method: 'credit', destination: 'store_credit', amount: 6_000 }],
    });
    const rows = buildJournalEntries([voucher]);

    expect(rows).toHaveLength(2);
    expect(rows.find(row => row.account === '130505')).toMatchObject({ debit: 6_000, credit: 0 });
    expect(rows.find(row => row.account === '280505')).toMatchObject({ debit: 0, credit: 6_000 });
    expect(rows.every(row => row.voucher.includes('-ANU-'))).toBe(true);
    expect(buildSiigoInvoiceRows([voucher])).toEqual([]);
    const generic = buildGenericVoucherRows([voucher]);
    expect(generic).toHaveLength(1);
    expect(generic[0]).toMatchObject({
      eventType: 'void_store_credit',
      saleTotal: 0,
      paymentMethods: 'store_credit:-6000',
    });
  });

  it('fails closed instead of inventing the missing refund allocation', () => {
    const corruptRefund = makeVoucher({
      kind: 'refund',
      eventId: 'return-corrupt-allocation',
      total: 100,
      refundAmount: 100,
      payments: [{ method: 'cash', destination: 'cash', amount: 40 }],
      paymentReconciled: false,
    });

    expect(() => buildJournalEntries([corruptRefund])).toThrow(
      'ACCOUNTING_REFUND_PAYMENT_UNRECONCILED'
    );
    expect(() => buildGenericVoucherRows([corruptRefund])).toThrow(
      'ACCOUNTING_REFUND_PAYMENT_UNRECONCILED'
    );
  });
});

describe('refund event exports', () => {
  const refundVoucher = makeVoucher({
    kind: 'refund',
    eventId: 'return-event-789',
    refundAmount: 127,
  });

  it('does not emit a refund as a new Siigo sales invoice', () => {
    expect(buildSiigoInvoiceRows([refundVoucher])).toEqual([]);
    expect(findSiigoConsecutiveCollisions([refundVoucher])).toEqual([]);
  });

  it('marks generic rows as refunds and signs their amounts', () => {
    const rows = buildGenericVoucherRows([refundVoucher]);
    expect(rows[0]).toMatchObject({
      eventType: 'refund',
      eventId: 'return-event-789',
      quantity: -2,
      taxAmount: -19,
      lineTotal: -119,
      saleTotal: -127,
    });
    expect(rows[0]?.paymentMethods).toBe('cash:-100 | card:-27');
  });
});

describe('void reversal exports', () => {
  // A credit sale with a tip and a rounding adjustment, half of it on account.
  const sale = makeVoucher({
    eventId: 'sale-void-later',
    tipAmount: 10,
    roundingAdjustment: 3,
    total: 140,
    payments: [
      { method: 'cash', amount: 60 },
      { method: 'credit', amount: 50 },
    ],
  });
  const reversal = makeVoucher({
    ...sale,
    kind: 'void',
    createdAt: '2026-08-03T15:00:00.000Z',
    localDate: '2026-08-03',
    fiscalDocumentNumber: 'NC-7',
  });

  it('mirrors the sale entry with debits and credits swapped on the void date', () => {
    const saleRows = buildJournalEntries([sale]);
    const reversalRows = buildJournalEntries([reversal]);

    expect(reversalRows).toEqual(
      saleRows.map(row => ({
        ...row,
        voucher: 'VTA-N-000123-ANU',
        date: '03/08/2026',
        description: `Anulación · ${row.description}`,
        debit: row.credit,
        credit: row.debit,
      }))
    );
    // Receivable for the untendered remainder is reversed too, not just the tenders.
    expect(reversalRows.find(row => row.description.includes('Saldo por cobrar'))).toMatchObject({
      account: '130505',
      debit: 0,
      credit: 30,
    });
  });

  it('nets every account to zero across the sale and its void, leaving only the paid abono in store credit', () => {
    const voidCredit = makeVoucher({
      kind: 'void_store_credit',
      eventId: 'movement-void-later-01',
      localDate: '2026-08-03',
      subtotal: 0,
      discountAmount: 0,
      taxAmount: 0,
      tipAmount: 0,
      roundingAdjustment: 0,
      total: 0,
      ivaAmount: 0,
      incAmount: 0,
      lines: [],
      payments: [{ method: 'credit', destination: 'store_credit', amount: 40 }],
    });
    const rows = buildJournalEntries([sale, reversal, voidCredit]);
    const net = new Map<string, number>();
    for (const row of rows) {
      net.set(
        row.account,
        Math.round(((net.get(row.account) ?? 0) + row.debit - row.credit) * 100) / 100
      );
    }
    // The abono collected before the void already credited the receivable;
    // the void credit entry moves exactly that amount into the liability.
    expect(Object.fromEntries(net)).toEqual({
      '110505': 0,
      '130505': 40,
      '240802': 0,
      '246205': 0,
      '238095': 0,
      '429581': 0,
      '413595': 0,
      '280505': -40,
    });
  });

  it('is not a new Siigo sales invoice', () => {
    expect(buildSiigoInvoiceRows([reversal])).toEqual([]);
    expect(findSiigoConsecutiveCollisions([sale, reversal])).toEqual([]);
  });

  it('signs generic rows negative like a refund', () => {
    const rows = buildGenericVoucherRows([reversal]);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toMatchObject({
      eventType: 'void',
      eventId: 'sale-void-later',
      date: '2026-08-03',
      quantity: -2,
      taxAmount: -19,
      lineTotal: -119,
      saleIva: -19,
      saleInc: -8,
      saleTip: -10,
      saleRoundingAdjustment: -3,
      saleTotal: -140,
      fiscalDocument: 'NC-7',
      paymentMethods: 'cash:-60 | credit:-50',
    });
  });

  it('subtracts the void from the period totals', () => {
    expect(summarizeAccountingVouchers([sale, reversal])).toEqual({
      total: 0,
      iva: 0,
      inc: 0,
      rounding: 0,
    });
    expect(summarizeAccountingVouchers([reversal])).toEqual({
      total: -140,
      iva: -19,
      inc: -8,
      rounding: -3,
    });
  });
});

describe('diferencias de transferencia', () => {
  const event = (
    kind: AccountingVoucher['kind'],
    amount: number,
    idTail = 'diff0001',
    method = 'transfer'
  ) =>
    makeVoucher({
      kind,
      eventId: `resolution-${idTail}`,
      subtotal: 0,
      taxAmount: 0,
      total: 0,
      ivaAmount: 0,
      incAmount: 0,
      lines: [],
      payments: [{ method, destination: null, amount }],
      fiscalDocumentNumber: null,
      fiscalCufe: null,
      fiscalStatus: null,
    });
  const transferSale = (amount: number) =>
    makeVoucher({
      taxAmount: 0,
      ivaAmount: 0,
      incAmount: 0,
      total: amount,
      payments: [{ method: 'transfer', amount }],
    });
  const shortfall = event('transfer_shortfall', 50_000);
  const surplus = event('transfer_surplus', 10_000, 'diff0002');
  const shortfallVoid = event('transfer_shortfall_void', 50_000, 'diff0001');
  const differences = [shortfall, surplus, shortfallVoid];

  // A new kind does not compile until someone decides how it posts.
  const ONE_OF_EACH: Record<AccountingVoucher['kind'], AccountingVoucher> = {
    sale: makeVoucher(),
    refund: makeVoucher({ kind: 'refund', eventId: 'return-0001abcd', refundAmount: 127 }),
    void: makeVoucher({ kind: 'void' }),
    void_store_credit: event('void_store_credit', 6_000, 'move0003', 'credit'),
    transfer_shortfall: shortfall,
    transfer_surplus: surplus,
    transfer_shortfall_void: shortfallVoid,
  };

  const bank = TEST_PUC_ACCOUNTS.paymentMethods.transfer;
  const bankBalance = (vouchers: AccountingVoucher[]) =>
    buildJournalEntries(vouchers)
      .filter(row => row.account === bank)
      .reduce((sum, row) => sum + row.debit - row.credit, 0);

  it('cuadra débitos y créditos en cada comprobante, sea cual sea el evento', () => {
    const rows = buildJournalEntries(Object.values(ONE_OF_EACH));
    const balances = new Map<string, number>();
    for (const row of rows) {
      expect(Math.min(row.debit, row.credit)).toBe(0);
      expect(Math.max(row.debit, row.credit)).toBeGreaterThan(0);
      balances.set(row.voucher, (balances.get(row.voucher) ?? 0) + row.debit - row.credit);
    }
    expect(balances.size).toBe(Object.keys(ONE_OF_EACH).length);
    for (const balance of balances.values()) expect(balance).toBeCloseTo(0, 2);
  });

  it('lleva cada diferencia entre el banco y su cuenta configurada', () => {
    const cells = buildJournalEntries(differences).map(row => [
      row.voucher,
      row.account,
      row.description,
      row.debit,
      row.credit,
    ]);
    expect(cells).toEqual([
      [
        'VTA-N-000123-DIF-diff0001',
        '539595',
        'Diferencia en recaudo por transferencia venta VTA-N-000123',
        50_000,
        0,
      ],
      [
        'VTA-N-000123-DIF-diff0001',
        bank,
        'Diferencia en recaudo por transferencia venta VTA-N-000123',
        0,
        50_000,
      ],
      [
        'VTA-N-000123-DIF-diff0002',
        bank,
        'Sobrante conservado de transferencia venta VTA-N-000123',
        10_000,
        0,
      ],
      [
        'VTA-N-000123-DIF-diff0002',
        '429505',
        'Sobrante conservado de transferencia venta VTA-N-000123',
        0,
        10_000,
      ],
      [
        'VTA-N-000123-ANU-DIF-diff0001',
        bank,
        'Anulación · Diferencia en recaudo por transferencia venta VTA-N-000123',
        50_000,
        0,
      ],
      [
        'VTA-N-000123-ANU-DIF-diff0001',
        '539595',
        'Anulación · Diferencia en recaudo por transferencia venta VTA-N-000123',
        0,
        50_000,
      ],
    ]);

    const custom = buildJournalEntriesWithAccounts([shortfall, surplus], {
      ...TEST_PUC_ACCOUNTS,
      transferShortfall: '530596',
      transferSurplus: '238096',
    }).map(row => row.account);
    expect(custom).toEqual(['530596', bank, bank, '238096']);

    // An older server does not send the two accounts.
    const older = { ...TEST_PUC_ACCOUNTS };
    delete older.transferShortfall;
    delete older.transferSurplus;
    expect(
      buildJournalEntriesWithAccounts([shortfall, surplus], older).map(row => row.account)
    ).toEqual(['539595', bank, bank, '429505']);
  });

  it('deja en el banco solo el dinero que llegó', () => {
    expect(bankBalance([transferSale(200_000), shortfall])).toBe(150_000);
    expect(bankBalance([transferSale(100_000), surplus])).toBe(110_000);
    // Sale, shortfall, void and its reversal: nothing is left in the bank.
    const voided = makeVoucher({ ...transferSale(200_000), kind: 'void' });
    expect(bankBalance([transferSale(200_000), shortfall, voided, shortfallVoid])).toBe(0);
  });

  it('rechaza una diferencia sin importe válido', () => {
    for (const amount of [0, -1, Number.NaN]) {
      expect(() => buildJournalEntries([event('transfer_shortfall', amount)])).toThrow(
        'ACCOUNTING_REFUND_PAYMENT_UNRECONCILED'
      );
    }
    expect(() => buildJournalEntries([{ ...surplus, paymentReconciled: false }])).toThrow(
      'ACCOUNTING_REFUND_PAYMENT_UNRECONCILED'
    );
  });

  it('firma el pago del detalle genérico según lo que le pasa al banco', () => {
    const rows = buildGenericVoucherRows(differences);
    expect(rows.map(row => [row.eventType, row.paymentMethods, row.saleTotal])).toEqual([
      ['transfer_shortfall', 'transfer:-50000', 0],
      ['transfer_surplus', 'transfer:10000', 0],
      ['transfer_shortfall_void', 'transfer:50000', 0],
    ]);
  });

  it('no cambia las facturas de Siigo, sus exclusiones ni los totales del periodo', () => {
    const sales = [makeVoucher(), makeVoucher({ kind: 'void', total: 40 })];
    const mixed = [...sales, ...differences];
    expect(buildSiigoInvoiceRows(mixed)).toEqual(buildSiigoInvoiceRows(sales));
    expect(countInvoiceExportExclusions(mixed)).toEqual(countInvoiceExportExclusions(sales));
    expect(summarizeAccountingVouchers(mixed)).toEqual(summarizeAccountingVouchers(sales));
  });
});

describe('unconfirmed fiscal documents', () => {
  it('never cites a reserved-but-unemitted document in the Siigo observations', () => {
    // The consecutive is reserved at enqueue time with a placeholder
    // CUFE; the router nulls the CUFE until the adapter confirms.
    const rows = buildSiigoInvoiceRows([
      makeVoucher({ fiscalCufe: null, fiscalStatus: 'pending' }),
    ]);
    expect(rows[0]!.cells[30]).toBe('VTA-N-000123');
    expect(rows[0]!.cells[30]).not.toContain('Doc ');
  });

  it('exports the emission status so an unconfirmed sale is visible', () => {
    const rows = buildGenericVoucherRows([
      makeVoucher({ fiscalCufe: null, fiscalStatus: 'contingency' }),
    ]);
    expect(rows[0]!.fiscalCufe).toBe('');
    expect(rows[0]!.fiscalStatus).toBe('contingency');
  });
});

describe('generic voucher rows', () => {
  it('flattens each line with its own tax kind and the sale totals', () => {
    const rows = buildGenericVoucherRows([makeVoucher()]);
    expect(rows).toHaveLength(2);
    expect(rows[0]!.taxKind).toBe('iva');
    expect(rows[1]!.taxKind).toBe('inc');
    expect(rows[0]!.saleIva).toBe(19);
    expect(rows[0]!.saleInc).toBe(8);
    expect(rows[0]!.paymentMethods).toBe('cash:100 | card:27');
    expect(rows[0]!.fiscalDocument).toBe('SETP-990000001');
    expect(rows[0]!.saleRoundingAdjustment).toBe(0);
  });

  it('books explicit rounding adjustment lines (PUC 429581) on sales and refunds without skewing income', () => {
    const roundedUpSale = makeVoucher({
      subtotal: 100,
      taxAmount: 19,
      ivaAmount: 19,
      incAmount: 0,
      roundingAdjustment: 6,
      total: 125,
      payments: [{ method: 'cash', amount: 125 }],
    });
    const upRows = buildJournalEntries([roundedUpSale]);
    expect(upRows.reduce((sum, r) => sum + r.debit, 0)).toBeCloseTo(
      upRows.reduce((sum, r) => sum + r.credit, 0),
      2
    );
    expect(upRows.find(r => r.account === '413595')?.credit).toBeCloseTo(100, 2);
    expect(upRows.find(r => r.account === '429581')).toMatchObject({ debit: 0, credit: 6 });

    const roundedDownSale = makeVoucher({
      subtotal: 100,
      taxAmount: 19,
      ivaAmount: 19,
      incAmount: 0,
      roundingAdjustment: -4,
      total: 115,
      payments: [{ method: 'cash', amount: 115 }],
    });
    const downRows = buildJournalEntries([roundedDownSale]);
    expect(downRows.reduce((sum, r) => sum + r.debit, 0)).toBeCloseTo(
      downRows.reduce((sum, r) => sum + r.credit, 0),
      2
    );
    expect(downRows.find(r => r.account === '413595')?.credit).toBeCloseTo(100, 2);
    expect(downRows.find(r => r.account === '429581')).toMatchObject({ debit: 4, credit: 0 });

    const roundedRefund = makeVoucher({
      kind: 'refund',
      eventId: 'ret-round-1',
      subtotal: 100,
      taxAmount: 19,
      ivaAmount: 19,
      incAmount: 0,
      roundingAdjustment: 6,
      total: 125,
      refundAmount: 125,
      payments: [{ method: 'cash', destination: 'cash', amount: 125 }],
    });
    const refundRows = buildJournalEntries([roundedRefund]);
    expect(refundRows.reduce((sum, r) => sum + r.debit, 0)).toBeCloseTo(
      refundRows.reduce((sum, r) => sum + r.credit, 0),
      2
    );
    expect(refundRows.find(r => r.account === '417595')?.debit).toBeCloseTo(100, 2);
    expect(refundRows.find(r => r.account === '429581')).toMatchObject({ debit: 6, credit: 0 });

    const genericSale = buildGenericVoucherRows([roundedUpSale]);
    expect(genericSale[0]?.saleRoundingAdjustment).toBe(6);
    const genericRefund = buildGenericVoucherRows([roundedRefund]);
    expect(genericRefund[0]?.saleRoundingAdjustment).toBe(-6);
  });
});

describe('countInvoiceExportExclusions', () => {
  it('is empty for sales only', () => {
    expect(countInvoiceExportExclusions([makeVoucher({ eventId: 's-1' })])).toEqual({
      count: 0,
      signedAmount: 0,
    });
  });

  it('counts refunds and voids so the sales total plus the exclusions equals the period total', () => {
    const sale = makeVoucher({ eventId: 's-1', total: 250 });
    const refund = makeVoucher({ kind: 'refund', eventId: 'r-1', total: 250, refundAmount: 45.5 });
    const voided = makeVoucher({ kind: 'void', eventId: 'v-1', total: 120.25 });
    const voidCredit = makeVoucher({
      kind: 'void_store_credit',
      eventId: 'vsc-1',
      total: 0,
      payments: [{ method: 'cash', destination: 'store_credit', amount: 50 }],
    });
    const mixed = [sale, refund, voided, voidCredit];

    const exclusions = countInvoiceExportExclusions(mixed);

    expect(exclusions).toEqual({ count: 2, signedAmount: -165.75 });
    expect(summarizeAccountingVouchers([sale]).total + exclusions.signedAmount).toBe(
      summarizeAccountingVouchers(mixed).total
    );
  });
});
