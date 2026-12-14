/**
 * DIAN NC/ND `<cac:DiscrepancyResponse>` & coded correction concept tests (#663).
 */
import { describe, expect, it, vi } from 'vitest';
import {
  DIAN_DEE_NC_CORRECTION_CONCEPTS,
  DIAN_FEV_NC_CORRECTION_CONCEPTS,
  DIAN_NC_CORRECTION_CONCEPTS,
  DIAN_ND_CORRECTION_CONCEPTS,
  type FiscalAdapterIssueInput,
} from '../services/fiscal/adapter.js';
import {
  buildColombiaUbl21DraftXml,
  resolveDianDiscrepancyResponse,
} from '../services/fiscal/packs/co/ubl21-xml.js';
import { ColombiaDianAdapter } from '../services/fiscal/packs/co/dian-adapter.js';
import { ColombiaMockAdapter } from '../services/fiscal/packs/co/mock-adapter.js';
import { returnSaleInput, voidSaleInput } from '../trpc/schemas/sales.js';

function makeNoteInput(overrides: Partial<FiscalAdapterIssueInput> = {}): FiscalAdapterIssueInput {
  return {
    tenantId: 'tenant-co-1',
    source: 'void',
    sourceId: 'sale-1',
    kind: 'NC',
    issueDate: '2026-11-26',
    issueTime: '14:30:00-05:00',
    environment: '2',
    issuerNit: '900123456',
    issuerName: 'Ferreteria Central SAS',
    currencyCode: 'COP',
    localeCode: 'es-CO',
    paymentMethod: 'cash',
    resolution: {
      id: 'res-nc-1',
      resolutionNumber: '18764000001234',
      prefix: 'NC',
      technicalKey: null,
      consecutive: 1,
      documentNumber: 'NC1',
    },
    buyer: {
      taxId: '222222222222',
      taxIdTypeCode: '13',
      name: 'Consumidor Final',
      email: null,
      address: null,
      city: null,
      department: null,
      country: 'CO',
    },
    subtotal: 100,
    ivaAmount: 19,
    incAmount: 0,
    icaAmount: 0,
    discountAmount: 0,
    totalAmount: 119,
    lines: [
      {
        lineNumber: 1,
        productName: 'Martillo',
        productSku: 'MRT-1',
        unitMeasureCode: '94',
        quantity: 1,
        unitPrice: 100,
        discountAmount: 0,
        taxRate: 19,
        taxAmount: 19,
        taxCategoryCode: '01',
        lineTotal: 119,
      },
    ],
    originalCufe: 'b'.repeat(96),
    originalKind: 'FEV',
    originalDocumentNumber: 'FEV100',
    tenantSettings: {
      fiscal: {
        co: {
          softwareId: 'soft-123',
          softwarePin: '12345',
        },
      },
    },
    ...overrides,
  };
}

describe('DIAN NC/ND DiscrepancyResponse & coded correction concepts (#663)', () => {
  it('emits <cac:DiscrepancyResponse> before <cac:BillingReference> for void NC (code 2) and keeps cashier free text in Description', () => {
    const xml = buildColombiaUbl21DraftXml(
      makeNoteInput({
        source: 'void',
        kind: 'NC',
        correctionConceptCode: '2',
        correctionDescription: 'Cliente cancelo el pedido en caja',
      }),
      'c'.repeat(96),
      { mode: 'dian' }
    );

    const expectedBlock =
      '<cac:DiscrepancyResponse>' +
      '<cbc:ReferenceID>FEV100</cbc:ReferenceID>' +
      '<cbc:ResponseCode>2</cbc:ResponseCode>' +
      '<cbc:Description>Cliente cancelo el pedido en caja</cbc:Description>' +
      '</cac:DiscrepancyResponse>';
    expect(xml).toContain(expectedBlock);

    const discrepancyPos = xml.indexOf('<cac:DiscrepancyResponse>');
    const billingRefPos = xml.indexOf('<cac:BillingReference>');
    expect(discrepancyPos).toBeGreaterThan(-1);
    expect(billingRefPos).toBeGreaterThan(discrepancyPos);
  });

  it('defaults void NC to code 2 and return NC to code 1 with official DIAN description fallback when reason is blank', () => {
    const voidResolved = resolveDianDiscrepancyResponse(
      makeNoteInput({ source: 'void', kind: 'NC', correctionConceptCode: undefined })
    );
    expect(voidResolved).toEqual({
      ok: true,
      value: {
        referenceId: 'FEV100',
        responseCode: '2',
        description: DIAN_NC_CORRECTION_CONCEPTS['2'],
      },
    });

    const returnResolved = resolveDianDiscrepancyResponse(
      makeNoteInput({ source: 'return', kind: 'NC', correctionConceptCode: undefined })
    );
    expect(returnResolved).toEqual({
      ok: true,
      value: {
        referenceId: 'FEV100',
        responseCode: '1',
        description: DIAN_NC_CORRECTION_CONCEPTS['1'],
      },
    });
  });

  it('separates FEV NC (1..6) and DEE POS adjustment note (1..5) catalogs and rejects code 6 on DEE', () => {
    for (const code of Object.keys(DIAN_FEV_NC_CORRECTION_CONCEPTS)) {
      const res = resolveDianDiscrepancyResponse(
        makeNoteInput({ kind: 'NC', originalKind: 'FEV', correctionConceptCode: code })
      );
      expect(res.ok).toBe(true);
    }

    const fevCode5 = resolveDianDiscrepancyResponse(
      makeNoteInput({ kind: 'NC', originalKind: 'FEV', correctionConceptCode: '5' })
    );
    expect(fevCode5).toMatchObject({
      ok: true,
      value: {
        responseCode: '5',
        description: DIAN_FEV_NC_CORRECTION_CONCEPTS['5'],
      },
    });

    const deeVoid = resolveDianDiscrepancyResponse(
      makeNoteInput({
        kind: 'NC',
        originalKind: 'DEE',
        originalDocumentNumber: 'POS100',
        source: 'void',
        correctionConceptCode: '2',
      })
    );
    expect(deeVoid).toMatchObject({
      ok: true,
      value: {
        referenceId: 'POS100',
        responseCode: '2',
        description: DIAN_DEE_NC_CORRECTION_CONCEPTS['2'],
      },
    });

    const deeCode5 = resolveDianDiscrepancyResponse(
      makeNoteInput({
        kind: 'NC',
        originalKind: 'DEE',
        originalDocumentNumber: 'POS100',
        correctionConceptCode: '5',
      })
    );
    expect(deeCode5.ok).toBe(true);
    if (deeCode5.ok && deeCode5.value) {
      expect(deeCode5.value.description).toContain('Otros');
      expect(deeCode5.value.description.length).toBeGreaterThanOrEqual(20);
    }

    const deeCode6 = resolveDianDiscrepancyResponse(
      makeNoteInput({
        kind: 'NC',
        originalKind: 'DEE',
        originalDocumentNumber: 'POS100',
        correctionConceptCode: '6',
      })
    );
    expect(deeCode6.ok).toBe(false);
  });

  it('emits valid DebitNote UBL 2.1 elements (RequestedMonetaryTotal, no DebitNoteTypeCode) and no DiscrepancyResponse on FEV/DEE', () => {
    for (const code of Object.keys(DIAN_ND_CORRECTION_CONCEPTS)) {
      const xml = buildColombiaUbl21DraftXml(
        makeNoteInput({ kind: 'ND', source: 'sale', correctionConceptCode: code }),
        'd'.repeat(96),
        { mode: 'dian' }
      );
      expect(xml).toContain(`<cbc:ResponseCode>${code}</cbc:ResponseCode>`);
      expect(xml).toContain('<cac:RequestedMonetaryTotal>');
      expect(xml).not.toContain('<cac:LegalMonetaryTotal>');
      expect(xml).not.toContain('<cbc:DebitNoteTypeCode>');
      expect(xml.indexOf('<cac:DiscrepancyResponse>')).toBeLessThan(
        xml.indexOf('<cac:BillingReference>')
      );
    }

    const fevXml = buildColombiaUbl21DraftXml(
      makeNoteInput({
        kind: 'FEV',
        source: 'sale',
        originalCufe: undefined,
        originalDocumentNumber: undefined,
      }),
      'e'.repeat(96),
      { mode: 'dian' }
    );
    expect(fevXml).not.toContain('<cac:DiscrepancyResponse>');
    expect(fevXml).toContain('<cac:LegalMonetaryTotal>');
  });

  it('rejects prototype keys, sanitizes XML control chars and unpaired surrogates, escapes entities, and meets CBF04/DBF04 min length', () => {
    expect(
      resolveDianDiscrepancyResponse(
        makeNoteInput({ kind: 'NC', correctionConceptCode: 'toString' })
      ).ok
    ).toBe(false);
    expect(
      resolveDianDiscrepancyResponse(
        makeNoteInput({ kind: 'ND', source: 'sale', correctionConceptCode: 'constructor' })
      ).ok
    ).toBe(false);

    const shortResolved = resolveDianDiscrepancyResponse(
      makeNoteInput({
        kind: 'NC',
        correctionConceptCode: '2',
        correctionDescription: 'Error',
      })
    );
    expect(shortResolved.ok).toBe(true);
    if (shortResolved.ok && shortResolved.value) {
      expect(shortResolved.value.description).toBe('Anulación de factura electrónica: Error');
      expect(shortResolved.value.description.length).toBeGreaterThanOrEqual(20);
    }

    const dirtyReason = `Motivo\u0000\u0008\u001f <&>"' ${'😀'.repeat(520)}`;
    const xml = buildColombiaUbl21DraftXml(
      makeNoteInput({
        kind: 'NC',
        correctionConceptCode: '2',
        correctionDescription: dirtyReason,
      }),
      'f'.repeat(96),
      { mode: 'dian' }
    );
    expect(xml).not.toMatch(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/);
    expect(xml).toContain('&lt;&amp;&gt;&quot;&apos;');
    const descMatch = /<cbc:Description>([^<]+)<\/cbc:Description>/.exec(xml);
    expect(descMatch).not.toBeNull();
    // No broken lone UTF-16 surrogates after truncation.
    expect(descMatch![1]).not.toMatch(
      /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/
    );
  });

  it('writes readable Spanish for the reason keys the return screens store', () => {
    const describeReason = (correctionDescription: string) => {
      const resolved = resolveDianDiscrepancyResponse(
        makeNoteInput({ source: 'return', correctionConceptCode: '1', correctionDescription })
      );
      return resolved.ok ? resolved.value?.description : undefined;
    };
    expect(describeReason('wrong_item')).toBe(
      `${DIAN_FEV_NC_CORRECTION_CONCEPTS['1']}: Cambio de producto`
    );
    expect(describeReason('other')).toBe(DIAN_FEV_NC_CORRECTION_CONCEPTS['1']);
    for (const key of ['expired', 'duplicate', 'wrong_item', 'charge_error', 'other']) {
      expect(describeReason(key)).not.toContain(key);
    }
  });

  it.each([
    ['NC', 'DEE', '5', 'danado'],
    ['NC', 'FEV', '4', 'x'],
    ['ND', 'FEV', '1', 'mora'],
    ['ND', 'FEV', '4', 'x'],
  ] as const)(
    'keeps the %s on %s concept %s description at 20 characters or more',
    (kind, originalKind, correctionConceptCode, correctionDescription) => {
      const resolved = resolveDianDiscrepancyResponse(
        makeNoteInput({ kind, originalKind, correctionConceptCode, correctionDescription })
      );
      expect(resolved.ok && resolved.value!.description.length).toBeGreaterThanOrEqual(20);
      expect(resolved.ok && resolved.value!.description).toContain(correctionDescription);
    }
  );

  it('uses the equivalent document table and format literals for both notes on a DEE', () => {
    for (const [kind, profile] of [
      ['NC', 'DIAN 2.1: Nota de ajuste crédito al documento equivalente'],
      ['ND', 'DIAN 2.1: Nota de ajuste débito al documento equivalente'],
    ] as const) {
      const xml = buildColombiaUbl21DraftXml(
        makeNoteInput({ kind, originalKind: 'DEE', correctionConceptCode: '5' }),
        'd'.repeat(96),
        { mode: 'dian' }
      );
      expect(xml).toContain(`<cbc:ProfileID>${profile}</cbc:ProfileID>`);
      expect(xml).toContain('<cbc:CustomizationID>20</cbc:CustomizationID>');
      expect(xml).toContain('<cbc:ResponseCode>5</cbc:ResponseCode>');
    }
  });

  it('orders line tax and allowance as each UBL 2.1 line type requires', () => {
    const discounted = { ...makeNoteInput().lines[0]!, discountAmount: 10 };
    const lineOf = (kind: 'NC' | 'ND' | 'FEV') => {
      const xml = buildColombiaUbl21DraftXml(
        makeNoteInput({
          kind,
          source: kind === 'FEV' ? 'sale' : 'void',
          correctionConceptCode: kind === 'FEV' ? undefined : '1',
          lines: [discounted],
        }),
        'd'.repeat(96),
        { mode: 'dian' }
      );
      return /<cac:(?:Invoice|CreditNote|DebitNote)Line>.*<\/cac:(?:Invoice|CreditNote|DebitNote)Line>/.exec(
        xml
      )![0];
    };
    for (const kind of ['NC', 'ND'] as const) {
      const line = lineOf(kind);
      expect(line).toContain('<cac:AllowanceCharge>');
      expect(line.indexOf('<cac:TaxTotal>')).toBeLessThan(line.indexOf('<cac:AllowanceCharge>'));
    }
    const invoiceLine = lineOf('FEV');
    expect(invoiceLine.indexOf('<cac:AllowanceCharge>')).toBeLessThan(
      invoiceLine.indexOf('<cac:TaxTotal>')
    );
  });

  it('fails closed in both ColombiaDianAdapter and ColombiaMockAdapter before signing or transmission', async () => {
    const fetchSpy = vi.fn();
    const fakeKeyHeader = ['-----BEGIN', 'PRIVATE KEY-----'].join(' ');
    const fakeKeyFooter = ['-----END', 'PRIVATE KEY-----'].join(' ');
    const dianAdapter = new ColombiaDianAdapter({
      credentials: {
        certificatePem: '-----BEGIN CERTIFICATE-----\nFAKE\n-----END CERTIFICATE-----',
        privateKeyPem: `${fakeKeyHeader}\nFAKE\n${fakeKeyFooter}`,
      },
      fetchImpl: fetchSpy as unknown as typeof fetch,
    });
    const mockAdapter = new ColombiaMockAdapter();

    for (const adapter of [dianAdapter, mockAdapter]) {
      await expect(
        adapter.issue(
          makeNoteInput({ kind: 'ND', source: 'sale', correctionConceptCode: undefined })
        )
      ).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'INVALID_DISCREPANCY_RESPONSE',
      });

      await expect(
        adapter.issue(makeNoteInput({ kind: 'ND', source: 'sale', correctionConceptCode: '5' }))
      ).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'INVALID_DISCREPANCY_RESPONSE',
      });

      await expect(
        adapter.issue(makeNoteInput({ kind: 'NC', correctionConceptCode: 'Anulacion manual' }))
      ).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'INVALID_DISCREPANCY_RESPONSE',
      });

      await expect(
        adapter.issue(makeNoteInput({ kind: 'NC', originalDocumentNumber: undefined }))
      ).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'MISSING_BILLING_REFERENCE',
      });
    }

    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it('validates correctionConceptCode constraints on voidSaleInput and returnSaleInput schemas', () => {
    expect(
      voidSaleInput.safeParse({ id: 'sale-1', reason: 'Error de caja', correctionConceptCode: '2' })
        .success
    ).toBe(true);
    // Full sale annulment must never accept partial-return concept code 1.
    expect(voidSaleInput.safeParse({ id: 'sale-1', correctionConceptCode: '1' }).success).toBe(
      false
    );
    expect(voidSaleInput.safeParse({ id: 'sale-1', correctionConceptCode: '99' }).success).toBe(
      false
    );
    expect(voidSaleInput.safeParse({ id: 'sale-1', reason: 'x'.repeat(501) }).success).toBe(false);
    expect(
      returnSaleInput.safeParse({ id: 'sale-1', correctionConceptCode: '6', reason: 'Volumen' })
        .success
    ).toBe(true);
    expect(
      returnSaleInput.safeParse({ id: 'sale-1', correctionConceptCode: 'INVALID' }).success
    ).toBe(false);
  });
});
