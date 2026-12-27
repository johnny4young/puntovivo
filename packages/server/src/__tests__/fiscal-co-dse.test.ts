import { createHash, createSign, generateKeyPairSync } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import type { FiscalAdapterIssueInput } from '../services/fiscal/adapter.js';
import { composeCudsInput, computeCuds } from '../services/fiscal/cuds.js';
import {
  ColombiaDianAdapter,
  ColombiaMockAdapter,
  verifyDianXadesSignature,
} from '../services/fiscal/packs/co/index.js';
import { buildColombiaUbl21DraftXml } from '../services/fiscal/packs/co/ubl21-xml.js';
import { MexicoCFDIAdapter } from '../services/fiscal/packs/mx/mexico-adapter.js';
import { ChileSIIAdapter } from '../services/fiscal/packs/cl/chile-adapter.js';

function derLen(len: number): Buffer {
  if (len < 128) return Buffer.from([len]);
  const bytes: number[] = [];
  let n = len;
  while (n > 0) {
    bytes.unshift(n & 0xff);
    n >>>= 8;
  }
  return Buffer.from([0x80 | bytes.length, ...bytes]);
}
function derTlv(tag: number, value: Buffer): Buffer {
  return Buffer.concat([Buffer.from([tag]), derLen(value.length), value]);
}
function derInt(value: Buffer): Buffer {
  const padded = (value[0]! & 0x80) !== 0 ? Buffer.concat([Buffer.from([0x00]), value]) : value;
  return derTlv(0x02, padded);
}
function derOid(oid: string): Buffer {
  const parts = oid.split('.').map(Number);
  const out = [parts[0]! * 40 + parts[1]!];
  for (let i = 2; i < parts.length; i += 1) {
    let v = parts[i]!;
    const stack: number[] = [v & 0x7f];
    v >>>= 7;
    while (v > 0) {
      stack.unshift((v & 0x7f) | 0x80);
      v >>>= 7;
    }
    out.push(...stack);
  }
  return derTlv(0x06, Buffer.from(out));
}
function derUtcTime(date: Date): Buffer {
  const pad = (n: number) => String(n).padStart(2, '0');
  const str =
    String(date.getUTCFullYear()).slice(-2) +
    pad(date.getUTCMonth() + 1) +
    pad(date.getUTCDate()) +
    pad(date.getUTCHours()) +
    pad(date.getUTCMinutes()) +
    pad(date.getUTCSeconds()) +
    'Z';
  return derTlv(0x17, Buffer.from(str, 'ascii'));
}
function createTestSelfSignedCert() {
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const spkiDer = publicKey.export({ type: 'spki', format: 'der' }) as Buffer;
  const sha256WithRsaAlg = derTlv(
    0x30,
    Buffer.concat([derOid('1.2.840.113549.1.1.11'), Buffer.from([0x05, 0x00])])
  );
  const cnVal = derTlv(0x0c, Buffer.from('Puntovivo DSE Test', 'utf8'));
  const rdn = derTlv(0x31, derTlv(0x30, Buffer.concat([derOid('2.5.4.3'), cnVal])));
  const nameSeq = derTlv(0x30, rdn);
  const now = Date.now();
  const validity = derTlv(
    0x30,
    Buffer.concat([
      derUtcTime(new Date(now - 86_400_000)),
      derUtcTime(new Date(now + 365 * 86_400_000)),
    ])
  );
  const version = derTlv(0xa0, derInt(Buffer.from([0x02])));
  const serial = derInt(Buffer.from([0x01, 0x23, 0x45, 0x67]));
  const tbs = derTlv(
    0x30,
    Buffer.concat([version, serial, sha256WithRsaAlg, nameSeq, validity, nameSeq, spkiDer])
  );
  const signer = createSign('RSA-SHA256');
  signer.update(tbs);
  const sigBytes = signer.sign(privateKey);
  const sigBitString = derTlv(0x03, Buffer.concat([Buffer.from([0x00]), sigBytes]));
  const certDer = derTlv(0x30, Buffer.concat([tbs, sha256WithRsaAlg, sigBitString]));
  const certB64 = certDer
    .toString('base64')
    .match(/.{1,64}/g)!
    .join('\n');
  return {
    certificatePem: `-----BEGIN CERTIFICATE-----\n${certB64}\n-----END CERTIFICATE-----\n`,
    privateKeyPem: privateKey.export({ type: 'pkcs8', format: 'pem' }) as string,
  };
}

const CO_SETTINGS = {
  fiscal: {
    co: {
      nit: '900.373.115-3',
      softwareId: 'sw-dse-001',
      softwarePin: '75315',
      organizationType: '1',
      taxRegimeCode: '48',
      taxLevelCode: 'O-23',
      municipalityCode: '11001',
      municipalityName: 'Bogotá, D.C.',
      departmentCode: '11',
      departmentName: 'Bogotá',
      postalZone: '110111',
      addressLine: 'Calle 100 # 15-20',
      fiscalEmail: 'compras@empresa.co',
    },
  },
};

function buildDseInput(overrides: Partial<FiscalAdapterIssueInput> = {}): FiscalAdapterIssueInput {
  return {
    tenantId: 'tenant-co-1',
    tenantSettings: CO_SETTINGS,
    source: 'purchase',
    sourceId: 'pur-1',
    kind: 'DSE',
    issueDate: '2026-11-26',
    issueTime: '20:15:00-05:00',
    environment: '2',
    issuerNit: '900373115',
    issuerName: 'Comercializadora Andina S.A.S.',
    currencyCode: 'COP',
    localeCode: 'es-CO',
    paymentMethod: 'cash',
    resolution: {
      id: 'res-dse-1',
      resolutionNumber: '18764000012345',
      prefix: 'DSE',
      technicalKey: null,
      consecutive: 16,
      documentNumber: 'DSE16',
      validFrom: '2026-01-01',
      validUntil: '2026-12-31',
      fromNumber: 1,
      toNumber: 5000,
    },
    buyer: {
      taxId: '800197268',
      taxIdTypeCode: '31',
      name: 'Agricultor No Obligado',
      email: 'vendedor@campo.co',
      address: 'Vereda La Palma Km 4',
      city: 'Medellín',
      department: 'Antioquia',
      country: 'CO',
      personType: 'natural',
      isNonResident: false,
      postalCode: '050001',
      municipalityCode: '05001',
      departmentCode: '05',
      countryCode: 'CO',
    },
    subtotal: 250000,
    ivaAmount: 0,
    incAmount: 0,
    icaAmount: 0,
    discountAmount: 0,
    totalAmount: 250000,
    lines: [
      {
        lineNumber: 1,
        productName: 'Café pergamino seco',
        productSku: 'CAFE-01',
        unitMeasureCode: 'KGM',
        quantity: 25,
        unitPrice: 10000,
        discountAmount: 0,
        taxRate: 0,
        taxAmount: 0,
        taxCategoryCode: '01',
        lineTotal: 250000,
      },
    ],
    ...overrides,
  };
}

describe('Documento Soporte Electrónico (DSE) y Nota de Ajuste (NADS) — Colombia DIAN', () => {
  it('calcula el CUDS SHA-384 con el orden exacto del Anexo DS v1.1 (SNO antes de ABS y solo impuesto 01)', () => {
    const input = {
      documentNumber: 'SEDS984000001',
      issueDate: '2022-05-02',
      issueTime: '14:35:10-05:00',
      subtotal: 100000,
      ivaAmount: 0,
      totalAmount: 100000,
      supplierIdNumber: '800197268',
      acquirerNit: '900373115',
      softwarePin: '75315',
      environment: '2' as const,
    };
    const canonical = composeCudsInput(input);
    expect(canonical).toBe(
      'SEDS9840000012022-05-0214:35:10-05:00100000.00010.00100000.00800197268900373115753152'
    );
    const expectedHash = createHash('sha384').update(canonical).digest('hex');
    expect(computeCuds(input)).toBe(expectedHash);
    expect(computeCuds(input)).toHaveLength(96);
  });

  it('rechaza INC o ICA distintos de cero en DSE y NADS tanto en adaptador DIAN como mock', async () => {
    const mock = new ColombiaMockAdapter();
    await expect(
      mock.issue(
        buildDseInput({
          incAmount: 1000,
          totalAmount: 251000,
          lines: [
            {
              lineNumber: 1,
              productName: 'Café',
              productSku: 'CAFE-01',
              unitMeasureCode: 'KGM',
              quantity: 1,
              unitPrice: 250000,
              discountAmount: 0,
              taxRate: 0.4,
              taxAmount: 1000,
              taxCategoryCode: '04',
              lineTotal: 251000,
            },
          ],
        })
      )
    ).rejects.toMatchObject({ normalizedKind: 'MALFORMED_REQUEST' });

    const creds = createTestSelfSignedCert();
    const dian = new ColombiaDianAdapter({ credentials: creds });
    await expect(
      dian.issue(buildDseInput({ icaAmount: 500, totalAmount: 250500 }))
    ).rejects.toMatchObject({ normalizedKind: 'MALFORMED_REQUEST' });
  });

  it('serializa DSE UBL 2.1 con UBLVersionID, ProfileID, InvoiceTypeCode 05, CUDS-SHA384, InvoiceControl completo, partes invertidas e InvoicePeriod', () => {
    const input = buildDseInput();
    const cuds = computeCuds({
      documentNumber: input.resolution.documentNumber,
      issueDate: input.issueDate,
      issueTime: input.issueTime,
      subtotal: input.subtotal,
      ivaAmount: input.ivaAmount,
      totalAmount: input.totalAmount,
      supplierIdNumber: input.buyer.taxId,
      acquirerNit: input.issuerNit,
      softwarePin: '75315',
      environment: input.environment,
    });
    const xml = buildColombiaUbl21DraftXml(input, cuds, {
      mode: 'dian',
      dsePeriodDate: '2026-11-26',
    });

    expect(xml).toContain('<cbc:UBLVersionID>UBL 2.1</cbc:UBLVersionID>');
    expect(xml).toContain('<cbc:CustomizationID>10</cbc:CustomizationID>');
    expect(xml).toContain(
      '<cbc:ProfileID>DIAN 2.1: documento soporte en adquisiciones efectuadas a no obligados a facturar.</cbc:ProfileID>'
    );
    expect(xml).toContain('<cbc:InvoiceTypeCode>05</cbc:InvoiceTypeCode>');
    expect(xml).toContain(`schemeName="CUDS-SHA384">${cuds}</cbc:UUID>`);
    // InvoiceControl completo con los 4 bloques DSAB07-12
    expect(xml).toContain('<sts:InvoiceAuthorization>18764000012345</sts:InvoiceAuthorization>');
    expect(xml).toContain(
      '<sts:AuthorizationPeriod><cbc:StartDate>2026-01-01</cbc:StartDate><cbc:EndDate>2026-12-31</cbc:EndDate></sts:AuthorizationPeriod>'
    );
    expect(xml).toContain(
      '<sts:AuthorizedInvoices><sts:Prefix>DSE</sts:Prefix><sts:From>1</sts:From><sts:To>5000</sts:To></sts:AuthorizedInvoices>'
    );
    // SoftwareProvider sigue siendo el adquirente (ABS / tenant)
    expect(xml).toMatch(/<sts:SoftwareProvider>[\s\S]*?>900373115<\/sts:ProviderID>/);
    // AccountingSupplierParty = vendedor SNO (800197268, Medellín 05001)
    expect(xml).toMatch(
      /<cac:AccountingSupplierParty>[\s\S]*?Agricultor No Obligado[\s\S]*?>05001<\/cbc:ID>[\s\S]*?>050001<\/cbc:PostalZone>[\s\S]*?>800197268<\/cbc:CompanyID>[\s\S]*?<\/cac:AccountingSupplierParty>/
    );
    // AccountingCustomerParty = adquirente ABS (900373115, Comercializadora Andina)
    expect(xml).toMatch(
      /<cac:AccountingCustomerParty>[\s\S]*?Comercializadora Andina S\.A\.S\.[\s\S]*?>900373115<\/cbc:CompanyID>[\s\S]*?<\/cac:AccountingCustomerParty>/
    );
    // InvoicePeriod inmediatamente después de LineExtensionAmount
    expect(xml).toContain(
      '<cbc:LineExtensionAmount currencyID="COP">250000.00</cbc:LineExtensionAmount>' +
        '<cac:InvoicePeriod><cbc:StartDate>2026-11-26</cbc:StartDate><cbc:DescriptionCode>1</cbc:DescriptionCode><cbc:Description>Por operación</cbc:Description></cac:InvoicePeriod>'
    );
  });

  it('firma DSE con hora Bogotá -05:00 igual a InvoicePeriod.StartDate incluso a las 20:00 Bogotá y usa nombre de archivo ds + hex', async () => {
    const creds = createTestSelfSignedCert();
    // 2026-11-27T01:30:00.000Z === 2026-11-26T20:30:00-05:00 (día anterior en Bogotá)
    const eightThirtyPmBogota = new Date('2026-11-27T01:30:00.000Z');
    let sentBody = '';
    const fetchMock: typeof fetch = async (_url, init) => {
      sentBody = String(init?.body ?? '');
      return new Response(
        `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><SendBillSyncResponse xmlns="http://wcf.dian.colombia"><SendBillSyncResult xmlns:b="http://schemas.datacontract.org/2004/07/DianResponse"><b:IsValid>true</b:IsValid><b:StatusCode>00</b:StatusCode><b:StatusDescription>Procesado Correctamente.</b:StatusDescription></SendBillSyncResult></SendBillSyncResponse></s:Body></s:Envelope>`,
        { status: 200 }
      );
    };

    const adapter = new ColombiaDianAdapter({
      credentials: creds,
      endpointOverride: 'https://vpfe-hab.dian.gov.co/WcfDianCustomerServices.svc',
      fetchImpl: fetchMock,
      now: () => eightThirtyPmBogota,
    });
    const result = await adapter.issue(buildDseInput());

    expect(result.status).toBe('accepted');
    expect(result.xmlRef).toBeTruthy();
    // Filename Annex §8.4: ds + 0900373115 + 000 + 26 + 00000010 (16 in hex)
    expect(sentBody).toContain('ds09003731150002600000010.zip');
    expect(result.xmlRef).toContain(
      '<xades:SigningTime>2026-11-26T20:30:00-05:00</xades:SigningTime>'
    );
    expect(result.xmlRef).toContain('<cac:InvoicePeriod><cbc:StartDate>2026-11-26</cbc:StartDate>');
    const verified = verifyDianXadesSignature(result.xmlRef!);
    expect(verified.valid).toBe(true);
  });

  it('serializa y firma NADS UBL 2.1 con CreditNoteTypeCode 95, ProfileID oficial, CUDS-SHA384 sin DocumentTypeCode 20, CustomizationID 11 para no residente y nombre nas', async () => {
    const creds = createTestSelfSignedCert();
    let sentBody = '';
    const fetchMock: typeof fetch = async (_url, init) => {
      sentBody = String(init?.body ?? '');
      return new Response(
        `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><SendBillSyncResponse xmlns="http://wcf.dian.colombia"><SendBillSyncResult xmlns:b="http://schemas.datacontract.org/2004/07/DianResponse"><b:IsValid>true</b:IsValid><b:StatusCode>00</b:StatusCode><b:StatusDescription>Procesado Correctamente.</b:StatusDescription></SendBillSyncResult></SendBillSyncResponse></s:Body></s:Envelope>`,
        { status: 200 }
      );
    };

    const originalCuds = 'a'.repeat(96);
    const nadsInput = buildDseInput({
      source: 'purchase_return',
      sourceId: 'pret-1',
      kind: 'NADS',
      resolution: {
        id: 'res-nads-1',
        resolutionNumber: 'NADS-INTERNAL-S1',
        prefix: 'NA',
        technicalKey: null,
        consecutive: 3,
        documentNumber: 'NA3',
        validFrom: '2026-01-01',
        validUntil: '2036-01-01',
        fromNumber: 1,
        toNumber: 99999999,
      },
      buyer: {
        taxId: 'US-998877',
        taxIdTypeCode: '50',
        name: 'Foreign Supplier LLC',
        email: 'billing@foreign.example',
        address: '100 Main St',
        city: 'Miami',
        department: 'FL',
        country: 'US',
        personType: 'legal',
        isNonResident: true,
        countryCode: 'US',
      },
      originalKind: 'DSE',
      originalCufe: originalCuds,
      originalDocumentNumber: 'DSE16',
      originalIssueDate: '2026-11-26',
      correctionConceptCode: '2',
      correctionDescription: 'Anulación total de compra',
    });

    const adapter = new ColombiaDianAdapter({
      credentials: creds,
      endpointOverride: 'https://vpfe-hab.dian.gov.co/WcfDianCustomerServices.svc',
      fetchImpl: fetchMock,
      now: () => new Date('2026-11-26T15:00:00.000Z'),
    });
    const result = await adapter.issue(nadsInput);

    expect(result.status).toBe('accepted');
    expect(sentBody).toContain('nas09003731150002600000003.zip');
    expect(result.xmlRef).toContain('<cbc:UBLVersionID>UBL 2.1</cbc:UBLVersionID>');
    expect(result.xmlRef).toContain('<cbc:CustomizationID>11</cbc:CustomizationID>');
    expect(result.xmlRef).toContain(
      '<cbc:ProfileID>DIAN 2.1: Nota de ajuste al documento soporte en adquisiciones efectuadas a sujetos no obligados a expedir factura o documento equivalente</cbc:ProfileID>'
    );
    expect(result.xmlRef).toContain('<cbc:CreditNoteTypeCode>95</cbc:CreditNoteTypeCode>');
    expect(result.xmlRef).not.toContain('<sts:InvoiceControl>');
    expect(result.xmlRef).not.toContain('<cac:InvoicePeriod>');
    expect(result.xmlRef).toContain(
      `<cbc:UUID schemeName="CUDS-SHA384">${originalCuds}</cbc:UUID>`
    );
    expect(result.xmlRef).not.toContain('<cbc:DocumentTypeCode>20</cbc:DocumentTypeCode>');
    expect(result.xmlRef).toContain('<cbc:ResponseCode>2</cbc:ResponseCode>');
    expect(verifyDianXadesSignature(result.xmlRef!).valid).toBe(true);
  });

  it('en falla transitoria de DIAN reintenta DSE sin contingencia 03/04/08 y los packs MX/CL rechazan DSE/NADS', async () => {
    const creds = createTestSelfSignedCert();
    const dian = new ColombiaDianAdapter({
      credentials: creds,
      endpointOverride: 'https://vpfe-hab.dian.gov.co/WcfDianCustomerServices.svc',
      fetchImpl: async () => new Response('Unavailable', { status: 503 }),
    });
    await expect(dian.issue(buildDseInput())).rejects.toMatchObject({
      normalizedKind: 'PROVIDER_5XX',
      providerCode: 'DIAN_HTTP_503',
    });

    const mx = new MexicoCFDIAdapter();
    await expect(mx.issue(buildDseInput())).rejects.toMatchObject({
      normalizedKind: 'MALFORMED_REQUEST',
    });

    const cl = new ChileSIIAdapter();
    await expect(cl.issue(buildDseInput({ kind: 'NADS' }))).rejects.toMatchObject({
      normalizedKind: 'MALFORMED_REQUEST',
    });
  });
});
