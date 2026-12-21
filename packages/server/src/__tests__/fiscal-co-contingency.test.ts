/**
 * DIAN contingency type 03 vs 04 classification, numbering, deadline & report tests (#665).
 */
import { createSign, generateKeyPairSync } from 'node:crypto';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  fiscalDocuments,
  fiscalNumberingResolutions,
  fiscalOutbox,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import { appRouter } from '../trpc/router.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';
import { parseContingencySummary } from '../trpc/routers/reports/fiscal.js';
import {
  __clearFiscalAdapterOverridesForTest,
  __setFiscalAdapterForTest,
} from '../services/fiscal/registry.js';
import { getDefaultFiscalWorker } from '../services/fiscal/fiscal-worker.js';
import {
  ColombiaDianAdapter,
  computeDianContingencyDeadline,
} from '../services/fiscal/packs/co/dian-adapter.js';
import {
  mergeCoFiscalSettingsIntoTenantSettings,
  readCoFiscalSettings,
} from '../services/fiscal/packs/co/settings.js';
import { computeCude } from '../services/fiscal/cude.js';
import type {
  FiscalAdapter,
  FiscalAdapterIssueInput,
  FiscalAdapterIssueResult,
} from '../services/fiscal/adapter.js';

function derLen(len: number): Buffer {
  if (len < 0x80) return Buffer.from([len]);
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
function createTestSelfSignedCert(args: { notBefore: Date; notAfter: Date; cn?: string }) {
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const spkiDer = publicKey.export({ type: 'spki', format: 'der' }) as Buffer;
  const sha256WithRsaAlg = derTlv(
    0x30,
    Buffer.concat([derOid('1.2.840.113549.1.1.11'), Buffer.from([0x05, 0x00])])
  );
  const cnVal = derTlv(0x0c, Buffer.from(args.cn ?? 'Puntovivo DIAN Test', 'utf8'));
  const rdn = derTlv(0x31, derTlv(0x30, Buffer.concat([derOid('2.5.4.3'), cnVal])));
  const nameSeq = derTlv(0x30, rdn);
  const validity = derTlv(
    0x30,
    Buffer.concat([derUtcTime(args.notBefore), derUtcTime(args.notAfter)])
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
  const certificatePem = `-----BEGIN CERTIFICATE-----\n${certB64}\n-----END CERTIFICATE-----\n`;
  const privateKeyPem = privateKey.export({ type: 'pkcs8', format: 'pem' }) as string;
  return { certificatePem, privateKeyPem };
}

const testCert = createTestSelfSignedCert({
  notBefore: new Date('2025-01-01T00:00:00Z'),
  notAfter: new Date('2030-01-01T00:00:00Z'),
});

function makeFevInput(overrides: Partial<FiscalAdapterIssueInput> = {}): FiscalAdapterIssueInput {
  return {
    tenantId: 'tenant-co-665',
    source: 'sale',
    sourceId: 'sale-665',
    kind: 'FEV',
    issueDate: '2026-11-26',
    issueTime: '14:30:00-05:00',
    environment: '2',
    issuerNit: '900373115-3',
    issuerName: 'Comercializadora Andina SAS',
    currencyCode: 'COP',
    localeCode: 'es-CO',
    paymentMethod: 'cash',
    resolution: {
      id: 'res-fev-1',
      resolutionNumber: '18764000001234',
      prefix: 'SETP',
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      consecutive: 990000001,
      documentNumber: 'SETP990000001',
    },
    buyer: {
      taxId: '800123456-5',
      taxIdTypeCode: '31',
      name: 'Cliente Empresarial SAS',
      email: 'compras@cliente.co',
      address: 'Calle 100 # 10-20',
      city: 'Bogota',
      department: 'Bogota D.C.',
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
        productName: 'Producto de prueba',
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
    tenantSettings: {
      fiscal: {
        co: {
          nit: '900373115-3',
          softwareId: 'sw-co-665',
          softwarePin: '12345',
        },
      },
    },
    ...overrides,
  };
}

const CONTINGENCY_RANGE = {
  contingencyResolutionNumber: '18764000009999',
  contingencyPrefix: 'CONT',
  contingencyRangeFrom: 1,
  contingencyRangeTo: 500,
  contingencyCurrentNumber: 41,
};

function makeInputWithCo(
  co: Record<string, unknown>,
  overrides: Partial<FiscalAdapterIssueInput> = {}
): FiscalAdapterIssueInput {
  return makeFevInput({
    tenantSettings: {
      fiscal: {
        co: { nit: '900373115-3', softwareId: 'sw-co-665', softwarePin: '12345', ...co },
      },
    },
    ...overrides,
  });
}

const soap = (body: string) =>
  new Response(
    `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body>${body}</s:Body></s:Envelope>`,
    { status: 200, headers: { 'Content-Type': 'application/soap+xml; charset=utf-8' } }
  );
const alreadyReceived = () =>
  soap(
    '<SendBillSyncResponse><SendBillSyncResult><b:ErrorMessage><c:string>Regla: 90, Rechazo: Documento procesado anteriormente.</c:string></b:ErrorMessage><b:IsValid>false</b:IsValid><b:StatusCode>99</b:StatusCode></SendBillSyncResult></SendBillSyncResponse>'
  );
const confirmed = () =>
  soap(
    '<GetStatusResponse><GetStatusResult><b:IsValid>true</b:IsValid><b:StatusCode>00</b:StatusCode></GetStatusResult></GetStatusResponse>'
  );
const down = () => new Response('Service Unavailable', { status: 503 });
const offline = () => {
  throw new TypeError('fetch failed', { cause: { code: 'ENOTFOUND' } });
};

function adapterAnswering(...steps: Array<() => Response>) {
  const fetchSpy = vi.fn(async () => (steps.length > 1 ? steps.shift()! : steps[0]!)());
  const adapter = new ColombiaDianAdapter({
    credentials: testCert,
    fetchImpl: fetchSpy as unknown as typeof fetch,
    now: () => new Date('2026-11-26T14:30:00Z'),
  });
  return { adapter, fetchSpy };
}

describe('DIAN contingency types', () => {
  it('signs a POS document as type 08 and never signs a note during a DIAN outage', async () => {
    const dee = await adapterAnswering(down).adapter.issue(makeFevInput({ kind: 'DEE' }));
    expect(dee.providerResponse).toMatchObject({ contingencyType: '08' });
    expect(dee.xmlRef).toContain('<cbc:InvoiceTypeCode>08</cbc:InvoiceTypeCode>');
    expect(dee.xmlRef).toContain('<cbc:DocumentTypeCode>08</cbc:DocumentTypeCode>');

    const note = {
      kind: 'NC' as const,
      source: 'return' as const,
      originalCufe: 'b'.repeat(96),
      originalKind: 'FEV' as const,
      originalDocumentNumber: 'SETP990000007',
      correctionConceptCode: '1',
    };
    for (const co of [{}, { dianOutageDeclared: true }]) {
      await expect(
        adapterAnswering(down).adapter.issue(makeInputWithCo(co, note))
      ).rejects.toMatchObject({ normalizedKind: 'PROVIDER_5XX' });
    }
  });

  it('keeps the ordinary number of an invoice when the issuer has no contingency range', async () => {
    for (const co of [{}, { ...CONTINGENCY_RANGE, contingencyCurrentNumber: 500 }]) {
      await expect(
        adapterAnswering(offline).adapter.issue(makeInputWithCo(co))
      ).rejects.toMatchObject({
        normalizedKind: 'PROVIDER_5XX',
        providerCode: 'ISSUER_NETWORK_UNAVAILABLE',
      });
    }
  });

  it('does not take a contingency number while DIAN may hold the first submission', async () => {
    const timeout = () => {
      throw new DOMException('The operation timed out.', 'TimeoutError');
    };
    await expect(
      adapterAnswering(timeout).adapter.issue(makeInputWithCo(CONTINGENCY_RANGE))
    ).rejects.toMatchObject({ providerCode: 'SUBMISSION_UNCONFIRMED' });
    await expect(
      adapterAnswering(offline).adapter.issue(
        makeInputWithCo(CONTINGENCY_RANGE, { submissionUnconfirmed: true })
      )
    ).rejects.toMatchObject({ providerCode: 'SUBMISSION_UNCONFIRMED' });
  });

  it.each([
    [down, 'dian_outage'],
    [offline, 'issuer_outage'],
  ])('names who was down when a status or a retransmission fails', async (answer, cause) => {
    const failure = { normalizedKind: 'PROVIDER_5XX', details: { contingencyCause: cause } };
    await expect(
      adapterAnswering(answer).adapter.fetchStatus('a'.repeat(96), { environment: '2' })
    ).rejects.toMatchObject(failure);
    await expect(
      adapterAnswering(answer).adapter.transmitSignedContingencyXml({
        signedXml: '<Invoice/>',
        cufe: 'a'.repeat(96),
        environment: '2',
        kind: 'FEV',
        issuerNit: '900373115-3',
        consecutive: 1,
      })
    ).rejects.toMatchObject(failure);
  });

  it('signs under a known outage without calling DIAN', async () => {
    const { adapter, fetchSpy } = adapterAnswering(confirmed);
    const signed = await adapter.issue(
      makeFevInput({
        knownOutage: {
          cause: 'dian_outage',
          reasonCode: 'DIAN_HTTP_503',
          startedAtIso: '2026-11-26T13:00:00.000Z',
        },
      })
    );
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(signed).toMatchObject({
      status: 'contingency',
      providerResponse: {
        contingencyType: '04',
        contingencyReason: 'DIAN_HTTP_503',
        contingencyStartedAt: '2026-11-26T13:00:00.000Z',
      },
    });
  });

  it('confirms a number DIAN already holds instead of rejecting the document', async () => {
    const first = await adapterAnswering(alreadyReceived, confirmed).adapter.issue(makeFevInput());
    expect(first.status).toBe('accepted');

    const signed = {
      signedXml: '<Invoice/>',
      cufe: 'c'.repeat(96),
      environment: '2' as const,
      kind: 'FEV' as const,
      issuerNit: '900373115-3',
      consecutive: 42,
      previousProviderResponse: { contingencyType: '04' },
    };
    const retried = await adapterAnswering(
      alreadyReceived,
      confirmed
    ).adapter.transmitSignedContingencyXml(signed);
    expect(retried).toMatchObject({
      status: 'accepted',
      providerResponse: { contingencyType: '04' },
    });

    await expect(
      adapterAnswering(alreadyReceived, down).adapter.transmitSignedContingencyXml(signed)
    ).rejects.toMatchObject({ providerCode: 'DIAN_STATUS_UNCONFIRMED' });
    await expect(
      adapterAnswering(offline).adapter.transmitSignedContingencyXml(signed)
    ).rejects.toMatchObject({ normalizedKind: 'PROVIDER_5XX' });
  });

  it('classifies DIAN 503 service unavailable as type 04 (dian_outage) and never emits 08', async () => {
    const dian503: typeof fetch = async () => new Response('Service Unavailable', { status: 503 });
    const adapter = new ColombiaDianAdapter({
      credentials: testCert,
      fetchImpl: dian503,
      now: () => new Date('2026-11-26T14:30:00Z'),
    });

    const result = await adapter.issue(makeFevInput());
    expect(result.status).toBe('contingency');
    expect(result.providerResponse).toMatchObject({
      contingencyType: '04',
      contingencyCause: 'dian_outage',
      contingencyReason: 'DIAN_HTTP_503',
    });
    expect(result.xmlRef).toContain('<cbc:InvoiceTypeCode>04</cbc:InvoiceTypeCode>');
    expect(result.xmlRef).toContain('CONTINGENCIA_TIPO_04 (DIAN)');
    expect(result.xmlRef).not.toContain('CONTINGENCIA_TIPO_08');
  });

  it('routes admin-declared DIAN outage directly to type 04 without hitting SOAP network', async () => {
    const fetchSpy = vi.fn();
    const adapter = new ColombiaDianAdapter({
      credentials: testCert,
      fetchImpl: fetchSpy as unknown as typeof fetch,
      now: () => new Date('2026-11-26T16:00:00Z'),
    });

    const result = await adapter.issue(
      makeFevInput({
        tenantSettings: {
          fiscal: {
            co: {
              nit: '900373115-3',
              softwareId: 'sw-co-665',
              softwarePin: '12345',
              dianOutageDeclared: true,
              dianOutageStartedAt: '2026-11-26T15:00:00.000Z',
            },
          },
        },
      })
    );

    expect(fetchSpy).not.toHaveBeenCalled();
    expect(result.status).toBe('contingency');
    expect(result.providerResponse).toMatchObject({
      contingencyType: '04',
      contingencyCause: 'dian_outage',
      contingencyReason: 'DIAN_OUTAGE_DECLARED',
      contingencyStartedAt: '2026-11-26T15:00:00.000Z',
      contingencyDeadlineAt: '2026-11-28T15:00:00.000Z',
    });
    expect(result.xmlRef).toContain('<cbc:InvoiceTypeCode>04</cbc:InvoiceTypeCode>');
  });

  it('numbers type 03 from its own range and hashes it with the software PIN', async () => {
    const input = makeInputWithCo(CONTINGENCY_RANGE);
    const result = await adapterAnswering(offline).adapter.issue(input);

    expect(result.cufe).toBe(
      computeCude({
        documentNumber: 'CONT42',
        issueDate: input.issueDate,
        issueTime: input.issueTime,
        subtotal: input.subtotal,
        ivaAmount: input.ivaAmount,
        incAmount: input.incAmount,
        icaAmount: input.icaAmount,
        totalAmount: input.totalAmount,
        issuerNit: '900373115',
        buyerIdNumber: '800123456',
        environment: '2',
        softwarePin: '12345',
      })
    );
    expect(result.providerResponse).toMatchObject({
      contingencyType: '03',
      contingencyCause: 'issuer_outage',
      contingencyReason: 'ISSUER_NETWORK_UNAVAILABLE',
      contingencyDocumentNumber: 'CONT42',
      contingencyConsecutive: 42,
      contingencyResolutionNumber: '18764000009999',
      contingencyDeadlineAt: '2026-11-28T14:30:00.000Z',
    });
    for (const fragment of [
      '<cbc:InvoiceTypeCode>03</cbc:InvoiceTypeCode>',
      'schemeName="CUDE-SHA384"',
      'CONTINGENCIA_TIPO_03 (EMISOR)',
      '<cac:AdditionalDocumentReference><cbc:ID>CONT42</cbc:ID>',
      '<sts:InvoiceAuthorization>18764000009999</sts:InvoiceAuthorization>',
      '<sts:Prefix>CONT</sts:Prefix>',
    ]) {
      expect(result.xmlRef).toContain(fragment);
    }
  });

  it('computes 48-hour deadline from serviceRestoredAt when available, otherwise startedAt', () => {
    const provisional = computeDianContingencyDeadline('2026-11-26T10:00:00.000Z', null);
    expect(provisional).toEqual({
      deadlineAtIso: '2026-11-28T10:00:00.000Z',
      deadlineBasis: 'contingency_started',
    });

    const restored = computeDianContingencyDeadline(
      '2026-11-26T10:00:00.000Z',
      '2026-11-26T18:00:00.000Z'
    );
    expect(restored).toEqual({
      deadlineAtIso: '2026-11-28T18:00:00.000Z',
      deadlineBasis: 'service_restored',
    });
  });

  it('summarizes signed contingencies only, and expires them once DIAN is back', () => {
    const past = '2020-01-01T00:00:00.000Z';
    const dian04 = { contingencyType: '04', contingencyCause: 'dian_outage' };

    // A document that only waits for a retry has no legal deadline.
    expect(parseContingencySummary('contingency', past, null)).toBeNull();
    expect(parseContingencySummary('contingency', past, { contingencyType: '08' })).toMatchObject({
      typeCode: 'legacy_08',
      isExpired: false,
    });
    expect(
      parseContingencySummary('contingency', past, { ...dian04, contingencyType: '08' })?.typeCode
    ).toBe('08');

    expect(parseContingencySummary('contingency', past, dian04)?.isExpired).toBe(false);
    const restored = { ...dian04, serviceRestoredAt: past };
    expect(parseContingencySummary('contingency', past, restored)).toMatchObject({
      deadlineAt: '2020-01-03T00:00:00.000Z',
      isExpired: true,
    });
    expect(parseContingencySummary('accepted', past, restored)?.isExpired).toBe(false);
  });
});

describe('DIAN contingency worker retransmission and settings restoration', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let userId: string;
  let userEmail: string;
  let siteId: string;
  let resolutionId: string;

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:' });
    const db = getDatabase();
    const seededTenant = await db.select().from(tenants).get();
    if (!seededTenant) throw new Error('Expected seeded tenant');
    tenantId = seededTenant.id;
    const seededUser = await db.select().from(users).where(eq(users.tenantId, tenantId)).get();
    if (!seededUser) throw new Error('Expected seeded user');
    userId = seededUser.id;
    userEmail = seededUser.email;
    const seededSite = await db.select().from(sites).where(eq(sites.tenantId, tenantId)).get();
    if (!seededSite) throw new Error('Expected seeded site');
    siteId = seededSite.id;

    await db
      .update(tenants)
      .set({
        settings: {
          ...((seededTenant.settings as Record<string, unknown>) ?? {}),
          fiscal_dian_enabled: true,
          fiscal: {
            co: {
              nit: '900373115-3',
              softwareId: 'sw-co-665',
              softwarePin: '12345',
              dianOutageDeclared: true,
              dianOutageStartedAt: '2026-11-26T10:00:00.000Z',
              contingencyResolutionNumber: '18764000009999',
              contingencyPrefix: 'CONT',
              contingencyRangeFrom: 1,
              contingencyRangeTo: 50,
              contingencyCurrentNumber: 10,
            },
          },
        },
      })
      .where(eq(tenants.id, tenantId));

    const localeNow = new Date().toISOString();
    await db
      .insert(tenantLocaleSettings)
      .values({
        tenantId,
        countryCode: 'CO',
        localeOverride: null,
        currencyOverride: null,
        timezoneOverride: null,
        firstDayOfWeekOverride: null,
        updatedAt: localeNow,
      })
      .onConflictDoUpdate({
        target: tenantLocaleSettings.tenantId,
        set: { countryCode: 'CO', updatedAt: localeNow },
      });

    resolutionId = `res-665-${nanoid(6)}`;
    await db.insert(fiscalNumberingResolutions).values({
      id: resolutionId,
      tenantId,
      siteId,
      kind: 'FEV',
      prefix: 'SETP',
      resolutionNumber: '18760000001',
      fromNumber: 990000000,
      toNumber: 995000000,
      currentNumber: 990000010,
      validFrom: '2026-01-01T00:00:00.000Z',
      validUntil: '2027-12-31T23:59:59.000Z',
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      isActive: true,
    });
  });

  afterAll(async () => {
    __clearFiscalAdapterOverridesForTest();
    await server.close();
  });

  it('validates the contingency range and frees the held documents when DIAN is back', async () => {
    const db = getDatabase();
    const fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      siteId,
      deviceId: 'dev-665',
      defaultRole: 'admin',
    });
    const caller = appRouter.createCaller(fresh());

    // Reject inverted range (from > to).
    await expect(
      caller.fiscalSettings.updateCo({
        contingencyRangeFrom: 100,
        contingencyRangeTo: 50,
      })
    ).rejects.toThrow();
    await expect(caller.fiscalSettings.updateCo({ contingencyPrefix: null })).rejects.toThrow(
      /needs a resolution/
    );

    // Seed one open type 04 doc and one open type 03 doc.
    const doc04Id = `doc04-${nanoid(6)}`;
    const doc03Id = `doc03-${nanoid(6)}`;
    const outbox04Id = `ob04-${nanoid(6)}`;
    const outbox03Id = `ob03-${nanoid(6)}`;
    const nowIso = '2026-11-26T10:05:00.000Z';

    for (const [docId, outboxId, cType, cause, consecutive] of [
      [doc04Id, outbox04Id, '04', 'dian_outage', 990000001],
      [doc03Id, outbox03Id, '03', 'issuer_outage', 990000002],
    ] as const) {
      await db.insert(fiscalDocuments).values({
        id: docId,
        tenantId,
        source: 'sale',
        sourceId: `sale-${docId}`,
        kind: 'FEV',
        resolutionId,
        consecutive,
        documentNumber: cType === '04' ? `SETP${consecutive}` : 'CONT11',
        cufe: `${docId}-cufe`,
        status: 'contingency',
        buyerTaxId: '222222222222',
        buyerCountryCode: 'CO',
        buyerTaxIdTypeCode: '13',
        buyerName: 'Consumidor Final',
        subtotal: 10000,
        taxAmount: 1900,
        totalAmount: 11900,
        currencyCode: 'COP',
        localeCode: 'es-CO',
        providerId: 'co-dian-direct',
        providerResponse: {
          contingencyType: cType,
          contingencyCause: cause,
          contingencyStartedAt: nowIso,
          contingencyDeadlineAt: '2026-11-28T10:05:00.000Z',
          contingencyDeadlineBasis: 'contingency_started',
        },
        emittedByUserId: userId,
        emittedAt: nowIso,
      });
      await db.insert(fiscalOutbox).values({
        id: outboxId,
        tenantId,
        fiscalDocumentId: docId,
        providerId: 'co-dian-direct',
        status: 'dead_letter',
        attempts: 5,
        payload: {},
      });
    }

    // Update range + clear dianOutageDeclared (true -> false triggers restoration).
    const tickSpy = vi
      .spyOn(getDefaultFiscalWorker()!, 'tickOnce')
      .mockResolvedValueOnce({ processed: false });
    const probeSpy = vi.spyOn(getDefaultFiscalWorker()!, 'allowProbeNow');
    await caller.fiscalSettings.updateCo({
      contingencyRangeFrom: 200,
      contingencyRangeTo: 300,
      dianOutageDeclared: false,
    });
    expect(tickSpy).toHaveBeenCalledWith(tenantId);
    expect(probeSpy).toHaveBeenCalledWith(tenantId);
    tickSpy.mockRestore();
    probeSpy.mockRestore();

    const [updatedTenant] = await db.select().from(tenants).where(eq(tenants.id, tenantId));
    const co = (updatedTenant?.settings as Record<string, Record<string, Record<string, unknown>>>)
      ?.fiscal?.co;
    expect(co?.dianOutageDeclared).toBe(false);
    // The same authorization keeps counting, so no number is issued twice.
    expect(co?.contingencyCurrentNumber).toBe(10);

    const [doc04] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, doc04Id));
    const [doc03] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, doc03Id));
    expect((doc04?.providerResponse as Record<string, unknown>)?.serviceRestoredAt).toBeTruthy();
    expect((doc04?.providerResponse as Record<string, unknown>)?.contingencyDeadlineBasis).toBe(
      'service_restored'
    );
    expect((doc03?.providerResponse as Record<string, unknown>)?.serviceRestoredAt).toBeUndefined();

    const [ob04] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outbox04Id));
    const [ob03] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outbox03Id));
    expect(ob04?.status).toBe('contingency');
    expect(ob04?.attempts).toBe(0);
    // The declared outage held it too; its deadline does not depend on DIAN.
    expect(ob03?.status).toBe('contingency');

    await caller.fiscalSettings.updateCo({ contingencyPrefix: 'CONTB' });
    const reset = await db.select().from(tenants).where(eq(tenants.id, tenantId)).get();
    expect(readCoFiscalSettings(reset!.settings).contingencyCurrentNumber).toBeNull();

    // Clean up test 1 outbox rows so test 2 claims only its own row.
    await db.delete(fiscalOutbox).where(eq(fiscalOutbox.tenantId, tenantId));
  });

  it('keeps contingency outbox non-terminal, advances contingency cursor, and retransmits signed XML on retry', async () => {
    const db = getDatabase();
    const issueSpy = vi.fn<FiscalAdapter['issue']>();
    const transmitSpy = vi.fn<NonNullable<FiscalAdapter['transmitSignedContingencyXml']>>();

    const signedContingencyXml =
      '<?xml version="1.0"?><Invoice><cbc:ID>CONT200</cbc:ID><cbc:InvoiceTypeCode>03</cbc:InvoiceTypeCode></Invoice>';
    issueSpy.mockResolvedValueOnce({
      cufe: 'cufe-cont-200',
      status: 'contingency',
      providerId: 'co-dian-direct',
      xmlRef: signedContingencyXml,
      providerResponse: {
        contingencyType: '03',
        contingencyCause: 'issuer_outage',
        contingencyDocumentNumber: 'CONT200',
        contingencyConsecutive: 200,
        contingencyStartedAt: '2026-11-26T12:00:00.000Z',
        contingencyDeadlineAt: '2026-11-28T12:00:00.000Z',
        contingencyDeadlineBasis: 'contingency_started',
      },
    } satisfies FiscalAdapterIssueResult);
    transmitSpy.mockResolvedValueOnce({
      cufe: 'cufe-cont-200',
      status: 'accepted',
      providerId: 'co-dian-direct',
      xmlRef: signedContingencyXml,
      providerResponse: {
        contingencyType: '03',
        contingencyCause: 'issuer_outage',
        retransmitted: true,
      },
    });

    const stubAdapter: FiscalAdapter = {
      providerId: 'co-dian-direct',
      countryCode: 'CO',
      maturity: 'certified',
      capabilities: { supportsVoid: true, supportsDebitNote: true, supportsFetchStatus: true },
      validateConfig: async () => ({ ok: true, issues: [] }),
      issue: issueSpy,
      voidDocument: async () => {
        throw new Error('unused');
      },
      fetchStatus: async () => {
        throw new Error('unused');
      },
      transmitSignedContingencyXml: transmitSpy,
    };
    __setFiscalAdapterForTest('CO', stubAdapter);

    const docId = `doc-w-${nanoid(6)}`;
    const outboxId = `ob-w-${nanoid(6)}`;
    const adapterInput = makeFevInput({
      tenantId,
      environment: '2',
      resolution: {
        id: resolutionId,
        resolutionNumber: '18760000001',
        prefix: 'SETP',
        technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
        consecutive: 990000011,
        documentNumber: 'SETP990000011',
      },
    });

    await db.insert(fiscalDocuments).values({
      id: docId,
      tenantId,
      source: 'sale',
      sourceId: `sale-${docId}`,
      kind: 'FEV',
      resolutionId,
      consecutive: 990000011,
      documentNumber: 'SETP990000011',
      cufe: `pending-cufe-${docId}`,
      status: 'pending',
      buyerTaxId: '800123456',
      buyerCountryCode: 'CO',
      buyerTaxIdTypeCode: '31',
      buyerName: 'Cliente',
      subtotal: 10000,
      taxAmount: 1900,
      totalAmount: 11900,
      currencyCode: 'COP',
      localeCode: 'es-CO',
      providerId: 'co-dian-direct',
      emittedByUserId: userId,
      emittedAt: '2026-11-26T12:00:00.000Z',
    });
    await db.insert(fiscalOutbox).values({
      id: outboxId,
      tenantId,
      fiscalDocumentId: docId,
      providerId: 'co-dian-direct',
      status: 'queued',
      attempts: 0,
      lastError: {
        errorCode: 'NETWORK_TIMEOUT',
        providerMessage: 'Fiscal adapter call exceeded 10000ms',
        recoverable: true,
      },
      payload: {
        countryCode: 'CO',
        providerId: 'co-dian-direct',
        fiscalDocumentId: docId,
        adapterInput,
      } as unknown as Record<string, unknown>,
    });

    const worker = getDefaultFiscalWorker();
    expect(worker).toBeTruthy();

    await worker!.tickOnce(tenantId);

    // 1. Outbox stays non-terminal, doc saved signed XML & CONT200, cursor advanced to 200.
    const [obAfter1] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    const [docAfter1] = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, docId));
    const [tenAfter1] = await db.select().from(tenants).where(eq(tenants.id, tenantId));
    expect(obAfter1).toMatchObject({ status: 'contingency', attempts: 0 });
    expect(docAfter1?.status).toBe('contingency');
    expect(docAfter1?.documentNumber).toBe('CONT200');
    expect(docAfter1?.xmlRef).toBe(signedContingencyXml);
    expect(
      (tenAfter1?.settings as Record<string, Record<string, Record<string, unknown>>>)?.fiscal?.co
        ?.contingencyCurrentNumber
    ).toBe(200);
    expect(issueSpy).toHaveBeenCalledTimes(1);

    // The earlier attempt timed out, so the adapter must know DIAN may hold it.
    expect(issueSpy.mock.calls[0]![0].submissionUnconfirmed).toBe(true);

    const declareOutage = async (declared: boolean) => {
      const tenant = await db.select().from(tenants).where(eq(tenants.id, tenantId)).get();
      await db
        .update(tenants)
        .set({
          settings: mergeCoFiscalSettingsIntoTenantSettings(
            tenant!.settings as Record<string, unknown>,
            { dianOutageDeclared: declared }
          ),
        })
        .where(eq(tenants.id, tenantId));
    };
    // 2. A declared outage holds the signed document: it is neither sent nor signed again.
    await declareOutage(true);
    await db
      .update(fiscalOutbox)
      .set({ nextRetryAt: new Date(Date.now() - 1000).toISOString() })
      .where(eq(fiscalOutbox.id, outboxId));
    await worker!.tickOnce(tenantId);
    expect(issueSpy).toHaveBeenCalledTimes(1);
    expect(transmitSpy).not.toHaveBeenCalled();
    const held = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId)).get();
    expect(held).toMatchObject({ documentNumber: 'CONT200', xmlRef: signedContingencyXml });
    await declareOutage(false);

    // 3. Once it is over, the retry sends the signed XML instead of issuing again.
    worker!.allowProbeNow(tenantId);
    await db
      .update(fiscalOutbox)
      .set({ nextRetryAt: new Date(Date.now() - 1000).toISOString() })
      .where(eq(fiscalOutbox.id, outboxId));
    await worker!.tickOnce(tenantId);

    const [obAfter2] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    const [docAfter2] = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, docId));
    expect(issueSpy).toHaveBeenCalledTimes(1);
    expect(transmitSpy).toHaveBeenCalledTimes(1);
    expect(obAfter2?.status).toBe('accepted');
    expect(docAfter2?.status).toBe('accepted');
  });

  it('skips contingency numbers another document already carries before signing', async () => {
    const db = getDatabase();
    const issueSpy = vi.fn<FiscalAdapter['issue']>();
    issueSpy.mockResolvedValue({
      cufe: 'cufe-cont-23',
      status: 'contingency',
      providerId: 'co-dian-direct',
      xmlRef: '<Invoice><cbc:ID>CONT23</cbc:ID></Invoice>',
      providerResponse: {
        contingencyType: '03',
        contingencyCause: 'issuer_outage',
        contingencyDocumentNumber: 'CONT23',
        contingencyConsecutive: 23,
        contingencyStartedAt: '2026-11-26T12:00:00.000Z',
      },
    } satisfies FiscalAdapterIssueResult);
    __setFiscalAdapterForTest('CO', {
      providerId: 'co-dian-direct',
      countryCode: 'CO',
      maturity: 'certified',
      capabilities: { supportsVoid: true, supportsDebitNote: true, supportsFetchStatus: true },
      validateConfig: async () => ({ ok: true, issues: [] }),
      issue: issueSpy,
      voidDocument: async () => {
        throw new Error('unused');
      },
      fetchStatus: async () => {
        throw new Error('unused');
      },
      transmitSignedContingencyXml: vi.fn(),
    });

    const documentRow = (id: string, documentNumber: string, consecutive: number) => ({
      id,
      tenantId,
      source: 'sale' as const,
      sourceId: `sale-${id}`,
      kind: 'FEV' as const,
      resolutionId,
      consecutive,
      documentNumber,
      cufe: `pending-cufe-${id}`,
      status: 'pending' as const,
      buyerTaxId: '800123456',
      buyerCountryCode: 'CO',
      buyerTaxIdTypeCode: '31',
      buyerName: 'Cliente',
      subtotal: 10000,
      taxAmount: 1900,
      totalAmount: 11900,
      currencyCode: 'COP',
      localeCode: 'es-CO',
      providerId: 'co-dian-direct',
      emittedByUserId: userId,
      emittedAt: '2026-11-26T12:00:00.000Z',
    });
    // A registry range that shares the contingency prefix already printed CONT21 and CONT22.
    for (const consecutive of [21, 22]) {
      await db
        .insert(fiscalDocuments)
        .values(documentRow(`doc-t-${nanoid(6)}`, `CONT${consecutive}`, consecutive));
    }
    const live = db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!.settings;
    await db
      .update(tenants)
      .set({
        settings: mergeCoFiscalSettingsIntoTenantSettings(live as Record<string, unknown>, {
          contingencyResolutionNumber: '18764000009999',
          contingencyPrefix: 'CONT',
          contingencyRangeFrom: 1,
          contingencyRangeTo: 50,
          contingencyCurrentNumber: 20,
        }),
      })
      .where(eq(tenants.id, tenantId));
    const docId = `doc-t-${nanoid(6)}`;
    await db.insert(fiscalDocuments).values(documentRow(docId, 'SETP990000012', 990000012));
    const outboxId = `ob-t-${nanoid(6)}`;
    await db.insert(fiscalOutbox).values({
      id: outboxId,
      tenantId,
      fiscalDocumentId: docId,
      providerId: 'co-dian-direct',
      status: 'queued',
      attempts: 0,
      payload: {
        countryCode: 'CO',
        providerId: 'co-dian-direct',
        fiscalDocumentId: docId,
        adapterInput: makeFevInput({
          tenantId,
          environment: '2',
          resolution: {
            id: resolutionId,
            resolutionNumber: '18760000001',
            prefix: 'SETP',
            technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
            consecutive: 990000012,
            documentNumber: 'SETP990000012',
          },
        }),
      } as unknown as Record<string, unknown>,
    });
    const cursor = () =>
      readCoFiscalSettings(
        db.select().from(tenants).where(eq(tenants.id, tenantId)).get()!.settings as Record<
          string,
          unknown
        >
      ).contingencyCurrentNumber;
    const worker = getDefaultFiscalWorker()!;
    worker.allowProbeNow(tenantId);
    await worker.tickOnce(tenantId);

    expect(issueSpy).toHaveBeenCalledTimes(1);
    const signedWith = issueSpy.mock.calls[0]![0].tenantSettings as Record<string, unknown>;
    expect(readCoFiscalSettings(signedWith).contingencyCurrentNumber).toBe(22);
    const outbox = db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId)).get();
    expect(outbox).toMatchObject({
      status: 'contingency',
      lastError: { details: { providerCode: 'CONTINGENCY_PENDING' } },
    });
    const doc = db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId)).get();
    expect(doc).toMatchObject({ documentNumber: 'CONT23', consecutive: 23 });
    expect(cursor()).toBe(23);
  });
});
