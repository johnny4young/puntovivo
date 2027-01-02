/**
 * DIAN UBL 2.1 mandatory issuer, buyer, PaymentMeans, and DEE POS groups.
 */
import { describe, expect, it, vi } from 'vitest';
import { paymentMethodEnum } from '../db/schema.js';
import type { FiscalAdapterIssueInput } from '../services/fiscal/adapter.js';
import {
  buildColombiaUbl21DraftXml,
  mapPaymentMethodToDianPaymentMeans,
} from '../services/fiscal/packs/co/ubl21-xml.js';
import { ColombiaDianAdapter } from '../services/fiscal/packs/co/dian-adapter.js';
import {
  normalizeDianTaxLevelCode,
  validateCoEmissionConfig,
  readCoFiscalSettings,
} from '../services/fiscal/packs/co/settings.js';
import { CONSUMIDOR_FINAL } from '../services/fiscal/cufe.js';
import { withLiveFiscalSecrets } from '../services/fiscal/issuer-context.js';

const COMPLETE_CO_SETTINGS = {
  fiscal_dian_enabled: true,
  fiscal: {
    co: {
      nit: '900373115-3',
      environment: 'produccion',
      softwareId: 'sw-co-ubl',
      softwarePin: '54321',
      organizationType: '1',
      taxLevelCode: 'O-47',
      taxRegimeCode: '48',
      municipalityCode: '11001',
      municipalityName: 'Bogotá, D.C.',
      departmentCode: '11',
      departmentName: 'Bogotá',
      addressLine: 'Cra 7 # 71-21',
      postalZone: '110221',
      merchantRegistration: '0123456-78',
      fiscalEmail: 'facturacion@empresa.co',
    },
  },
};

function makeInput(overrides: Partial<FiscalAdapterIssueInput> = {}): FiscalAdapterIssueInput {
  return {
    tenantId: 'tenant-co-ubl',
    source: 'sale',
    sourceId: 'sale-ubl',
    kind: 'FEV',
    issueDate: '2026-11-26',
    issueTime: '14:30:00-05:00',
    environment: '1',
    issuerNit: '900373115',
    issuerName: 'Comercializadora Andina SAS',
    currencyCode: 'COP',
    localeCode: 'es-CO',
    paymentMethod: 'card',
    resolution: {
      id: 'res-1',
      resolutionNumber: '18764000001234',
      prefix: 'FEV',
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      consecutive: 1001,
      documentNumber: 'FEV1001',
    },
    buyer: {
      taxId: '800123456',
      taxIdTypeCode: '31',
      name: 'Cliente Empresarial SAS',
      email: 'compras@cliente.co',
      address: 'Calle 100 # 10-20',
      city: 'Bogotá',
      department: 'Bogotá',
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
        productName: 'Producto 1',
        productSku: 'SKU-1',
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
    tenantSettings: COMPLETE_CO_SETTINGS,
    ...overrides,
  };
}

/** Verify strict UBL 2.1 XSD child ordering for DIAN Invoice/CreditNote/DebitNote. */
function assertOrderedTags(xml: string, tags: string[]): void {
  let prevIndex = -1;
  for (const tag of tags) {
    const idx = xml.indexOf(tag, prevIndex + 1);
    expect(idx, `Expected ${tag} after index ${prevIndex}`).toBeGreaterThan(prevIndex);
    prevIndex = idx;
  }
}

describe('DIAN UBL 2.1 mandatory issuer, buyer, PaymentMeans, and DEE POS groups', () => {
  it.each([
    ['FEV', undefined],
    ['DEE', undefined],
    ['NC', 'FEV'],
    ['ND', 'FEV'],
    ['NC', 'DEE'],
    ['ND', 'DEE'],
  ] as const)(
    'declares the UBL version literal the DIAN requires on %s for %s',
    (kind, original) => {
      const xml = buildColombiaUbl21DraftXml(
        makeInput({
          kind,
          ...(original
            ? {
                source: 'return',
                originalCufe: 'a'.repeat(96),
                originalKind: original,
                originalDocumentNumber: 'DOC1001',
                correctionConceptCode: '1',
              }
            : {}),
        }),
        'b'.repeat(96),
        { mode: 'dian' }
      );

      expect(xml).toContain('<cbc:UBLVersionID>UBL 2.1</cbc:UBLVersionID>');
    }
  );

  it('emits full AccountingSupplierParty, AccountingCustomerParty, and PaymentMeans in strict UBL 2.1 XSD order for FEV, NC, and ND', () => {
    for (const kind of ['FEV', 'NC', 'ND'] as const) {
      const xml = buildColombiaUbl21DraftXml(
        makeInput({
          kind,
          ...(kind !== 'FEV'
            ? {
                source: 'return',
                originalCufe: 'a'.repeat(96),
                originalKind: 'FEV',
                originalDocumentNumber: 'FEV1001',
                correctionConceptCode: '1',
              }
            : {}),
        }),
        'b'.repeat(96),
        { mode: 'dian' }
      );

      assertOrderedTags(xml, [
        '<ext:UBLExtensions>',
        '<cbc:UBLVersionID>UBL 2.1</cbc:UBLVersionID>',
        '<cac:AccountingSupplierParty>',
        '<cbc:AdditionalAccountID>1</cbc:AdditionalAccountID>',
        '<cac:PhysicalLocation>',
        '<cbc:ID>11001</cbc:ID>',
        '<cbc:CountrySubentityCode>11</cbc:CountrySubentityCode>',
        '<cac:PartyTaxScheme>',
        '<cbc:TaxLevelCode listName="48">O-47</cbc:TaxLevelCode>',
        '<cac:RegistrationAddress>',
        '<cac:PartyLegalEntity>',
        '<cac:CorporateRegistrationScheme>',
        '<cbc:Name>0123456-78</cbc:Name>',
        '<cac:Contact><cbc:ElectronicMail>facturacion@empresa.co</cbc:ElectronicMail></cac:Contact>',
        '</cac:AccountingSupplierParty>',
        '<cac:AccountingCustomerParty>',
        '<cbc:AdditionalAccountID>1</cbc:AdditionalAccountID>',
        '<cbc:TaxLevelCode listName="48">R-99-PN</cbc:TaxLevelCode>',
        '<cac:PartyLegalEntity>',
        '<cac:Contact><cbc:ElectronicMail>compras@cliente.co</cbc:ElectronicMail></cac:Contact>',
        '</cac:AccountingCustomerParty>',
        '<cac:PaymentMeans>',
        '<cbc:ID>1</cbc:ID>',
        '<cbc:PaymentMeansCode>48</cbc:PaymentMeansCode>',
        '</cac:PaymentMeans>',
        '<cac:TaxTotal>',
        kind === 'ND' ? '<cac:RequestedMonetaryTotal>' : '<cac:LegalMonetaryTotal>',
      ]);
      const buyer = xml.slice(xml.indexOf('<cac:AccountingCustomerParty>'));
      expect(buyer).not.toContain('<cac:RegistrationAddress>');
      expect(buyer).not.toContain('<cac:PhysicalLocation>');
    }

    // DebitNote with header allowance places AllowanceCharge BEFORE PaymentMeans (UBL DebitNote-2 XSD).
    const ndWithAllowance = buildColombiaUbl21DraftXml(
      makeInput({
        kind: 'ND',
        source: 'return',
        originalCufe: 'a'.repeat(96),
        originalKind: 'FEV',
        originalDocumentNumber: 'FEV1001',
        correctionConceptCode: '1',
        discountAmount: 10,
      }),
      'b'.repeat(96),
      { mode: 'dian' }
    );
    assertOrderedTags(ndWithAllowance, [
      '<cac:AllowanceCharge>',
      '<cac:PaymentMeans>',
      '<cac:TaxTotal>',
      '<cac:RequestedMonetaryTotal>',
    ]);
  });

  it('emits DEE POS 1.0 groups and normalizes a legacy consumidor final row stored as type 31 to Persona Natural type 13 / regime 49 / ZZ', () => {
    const cfXml = buildColombiaUbl21DraftXml(
      makeInput({
        kind: 'DEE',
        paymentMethod: 'cash',
        buyer: {
          taxId: CONSUMIDOR_FINAL.taxId,
          taxIdTypeCode: '31',
          name: CONSUMIDOR_FINAL.name,
          email: 'alguien@correo.co',
          address: null,
          city: null,
          department: null,
          country: 'Colombia',
        },
      }),
      'c'.repeat(96),
      { mode: 'dian' }
    );

    expect(cfXml).not.toContain('alguien@correo.co');
    for (const group of ['FabricanteSoftware', 'BeneficiosComprador', 'PuntoVenta']) {
      expect(cfXml).toContain(`<ext:UBLExtension><ext:ExtensionContent><${group}>`);
    }
    expect(cfXml).toContain(
      '<cac:AccountingCustomerParty><cbc:AdditionalAccountID>2</cbc:AdditionalAccountID>'
    );
    expect(cfXml).toMatch(
      /<cac:PartyIdentification><cbc:ID [^>]*schemeName="13"[^>]*>222222222222<\/cbc:ID>/
    );
    expect(cfXml).toContain('<cbc:TaxLevelCode listName="49">R-99-PN</cbc:TaxLevelCode>');
    expect(cfXml).toContain(
      '<cac:TaxScheme><cbc:ID>ZZ</cbc:ID><cbc:Name>No aplica</cbc:Name></cac:TaxScheme>'
    );
    expect(cfXml).not.toContain('schemeName="31">222222222222');

    const identifiedDeeXml = buildColombiaUbl21DraftXml(
      makeInput({
        kind: 'DEE',
        buyer: {
          taxId: '800123456',
          taxIdTypeCode: '31',
          name: 'Cliente Empresarial SAS',
          email: 'compras@cliente.co',
          address: 'Calle 100 # 10-20',
          city: 'Bogotá',
          department: 'Bogotá',
          country: 'Colombia',
        },
        posRegister: {
          registerName: 'Caja 2 & barra',
          cashierName: 'Ana Ruiz',
          siteName: 'N'.repeat(120),
        },
      }),
      'c'.repeat(96),
      { mode: 'dian' }
    );
    expect(identifiedDeeXml).toContain('<Name>PlacaCaja</Name><Value>Caja 2 &amp; barra</Value>');
    expect(identifiedDeeXml).toContain('<Name>Cajero</Name><Value>Ana Ruiz</Value>');
    expect(identifiedDeeXml).toContain(
      `<Name>UbicaciónCaja</Name><Value>${'N'.repeat(100)}</Value>`
    );
    const buyer = identifiedDeeXml.slice(
      identifiedDeeXml.indexOf('<cac:AccountingCustomerParty>'),
      identifiedDeeXml.indexOf('</cac:AccountingCustomerParty>')
    );
    expect(buyer).toContain('<cac:PartyIdentification>');
    expect(buyer).toContain('<cac:TaxScheme><cbc:ID>ZZ</cbc:ID>');
    expect(buyer).not.toContain('<cac:TaxScheme><cbc:ID>01</cbc:ID>');
  });

  it('normalizes tax responsibilities and refuses codes outside the DIAN list', () => {
    expect(normalizeDianTaxLevelCode(' O-13 ; O-15;O-13;')).toBe('O-13;O-15');
    expect(normalizeDianTaxLevelCode('O-13;O-99')).toBeNull();
    expect(normalizeDianTaxLevelCode(' ; ')).toBeNull();
  });

  it('asigna a cada medio que una venta puede guardar su código de la tabla 13.3.4.2', () => {
    const declared = Object.fromEntries(
      paymentMethodEnum.map(method => {
        const { paymentFormId, paymentMeansCode } = mapPaymentMethodToDianPaymentMeans(method);
        return [method, [paymentFormId, paymentMeansCode]];
      })
    );
    expect(declared).toEqual({
      cash: ['1', '10'],
      card: ['1', '48'],
      transfer: ['1', '47'],
      credit: ['2', 'ZZZ'],
      loyalty: ['1', 'ZZZ'],
      store_credit: ['1', 'ZZZ'],
      other: ['1', 'ZZZ'],
    });
  });

  it.each([
    ['el vencimiento acordado de una venta', 'sale', '2026-12-26', '2026-12-26'],
    // Payloads frozen before the field existed keep what they always declared.
    ['la emisión si no hay vencimiento congelado', 'sale', undefined, '2026-11-26'],
    ['la emisión de una venta emitida después del plazo', 'sale', '2026-10-31', '2026-11-26'],
    ['el vencimiento ya pasado que repite una nota', 'void', '2026-10-31', '2026-10-31'],
  ] as const)('declara %s', (_label, source, creditDueDate, declared) => {
    const creditXml = buildColombiaUbl21DraftXml(
      makeInput({ source, paymentMethod: 'credit', creditDueDate }),
      'd'.repeat(96),
      { mode: 'dian' }
    );
    expect(creditXml).toContain(
      `<cac:PaymentMeans><cbc:ID>2</cbc:ID><cbc:PaymentMeansCode>ZZZ</cbc:PaymentMeansCode><cbc:PaymentDueDate>${declared}</cbc:PaymentDueDate></cac:PaymentMeans>`
    );
  });

  it('blocks production emission with a clear error when issuer tax responsibilities or DANE address are missing', async () => {
    const incompleteSettings = {
      fiscal_dian_enabled: true,
      fiscal: {
        co: {
          nit: '900373115-3',
          environment: 'produccion',
          softwareId: 'sw-co-ubl',
          softwarePin: '54321',
        },
      },
    };
    const validation = validateCoEmissionConfig(readCoFiscalSettings(incompleteSettings));
    expect(validation.ok).toBe(false);
    expect(validation.issues.map(i => i.code)).toEqual(
      expect.arrayContaining([
        'MISSING_ORGANIZATION_TYPE',
        'MISSING_TAX_LEVEL_CODE',
        'MISSING_ISSUER_ADDRESS',
      ])
    );

    const fetchSpy = vi.fn();
    const fakeKeyHeader = ['-----BEGIN', 'PRIVATE KEY-----'].join(' ');
    const fakeKeyFooter = ['-----END', 'PRIVATE KEY-----'].join(' ');
    const adapter = new ColombiaDianAdapter({
      credentials: {
        certificatePem: '-----BEGIN CERTIFICATE-----\nFAKE\n-----END CERTIFICATE-----',
        privateKeyPem: `${fakeKeyHeader}\nFAKE\n${fakeKeyFooter}`,
      },
      fetchImpl: fetchSpy as unknown as typeof fetch,
    });

    await expect(
      adapter.issue(makeInput({ environment: '1', tenantSettings: incompleteSettings }))
    ).rejects.toMatchObject({
      name: 'FiscalProviderError',
      // A numbered document must survive until the profile is completed.
      normalizedKind: 'UNKNOWN',
      providerCode: 'INCOMPLETE_ISSUER_FISCAL_PROFILE',
    });
    expect(fetchSpy).not.toHaveBeenCalled();

    // Mismatched DANE municipality vs department is rejected in production.
    const mismatchedDane = validateCoEmissionConfig(
      readCoFiscalSettings({
        fiscal: {
          co: {
            ...COMPLETE_CO_SETTINGS.fiscal.co,
            municipalityCode: '05001',
            departmentCode: '11',
          },
        },
      })
    );
    expect(mismatchedDane.ok).toBe(false);
    expect(mismatchedDane.issues.map(i => i.code)).toContain('MISSING_ISSUER_ADDRESS');

    // Live issuer profile fields overlay onto frozen outbox settings on retry.
    const hydrated = withLiveFiscalSecrets(
      { fiscal: { co: { nit: '900373115-3', environment: 'produccion', softwareId: 'sw-1' } } },
      COMPLETE_CO_SETTINGS
    );
    expect(readCoFiscalSettings(hydrated).municipalityCode).toBe('11001');
    expect(readCoFiscalSettings(hydrated).organizationType).toBe('1');

    // A frozen address is never completed with lines of the new one.
    const moved = withLiveFiscalSecrets(
      { fiscal: { co: { municipalityCode: '05001', departmentCode: '05' } } },
      COMPLETE_CO_SETTINGS
    );
    expect(readCoFiscalSettings(moved)).toMatchObject({
      municipalityCode: '05001',
      addressLine: null,
      fiscalEmail: 'facturacion@empresa.co',
    });
  });

  it.each([
    ['49', 8, '04', 'INC'],
    ['49', 0, 'ZZ', 'No aplica'],
    ['48', 8, '01', 'IVA'],
  ])(
    'declares the issuer tax of regime %s with INC %d as %s',
    (taxRegimeCode, incAmount, code, name) => {
      const inc = incAmount > 0;
      const base = makeInput();
      const { co } = COMPLETE_CO_SETTINGS.fiscal;
      const xml = buildColombiaUbl21DraftXml(
        makeInput({
          tenantSettings: { fiscal_dian_enabled: true, fiscal: { co: { ...co, taxRegimeCode } } },
          ivaAmount: 0,
          incAmount,
          totalAmount: 100 + incAmount,
          lines: [
            {
              ...base.lines[0]!,
              taxRate: incAmount,
              taxAmount: incAmount,
              taxCategoryCode: inc ? '04' : '01',
              lineTotal: 100 + incAmount,
            },
          ],
        }),
        'DEMO-CUFE'
      );
      const issuer = /<cac:AccountingSupplierParty>.*<\/cac:AccountingSupplierParty>/.exec(xml)![0];
      expect(issuer).toContain(
        `<cac:TaxScheme><cbc:ID>${code}</cbc:ID><cbc:Name>${name}</cbc:Name></cac:TaxScheme>`
      );
    }
  );
});
