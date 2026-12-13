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
import { __withExpectedTestLogs } from '../logging/logger.js';
import {
  ColombiaDianAdapter,
  computeDianContingencyDeadline,
} from '../services/fiscal/packs/co/dian-adapter.js';
import { buildColombiaUbl21DraftXml } from '../services/fiscal/packs/co/ubl21-xml.js';
import { computeCufe } from '../services/fiscal/cufe.js';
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

describe('DIAN contingency type 03 vs 04 (#665)', () => {
  it('classifies local network/DNS failure as type 03 (issuer_outage) and never emits 08', async () => {
    const dnsFailure: typeof fetch = async () => {
      throw new TypeError('getaddrinfo ENOTFOUND vpfe-hab.dian.gov.co');
    };
    const adapter = new ColombiaDianAdapter({
      credentials: testCert,
      fetchImpl: dnsFailure,
      now: () => new Date('2026-11-26T14:30:00Z'),
    });

    const result = await adapter.issue(makeFevInput());
    expect(result.status).toBe('contingency');
    expect(result.providerResponse).toMatchObject({
      contingencyType: '03',
      contingencyCause: 'issuer_outage',
      contingencyReason: 'ISSUER_NETWORK_UNAVAILABLE',
      contingencyStartedAt: '2026-11-26T14:30:00.000Z',
      serviceRestoredAt: null,
      contingencyDeadlineAt: '2026-11-28T14:30:00.000Z',
      contingencyDeadlineBasis: 'contingency_started',
    });
    expect(result.xmlRef).toContain('<cbc:InvoiceTypeCode>03</cbc:InvoiceTypeCode>');
    expect(result.xmlRef).toContain('CONTINGENCIA_TIPO_03 (EMISOR)');
    expect(result.xmlRef).not.toContain('CONTINGENCIA_TIPO_08');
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

  it('uses dedicated contingency type 03 numbering range when configured and recomputes CUFE', async () => {
    const netErr: typeof fetch = async () => {
      throw new TypeError('connect ENETUNREACH');
    };
    const adapter = new ColombiaDianAdapter({
      credentials: testCert,
      fetchImpl: netErr,
      now: () => new Date('2026-11-26T14:30:00Z'),
    });

    const input = makeFevInput({
      tenantSettings: {
        fiscal: {
          co: {
            nit: '900373115-3',
            softwareId: 'sw-co-665',
            softwarePin: '12345',
            contingencyResolutionNumber: '18764000009999',
            contingencyPrefix: 'CONT',
            contingencyRangeFrom: 1,
            contingencyRangeTo: 500,
            contingencyCurrentNumber: 41,
          },
        },
      },
    });
    const result = await adapter.issue(input);

    const expectedCufe = computeCufe({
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
      technicalKey: input.resolution.technicalKey!,
    });

    expect(result.cufe).toBe(expectedCufe);
    expect(result.providerResponse).toMatchObject({
      contingencyType: '03',
      contingencyDocumentNumber: 'CONT42',
      contingencyResolutionNumber: '18764000009999',
    });
    expect(result.xmlRef).toContain('<cbc:ID>CONT42</cbc:ID>');
    expect(result.xmlRef).toContain(
      '<sts:InvoiceAuthorization>18764000009999</sts:InvoiceAuthorization>'
    );
    expect(result.xmlRef).toContain('<sts:Prefix>CONT</sts:Prefix>');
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

    const xml = buildColombiaUbl21DraftXml(makeFevInput(), 'a'.repeat(96), {
      mode: 'dian',
      contingency: {
        typeCode: '04',
        cause: 'dian_outage',
        reason: 'DIAN_HTTP_503',
        startedAtIso: '2026-11-26T10:00:00.000Z',
        serviceRestoredAtIso: '2026-11-26T18:00:00.000Z',
        deadlineAtIso: restored.deadlineAtIso ?? undefined,
      },
    });
    expect(xml).toContain('<cbc:InvoiceTypeCode>04</cbc:InvoiceTypeCode>');
    expect(xml).toContain('Restablecimiento: 2026-11-26T18:00:00.000Z');
    expect(xml).toContain('Plazo 48h: 2026-11-28T18:00:00.000Z');
  });

  it('normalizes contingency summary safely for 03, 04, legacy 08, unclassified, non-CO and settled docs', () => {
    const pastIso = '2020-01-01T00:00:00.000Z';
    const pastDeadline = '2020-01-03T00:00:00.000Z';

    // Non-CO document without DIAN contingency metadata returns null.
    expect(parseContingencySummary('contingency', pastIso, {}, 'es-MX')).toBeNull();

    // Legacy 08 historical row surfaces as legacy_08 without inventing 03.
    const legacy = parseContingencySummary(
      'contingency',
      pastIso,
      { contingencyType: '08', reason: 'LEGACY' },
      'es-CO'
    );
    expect(legacy?.typeCode).toBe('legacy_08');
    expect(legacy?.isExpired).toBe(false);

    // Unclassified CO contingency row stays unclassified.
    const unclassified = parseContingencySummary('contingency', pastIso, {}, 'es-CO');
    expect(unclassified?.typeCode).toBe('unclassified');
    expect(unclassified?.isExpired).toBe(false);

    // Open type 04 with service_restored past deadline IS expired.
    const expired04 = parseContingencySummary(
      'contingency',
      pastIso,
      {
        contingencyType: '04',
        contingencyCause: 'dian_outage',
        serviceRestoredAt: pastIso,
        contingencyDeadlineAt: pastDeadline,
        contingencyDeadlineBasis: 'service_restored',
      },
      'es-CO'
    );
    expect(expired04?.typeCode).toBe('04');
    expect(expired04?.isExpired).toBe(true);

    // Settled (accepted) document with past deadline is NEVER flagged as expired.
    const settled04 = parseContingencySummary(
      'accepted',
      pastIso,
      {
        contingencyType: '04',
        contingencyCause: 'dian_outage',
        serviceRestoredAt: pastIso,
        contingencyDeadlineAt: pastDeadline,
        contingencyDeadlineBasis: 'service_restored',
      },
      'es-CO'
    );
    expect(settled04?.isExpired).toBe(false);
  });
});

describe('DIAN contingency worker retransmission & settings restoration (#665)', () => {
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

  it('validates contingency range, resets cursor on range change, and scopes outage restoration to open type 04 docs only', async () => {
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
    await caller.fiscalSettings.updateCo({
      contingencyRangeFrom: 200,
      contingencyRangeTo: 300,
      dianOutageDeclared: false,
    });
    expect(tickSpy).toHaveBeenCalledWith(tenantId);
    tickSpy.mockRestore();

    const [updatedTenant] = await db.select().from(tenants).where(eq(tenants.id, tenantId));
    const co = (updatedTenant?.settings as Record<string, Record<string, Record<string, unknown>>>)
      ?.fiscal?.co;
    expect(co?.dianOutageDeclared).toBe(false);
    expect(co?.contingencyCurrentNumber).toBeNull();

    const [doc04] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, doc04Id));
    const [doc03] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, doc03Id));
    expect((doc04?.providerResponse as Record<string, unknown>)?.serviceRestoredAt).toBeTruthy();
    expect((doc04?.providerResponse as Record<string, unknown>)?.contingencyDeadlineBasis).toBe(
      'service_restored'
    );
    expect((doc03?.providerResponse as Record<string, unknown>)?.serviceRestoredAt).toBeUndefined();

    const [ob04] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outbox04Id));
    const [ob03] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outbox03Id));
    expect(ob04?.status).toBe('queued');
    expect(ob04?.attempts).toBe(0);
    expect(ob03?.status).toBe('dead_letter');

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
      payload: {
        countryCode: 'CO',
        providerId: 'co-dian-direct',
        fiscalDocumentId: docId,
        adapterInput,
      } as unknown as Record<string, unknown>,
    });

    const worker = getDefaultFiscalWorker();
    expect(worker).toBeTruthy();

    await __withExpectedTestLogs(
      [{ level: 'warn', module: 'fiscal-outbox-worker', message: 'outbox row failed' }],
      async () => {
        await worker!.tickOnce(tenantId);
      }
    );

    // 1. Outbox stays non-terminal ('retrying'), doc saved signed XML & CONT200, cursor advanced to 200.
    const [obAfter1] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    const [docAfter1] = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, docId));
    const [tenAfter1] = await db.select().from(tenants).where(eq(tenants.id, tenantId));
    expect(obAfter1?.status).toBe('retrying');
    expect(docAfter1?.status).toBe('contingency');
    expect(docAfter1?.documentNumber).toBe('CONT200');
    expect(docAfter1?.xmlRef).toBe(signedContingencyXml);
    expect(
      (tenAfter1?.settings as Record<string, Record<string, Record<string, unknown>>>)?.fiscal?.co
        ?.contingencyCurrentNumber
    ).toBe(200);
    expect(issueSpy).toHaveBeenCalledTimes(1);

    // 2. Make outbox due immediately and tick again: must call transmitSignedContingencyXml, NOT issue.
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
});
