/**
 * DIAN tip & service charge modeled as header `cac:AllowanceCharge` (`ChargeIndicator=true`)
 * + `ChargeTotalAmount`, without synthetic 0%-VAT product lines.
 */
import { describe, expect, it, vi } from 'vitest';
import type { FiscalAdapterIssueInput } from '../services/fiscal/adapter.js';
import {
  buildColombiaUbl21DraftXml,
  computeColombiaLegalMonetaryTotals,
  findColombiaTotalsDefect,
  validateColombiaMonetaryTotals,
} from '../services/fiscal/packs/co/ubl21-xml.js';
import { ColombiaDianAdapter } from '../services/fiscal/packs/co/dian-adapter.js';
import { ColombiaMockAdapter } from '../services/fiscal/packs/co/mock-adapter.js';
import type { DatabaseInstance } from '../db/index.js';
import { hydrateLegacyHeaderCharges } from '../services/fiscal/orchestrator/helpers.js';
import { serializeCfdi40 } from '../services/fiscal/packs/mx/cfdi40-xml/serialize.js';

function makeFevWithCharges(
  overrides: Partial<FiscalAdapterIssueInput> = {}
): FiscalAdapterIssueInput {
  return {
    tenantId: 'tenant-co-664',
    source: 'sale',
    sourceId: 'sale-664',
    kind: 'FEV',
    issueDate: '2026-11-26',
    issueTime: '14:30:00-05:00',
    environment: '2',
    issuerNit: '900123456',
    issuerName: 'Restaurante La Palma SAS',
    currencyCode: 'COP',
    localeCode: 'es-CO',
    paymentMethod: 'card',
    resolution: {
      id: 'res-fev-1',
      resolutionNumber: '18764000001234',
      prefix: 'FEV',
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      consecutive: 101,
      documentNumber: 'FEV101',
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
    ivaAmount: 0,
    incAmount: 8,
    icaAmount: 0,
    discountAmount: 0,
    tipAmount: 10,
    serviceChargeAmount: 5,
    totalAmount: 123,
    lines: [
      {
        lineNumber: 1,
        productName: 'Bandeja paisa',
        productSku: 'PLT-01',
        unitMeasureCode: '94',
        quantity: 1,
        unitPrice: 100,
        discountAmount: 0,
        taxRate: 8,
        taxAmount: 8,
        taxComponents: [
          {
            componentKey: 'inc-8',
            taxKind: 'inc',
            taxRate: 8,
            taxableAmount: 100,
            taxAmount: 8,
            taxCategoryCode: '04',
            position: 0,
          },
        ],
        taxCategoryCode: '04',
        lineTotal: 108,
      },
    ],
    tenantSettings: {
      fiscal: {
        co: {
          softwareId: 'soft-664',
          softwarePin: '54321',
        },
      },
    },
    ...overrides,
  };
}

describe('DIAN tip & service charge header AllowanceCharge', () => {
  it('emits tip and service charge as header AllowanceCharge (ChargeIndicator=true) with ReasonCode, MultiplierFactorNumeric, and ChargeTotalAmount', () => {
    const input = makeFevWithCharges();
    const totals = computeColombiaLegalMonetaryTotals(input);
    expect(totals).toEqual({
      lineExtensionAmount: 100,
      taxExclusiveAmount: 100,
      taxInclusiveAmount: 108,
      allowanceTotalAmount: 0,
      chargeTotalAmount: 15,
      tipAmount: 10,
      serviceChargeAmount: 5,
      payableAmount: 123,
    });

    const xml = buildColombiaUbl21DraftXml(input, 'a'.repeat(96), { mode: 'dian' });
    expect(xml).toContain('<cbc:LineCountNumeric>1</cbc:LineCountNumeric>');
    expect(xml).toContain(
      '<cac:AllowanceCharge><cbc:ID>1</cbc:ID><cbc:ChargeIndicator>true</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>03</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Propina voluntaria</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>9.26</cbc:MultiplierFactorNumeric><cbc:Amount currencyID="COP">10.00</cbc:Amount><cbc:BaseAmount currencyID="COP">108.00</cbc:BaseAmount></cac:AllowanceCharge>'
    );
    expect(xml).toContain(
      '<cac:AllowanceCharge><cbc:ID>2</cbc:ID><cbc:ChargeIndicator>true</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>03</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Cargo por servicio</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>4.63</cbc:MultiplierFactorNumeric><cbc:Amount currencyID="COP">5.00</cbc:Amount><cbc:BaseAmount currencyID="COP">108.00</cbc:BaseAmount></cac:AllowanceCharge>'
    );
    expect(xml).toContain('<cbc:ChargeTotalAmount currencyID="COP">15.00</cbc:ChargeTotalAmount>');
    expect(xml).toContain('<cbc:PayableAmount currencyID="COP">123.00</cbc:PayableAmount>');
    expect(xml).not.toContain('<cac:InvoiceLine><cbc:ID>2</cbc:ID>');
  });

  it('replays a return frozen with its charges as lines without counting them twice', () => {
    const product = makeFevWithCharges().lines[0]!;
    const chargeLine = (lineNumber: number, kind: string, productName: string, amount: number) => ({
      ...product,
      lineNumber,
      productName,
      productSku: null,
      unitPrice: amount,
      taxRate: 0,
      taxAmount: 0,
      lineTotal: amount,
      taxCategoryCode: '01',
      taxComponents: [
        {
          componentKey: `return-adjustment:${kind}`,
          taxKind: 'iva' as const,
          taxRate: 0,
          taxableAmount: amount,
          taxAmount: 0,
          taxCategoryCode: '01',
          position: 0,
        },
      ],
    });
    const { tipAmount: _tip, serviceChargeAmount: _service, ...current } = makeFevWithCharges();
    const legacy: FiscalAdapterIssueInput = {
      ...current,
      source: 'return',
      kind: 'NC',
      subtotal: 115,
      lines: [
        product,
        chargeLine(2, 'tip', 'Propina', 10),
        chargeLine(3, 'service_charge', 'Cargo por servicio', 5),
      ],
    };
    // The payload is complete, so hydration must not need the database.
    const hydrated = hydrateLegacyHeaderCharges({} as DatabaseInstance, 'tenant', legacy);
    expect(hydrated).toMatchObject({ subtotal: 115, tipAmount: 0, serviceChargeAmount: 0 });
    expect(validateColombiaMonetaryTotals(hydrated)).toMatchObject({
      ok: true,
      monetary: { payableAmount: 123 },
    });
  });

  it('reconciles simultaneous line discount, header discount, tip, and service charge across FEV, DEE, NC, and ND', () => {
    const base = makeFevWithCharges({
      subtotal: 90,
      ivaAmount: 17.1,
      incAmount: 0,
      discountAmount: 5,
      tipAmount: 10,
      serviceChargeAmount: 4,
      totalAmount: 116.1,
      lines: [
        {
          lineNumber: 1,
          productName: 'Plato especial',
          productSku: 'PLT-02',
          unitMeasureCode: '94',
          quantity: 1,
          unitPrice: 100,
          discountAmount: 10,
          taxRate: 19,
          taxAmount: 17.1,
          taxCategoryCode: '01',
          lineTotal: 107.1,
        },
      ],
    });

    expect(validateColombiaMonetaryTotals(base).ok).toBe(true);

    const fevXml = buildColombiaUbl21DraftXml(base, 'a'.repeat(96), { mode: 'dian' });
    expect(fevXml).toContain(
      '<cbc:AllowanceTotalAmount currencyID="COP">5.00</cbc:AllowanceTotalAmount>'
    );
    expect(fevXml).toContain(
      '<cbc:ChargeTotalAmount currencyID="COP">14.00</cbc:ChargeTotalAmount>'
    );
    expect(fevXml).toContain('<cbc:PayableAmount currencyID="COP">116.10</cbc:PayableAmount>');
    // Service charge BaseAmount uses post-header-discount base (107.10 - 5.00 = 102.10).
    expect(fevXml).toContain(
      '<cbc:AllowanceChargeReason>Cargo por servicio</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>3.92</cbc:MultiplierFactorNumeric><cbc:Amount currencyID="COP">4.00</cbc:Amount><cbc:BaseAmount currencyID="COP">102.10</cbc:BaseAmount>'
    );

    const deeXml = buildColombiaUbl21DraftXml({ ...base, kind: 'DEE' }, 'b'.repeat(96), {
      mode: 'dian',
    });
    expect(deeXml).toContain(
      '<cbc:ChargeTotalAmount currencyID="COP">14.00</cbc:ChargeTotalAmount>'
    );

    const ncXml = buildColombiaUbl21DraftXml(
      {
        ...base,
        kind: 'NC',
        source: 'return',
        originalCufe: 'a'.repeat(96),
        originalKind: 'FEV',
        originalDocumentNumber: 'FEV101',
      },
      'c'.repeat(96),
      { mode: 'dian' }
    );
    expect(ncXml).toContain('<CreditNote ');
    expect(ncXml).toContain(
      '<cbc:ChargeTotalAmount currencyID="COP">14.00</cbc:ChargeTotalAmount>'
    );
    expect(ncXml).toContain('<cbc:PayableAmount currencyID="COP">116.10</cbc:PayableAmount>');

    const ndXml = buildColombiaUbl21DraftXml(
      {
        ...base,
        kind: 'ND',
        source: 'sale',
        correctionConceptCode: '3',
        originalCufe: 'a'.repeat(96),
        originalKind: 'FEV',
        originalDocumentNumber: 'FEV101',
      },
      'd'.repeat(96),
      { mode: 'dian' }
    );
    expect(ndXml).toContain('<cac:RequestedMonetaryTotal>');
    expect(ndXml).toContain(
      '<cbc:ChargeTotalAmount currencyID="COP">14.00</cbc:ChargeTotalAmount>'
    );
    expect(ndXml).not.toContain('<cac:LegalMonetaryTotal>');
    expect(ndXml).not.toContain('<cbc:DebitNoteTypeCode>');
  });

  it('keeps BaseAmount >= Amount and MultiplierFactorNumeric <= 100 when tip exceeds ticket or ticket base is zero', () => {
    const bigTip = makeFevWithCharges({
      subtotal: 10,
      ivaAmount: 0,
      incAmount: 0,
      tipAmount: 50,
      serviceChargeAmount: 0,
      totalAmount: 60,
      lines: [
        {
          lineNumber: 1,
          productName: 'Agua',
          productSku: 'AG-1',
          unitMeasureCode: '94',
          quantity: 1,
          unitPrice: 10,
          discountAmount: 0,
          taxRate: 0,
          taxAmount: 0,
          taxCategoryCode: '01',
          lineTotal: 10,
        },
      ],
    });
    const xml = buildColombiaUbl21DraftXml(bigTip, 'e'.repeat(96), { mode: 'dian' });
    expect(xml).toContain('<cbc:MultiplierFactorNumeric>100.00</cbc:MultiplierFactorNumeric>');
    expect(xml).toContain(
      '<cbc:Amount currencyID="COP">50.00</cbc:Amount><cbc:BaseAmount currencyID="COP">50.00</cbc:BaseAmount>'
    );
  });

  it('refuses a charge above the total on sale documents, and leaves it to DIAN on notes', () => {
    const input = makeFevWithCharges({ tipAmount: 0, serviceChargeAmount: 109, totalAmount: 217 });
    for (const kind of ['FEV', 'DEE'] as const) {
      expect(findColombiaTotalsDefect({ ...input, kind })?.reason).toBe('charge_exceeds_total');
    }
    for (const kind of ['NC', 'ND'] as const) {
      expect(findColombiaTotalsDefect({ ...input, kind })).toBeNull();
    }
    expect(findColombiaTotalsDefect({ ...input, totalAmount: 1 })?.reason).toBe(
      'monetary_total_mismatch'
    );
  });

  it('omits ChargeTotalAmount and charge AllowanceCharge when tip and serviceCharge are zero', () => {
    const xml = buildColombiaUbl21DraftXml(
      makeFevWithCharges({ tipAmount: 0, serviceChargeAmount: 0, totalAmount: 108 }),
      'f'.repeat(96),
      { mode: 'dian' }
    );
    expect(xml).not.toContain('<cbc:ChargeTotalAmount');
    expect(xml).not.toContain('<cbc:ChargeIndicator>true</cbc:ChargeIndicator>');
    expect(xml).toContain('<cbc:PayableAmount currencyID="COP">108.00</cbc:PayableAmount>');
  });

  it('rejects monetary mismatches, line-extension drift, and negative or NaN values in both DIAN and Mock adapters', async () => {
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
      // Missing tipAmount while totalAmount still includes tip => mismatch
      await expect(
        adapter.issue(
          makeFevWithCharges({ tipAmount: 0, serviceChargeAmount: 0, totalAmount: 123 })
        )
      ).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'MONETARY_TOTAL_MISMATCH',
      });

      // Negative tip or NaN must fail closed
      await expect(adapter.issue(makeFevWithCharges({ tipAmount: -5 }))).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'MONETARY_TOTAL_MISMATCH',
      });

      await expect(
        adapter.issue(makeFevWithCharges({ tipAmount: Number.NaN }))
      ).rejects.toMatchObject({
        name: 'FiscalProviderError',
        normalizedKind: 'MALFORMED_REQUEST',
        providerCode: 'MONETARY_TOTAL_MISMATCH',
      });
    }

    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it('preserves MX CFDI 4.0 SubTotal/Total parity when tip or service charge is present on a credit note', () => {
    const mxInput = makeFevWithCharges({
      source: 'return',
      kind: 'NC',
      currencyCode: 'MXN',
      localeCode: 'es-MX',
      subtotal: 100,
      ivaAmount: 16,
      incAmount: 0,
      discountAmount: 0,
      tipAmount: 10,
      serviceChargeAmount: 5,
      totalAmount: 131,
      originalCufe: '11111111-1111-4111-8111-111111111111',
      lines: [
        {
          lineNumber: 1,
          productName: 'Platillo',
          productSku: 'PLT-MX',
          unitMeasureCode: 'H87',
          quantity: 1,
          unitPrice: 100,
          discountAmount: 0,
          taxRate: 16,
          taxAmount: 16,
          taxCategoryCode: '01',
          lineTotal: 116,
        },
      ],
      tenantSettings: {
        fiscal: {
          mx: {
            enabled: true,
            rfc: 'XAXX010101000',
            regimenFiscalCode: '601',
            lugarExpedicion: '06700',
            environment: 'sandbox',
          },
        },
      },
    });
    const { xml } = serializeCfdi40(
      mxInput,
      {
        enabled: true,
        rfc: 'XAXX010101000',
        regimenFiscalCode: '601',
        lugarExpedicion: '06700',
        environment: 'sandbox',
      },
      'Restaurante MX SA de CV'
    );
    expect(xml).toContain('SubTotal="115.00"');
    expect(xml).toContain('Total="131.00"');
    expect(xml).toContain('Descripcion="Propina"');
    expect(xml).toContain('Descripcion="Cargo por servicio"');
  });
});
