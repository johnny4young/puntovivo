import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { eq } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { createServer, type PuntovivoServer } from '../index.js';
import { getDatabase } from '../db/index.js';
import {
  auditLogs,
  cashSessions,
  companies,
  customers,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  fiscalOutbox,
  products,
  saleItems,
  sales,
  sites,
  tenantLocaleSettings,
  tenants,
  users,
} from '../db/schema.js';
import type {
  FiscalAdapter,
  FiscalAdapterIssueInput,
  FiscalAdapterIssueResult,
} from '../services/fiscal/adapter.js';
import { FiscalProviderError } from '../services/fiscal/errors.js';
import { createFiscalWorker, getDefaultFiscalWorker } from '../services/fiscal/fiscal-worker.js';
import { withLiveFiscalSecrets } from '../services/fiscal/issuer-context.js';
import {
  enqueueFiscalEmission,
  insertFiscalIntentInTransaction,
  materializeFiscalEmissionIntent,
  prepareSaleFiscalIntent,
  rearmClockSkewBlockedIntents,
} from '../services/fiscal/orchestrator.js';
import { splitIssueTimestamp } from '../services/fiscal/orchestrator/helpers.js';
import {
  evaluateFiscalClockSkew,
  recordCoClockSkewMeasurement,
  type DianClockSkewSample,
} from '../services/fiscal/packs/co/clock-skew.js';
import {
  DianSoapClient,
  probeDianServerClock,
} from '../services/fiscal/packs/co/dian-soap-client.js';
import { ColombiaDianAdapter } from '../services/fiscal/packs/co/dian-adapter.js';
import { readCoFiscalSettings } from '../services/fiscal/packs/co/settings.js';
import { appRouter } from '../trpc/router.js';
import type { Context } from '../trpc/context.js';
import { generateKeyPairSync, createSign } from 'node:crypto';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import Database from 'better-sqlite3';
import { resolveOriginalSaleFiscalDocument } from '../services/fiscal/orchestrator/helpers.js';
import { declaredDueDate } from '../services/fiscal/packs/co/ubl21-xml.js';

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
function makeSelfSignedTestCreds(): { certificatePem: string; privateKeyPem: string } {
  const { publicKey, privateKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const spkiDer = publicKey.export({ type: 'spki', format: 'der' }) as Buffer;
  const sha256WithRsaAlg = derTlv(
    0x30,
    Buffer.concat([derOid('1.2.840.113549.1.1.11'), Buffer.from([0x05, 0x00])])
  );
  const cnVal = derTlv(0x0c, Buffer.from('Puntovivo DIAN Clock Test', 'utf8'));
  const rdn = derTlv(0x31, derTlv(0x30, Buffer.concat([derOid('2.5.4.3'), cnVal])));
  const nameSeq = derTlv(0x30, rdn);
  const validity = derTlv(
    0x30,
    Buffer.concat([
      derUtcTime(new Date('2025-01-01T00:00:00Z')),
      derUtcTime(new Date('2030-01-01T00:00:00Z')),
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
  const certificatePem = `-----BEGIN CERTIFICATE-----\n${certB64}\n-----END CERTIFICATE-----\n`;
  const privateKeyPem = privateKey.export({ type: 'pkcs8', format: 'pem' }) as string;
  return { certificatePem, privateKeyPem };
}

describe('evaluateFiscalClockSkew (pure)', () => {
  const baseNow = Date.parse('2026-12-20T12:00:00.000Z');

  it('returns unknown when unmeasured (purely offline)', () => {
    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: null,
        lastClockSkewMeasuredAt: null,
        nowMs: baseNow,
      })
    ).toEqual({ state: 'unknown', stale: false });
  });

  it('classifies ok (30s), warn (90s), and blocked (10m)', () => {
    const measuredAt = new Date(baseNow - 10_000).toISOString();
    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 30_000,
        lastClockSkewMeasuredAt: measuredAt,
        nowMs: baseNow,
      })
    ).toMatchObject({ state: 'ok', stale: false });

    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: -90_000,
        lastClockSkewMeasuredAt: measuredAt,
        nowMs: baseNow,
      })
    ).toMatchObject({ state: 'warn', stale: false });

    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 600_000,
        lastClockSkewMeasuredAt: measuredAt,
        nowMs: baseNow,
      })
    ).toMatchObject({ state: 'blocked', stale: false, reason: 'skew_exceeded' });
  });

  it('marks measurements >15m stale while keeping blocked state intact', () => {
    const measuredAt = new Date(baseNow - 20 * 60_000).toISOString();
    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 600_000,
        lastClockSkewMeasuredAt: measuredAt,
        nowMs: baseNow,
      })
    ).toMatchObject({ state: 'blocked', stale: true, reason: 'skew_exceeded' });
  });

  it('blocks a backward clock jump (>60s) but keeps an idle till on its last skew', () => {
    const futureMeasured = new Date(baseNow + 120_000).toISOString();
    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 0,
        lastClockSkewMeasuredAt: futureMeasured,
        nowMs: baseNow,
      })
    ).toMatchObject({ state: 'blocked', stale: true, reason: 'clock_jumped_backward' });

    const eightDaysAgo = new Date(baseNow - 8 * 24 * 60 * 60_000).toISOString();
    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 2_000,
        lastClockSkewMeasuredAt: eightDaysAgo,
        nowMs: baseNow,
      })
    ).toEqual({ state: 'ok', stale: true, absSkewMs: 2_000 });
  });
  it('does not read a clock corrected toward DIAN time as a backward jump', () => {
    const measuredAtMs = baseNow;
    expect(
      evaluateFiscalClockSkew({
        lastClockSkewMs: 120_000,
        lastClockSkewMeasuredAt: new Date(measuredAtMs).toISOString(),
        nowMs: measuredAtMs - 115_000,
      })
    ).toEqual({ state: 'warn', stale: false, absSkewMs: 120_000 });
  });
});

describe('probeDianServerClock & DianSoapClient Date header telemetry', () => {
  it('probes server time without credentials using midpoint calculation and HEAD->GET fallback', async () => {
    let calls = 0;
    const serverTime = Date.parse('2026-12-20T12:00:00.000Z');
    const times = [
      serverTime + 10_000,
      serverTime + 10_200,
      serverTime + 10_400,
      serverTime + 10_600,
    ];
    let idx = 0;
    const fetchMock: typeof fetch = async (_url, init) => {
      calls += 1;
      if (init?.method === 'HEAD') {
        return new Response(null, { status: 405 });
      }
      return new Response('', {
        status: 200,
        headers: { Date: new Date(serverTime).toUTCString() },
      });
    };

    const sample = await probeDianServerClock('https://vpfe-hab.dian.gov.co/test', {
      fetchImpl: fetchMock,
      now: () => new Date(times[idx++]!),
    });
    expect(calls).toBe(2);
    expect(sample).toEqual({
      serverDateIso: '2026-12-20T12:00:00.000Z',
      clockSkewMs: 10_500,
      measuredAtIso: new Date(serverTime + 10_600).toISOString(),
    });
  });

  it('captures Date header on SOAP 500 Fault and GetStatus and passes injected now to wsu:Timestamp', async () => {
    const creds = makeSelfSignedTestCreds();
    const serverTime = Date.parse('2026-12-20T12:00:00.000Z');
    const localTime = serverTime + 600_000; // +10m skew
    const samples: DianClockSkewSample[] = [];
    let capturedBody = '';

    const fetchMock: typeof fetch = async (_url, init) => {
      capturedBody = String(init?.body ?? '');
      return new Response(
        `<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value></s:Code><s:Reason><s:Text>Timestamp expired</s:Text></s:Reason></s:Fault></s:Body></s:Envelope>`,
        { status: 500, headers: { Date: new Date(serverTime).toUTCString() } }
      );
    };

    const client = new DianSoapClient({
      environment: '2',
      credentials: creds,
      fetchImpl: fetchMock,
      now: () => new Date(localTime),
      onClockSkewMeasured: s => samples.push(s),
    });

    const res = await client.getStatus('track-1');
    expect(res.httpStatus).toBe(500);
    expect(res.clockSkewMs).toBe(600_000);
    expect(capturedBody).toContain('2026-12-20T12:10:00.000Z');
    expect(samples).toHaveLength(1);
    expect(samples[0]?.clockSkewMs).toBe(600_000);
  });
});

describe('withLiveFiscalSecrets clock-skew propagation', () => {
  it('propagates live threshold, measurement, and null clears over frozen snapshots', () => {
    const frozen = {
      fiscal_dian_enabled: true,
      fiscal: {
        co: {
          nit: '900373115-3',
          softwareId: 'sw-1',
          lastClockSkewMs: 600_000,
          lastClockSkewMeasuredAt: '2026-12-20T12:00:00.000Z',
        },
      },
    };
    const live = {
      fiscal: {
        co: {
          softwarePin: '12301',
          clockSkewThresholdSeconds: 120,
          lastClockSkewMs: 15_000,
          lastClockSkewMeasuredAt: '2026-12-20T12:05:00.000Z',
        },
      },
    };
    const merged = withLiveFiscalSecrets(frozen, live);
    expect(readCoFiscalSettings(merged)).toMatchObject({
      clockSkewThresholdSeconds: 120,
      lastClockSkewMs: 15_000,
      lastClockSkewMeasuredAt: '2026-12-20T12:05:00.000Z',
    });

    const cleared = withLiveFiscalSecrets(frozen, { fiscal: { co: { softwarePin: '12301' } } });
    expect(readCoFiscalSettings(cleared)).toMatchObject({
      lastClockSkewMs: null,
      lastClockSkewMeasuredAt: null,
    });
  });
});

describe('CO clock skew end-to-end orchestration, recovery & settings router', () => {
  let server: PuntovivoServer;
  const silentLog = {
    debug: () => undefined,
    info: () => undefined,
    warn: vi.fn(),
    error: () => undefined,
  };

  beforeAll(async () => {
    server = await createServer({ dbPath: ':memory:', verbose: false });
  });

  afterAll(async () => {
    await server.close();
  });

  async function seedTenant(coExtra: Record<string, unknown> = {}) {
    const db = getDatabase();
    const now = new Date().toISOString();
    const id = nanoid(6);
    const tenantId = `cs-t-${id}`;
    const userId = `cs-u-${id}`;
    const companyId = `cs-c-${id}`;
    const siteId = `cs-s-${id}`;
    const cashSessionId = `cs-cash-${id}`;
    const productId = `cs-p-${id}`;
    const customerId = `cs-cust-${id}`;
    const resolutionId = `cs-res-${id}`;

    await db.insert(tenants).values({
      id: tenantId,
      name: 'Clock Tenant',
      slug: tenantId,
      settings: {
        fiscal_dian_enabled: true,
        fiscal: {
          co: {
            nit: '900373115-3',
            softwareId: 'sw-cs',
            softwarePin: '12301',
            ...coExtra,
          },
        },
      },
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(tenantLocaleSettings).values({ tenantId, countryCode: 'CO', updatedAt: now });
    await db.insert(users).values({
      id: userId,
      tenantId,
      email: `${userId}@example.com`,
      name: 'Admin',
      passwordHash: 'x',
      sessionVersion: 1,
      role: 'admin',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db
      .insert(companies)
      .values({ id: companyId, tenantId, name: 'Co', createdAt: now, updatedAt: now });
    await db.insert(sites).values({
      id: siteId,
      tenantId,
      companyId,
      name: 'Site',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(cashSessions).values({
      id: cashSessionId,
      tenantId,
      siteId,
      cashierId: userId,
      registerName: 'Reg 1',
      openingFloat: 0,
      openingCountDenominations: [],
      expectedBalance: 0,
      status: 'open',
      openedAt: now,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(products).values({
      id: productId,
      tenantId,
      name: 'Prod',
      sku: `SKU-${id}`,
      price: 100,
      cost: 50,
      taxRate: 19,
      minStock: 0,
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(customers).values({
      id: customerId,
      tenantId,
      name: 'Buyer',
      taxId: '800123456',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });
    await db.insert(fiscalNumberingResolutions).values({
      id: resolutionId,
      tenantId,
      siteId,
      kind: 'DEE',
      resolutionNumber: '18760001',
      prefix: 'POS',
      fromNumber: 1,
      toNumber: 1000,
      currentNumber: 0,
      technicalKey: null,
      validFrom: new Date(Date.now() - 365 * 86_400_000).toISOString(),
      validUntil: new Date(Date.now() + 365 * 86_400_000).toISOString(),
      status: 'active',
      isActive: true,
      createdAt: now,
      updatedAt: now,
    });

    const seedSale = async (saleNumber: string) => {
      const saleId = nanoid();
      await db.insert(sales).values({
        id: saleId,
        tenantId,
        saleNumber,
        customerId,
        subtotal: 100,
        taxAmount: 19,
        discountAmount: 0,
        total: 119,
        paymentMethod: 'cash',
        paymentStatus: 'paid',
        status: 'completed',
        cashSessionId,
        createdBy: userId,
        createdAt: now,
        updatedAt: now,
      });
      await db.insert(saleItems).values({
        id: nanoid(),
        saleId,
        productId,
        productNameSnapshot: 'Prod',
        productSkuSnapshot: `SKU-${id}`,
        quantity: 1,
        unitPrice: 100,
        unitEquivalence: 1,
        discount: 0,
        taxRate: 19,
        taxAmount: 19,
        costAtSale: 50,
        total: 119,
      });
      return saleId;
    };

    const caller = appRouter.createCaller({
      req: {
        server: server.app,
        headers: {},
        user: { userId, email: `${userId}@example.com`, role: 'admin', tenantId },
        jwtVerify: async () => {},
      } as unknown as Context['req'],
      res: {} as unknown as Context['res'],
      db,
      user: { id: userId, email: `${userId}@example.com`, role: 'admin', tenantId },
      tenantId,
      siteId: null,
    });

    return { tenantId, userId, siteId, productId, customerId, resolutionId, seedSale, caller };
  }

  it('blocks enqueue and intent without consuming a consecutive when skew is 10m, then recovers BIOS-2020 dates cleanly', async () => {
    const db = getDatabase();
    const nowIso = new Date().toISOString();
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: nowIso,
    });

    const saleEnq = await h.seedSale('CS-ENQ-1');
    await expect(
      enqueueFiscalEmission({
        db,
        tenantId: h.tenantId,
        userId: h.userId,
        source: 'sale',
        sourceId: saleEnq,
        saleId: saleEnq,
        kind: 'DEE',
        log: silentLog,
      })
    ).rejects.toMatchObject({ cause: { errorCode: 'FISCAL_CLOCK_SKEW_EXCEEDED' } });

    // BIOS-2020 blocked intent (zero consecutives consumed).
    const saleBios = await h.seedSale('CS-BIOS-1');
    const biosTimestamp = '2020-01-15T10:00:00.000Z';
    const prepared = await prepareSaleFiscalIntent({
      db,
      tenantId: h.tenantId,
      userId: h.userId,
      saleId: saleBios,
      siteId: h.siteId,
      customerId: h.customerId,
      paymentMethod: 'cash',
      amounts: { subtotal: 100, taxAmount: 19, discountAmount: 0, total: 119 },
      lines: [
        {
          lineNumber: 1,
          productId: h.productId,
          productName: 'Prod',
          productSku: 'SKU',
          quantity: 1,
          unitPrice: 100,
          discountAmount: 0,
          taxRate: 19,
          taxKind: 'iva',
          taxAmount: 19,
          lineTotal: 119,
          unitStandardCode: null,
        },
      ],
      completedAt: biosTimestamp,
      log: silentLog,
      kind: 'DEE',
    });
    expect(prepared?.status).toBe('blocked');
    // Since resolution validFrom is today, if BIOS 2020 hits numbering first, force clock_skew_exceeded test on a valid-in-2020 case or verify with current completedAt:
    const saleBlockedNow = await h.seedSale('CS-INT-1');
    const preparedSkew = await prepareSaleFiscalIntent({
      db,
      tenantId: h.tenantId,
      userId: h.userId,
      saleId: saleBlockedNow,
      siteId: h.siteId,
      customerId: h.customerId,
      paymentMethod: 'cash',
      amounts: { subtotal: 100, taxAmount: 19, discountAmount: 0, total: 119 },
      lines: [
        {
          lineNumber: 1,
          productId: h.productId,
          productName: 'Prod',
          productSku: 'SKU',
          quantity: 1,
          unitPrice: 100,
          discountAmount: 0,
          taxRate: 19,
          taxKind: 'iva',
          taxAmount: 19,
          lineTotal: 119,
          unitStandardCode: null,
        },
      ],
      completedAt: nowIso,
      log: silentLog,
      kind: 'DEE',
    });
    expect(preparedSkew?.status).toBe('blocked');
    expect(preparedSkew?.lastError).toMatchObject({ reason: 'clock_skew_exceeded' });

    // Simulate BIOS-2020 requestedAt stored on the blocked intent before clock fix.
    const biosPayload = {
      ...preparedSkew!.payload,
      requestedAt: biosTimestamp,
      adapterInput: {
        ...preparedSkew!.payload.adapterInput,
        issueDate: '2020-01-15',
        issueTime: '05:00:00-05:00',
      },
    };
    db.transaction(
      tx => insertFiscalIntentInTransaction(tx, { ...preparedSkew!, payload: biosPayload }),
      { behavior: 'immediate' }
    );

    // Consecutive still 0.
    expect(
      db
        .select({ currentNumber: fiscalNumberingResolutions.currentNumber })
        .from(fiscalNumberingResolutions)
        .where(eq(fiscalNumberingResolutions.id, h.resolutionId))
        .get()
    ).toEqual({ currentNumber: 0 });

    // Clock fixed -> record clean sample and rearm with restampTimestamps=true.
    const fixedNow = new Date();
    recordCoClockSkewMeasurement(
      db,
      h.tenantId,
      {
        serverDateIso: fixedNow.toISOString(),
        clockSkewMs: 12_000,
        measuredAtIso: fixedNow.toISOString(),
      },
      { force: true }
    );
    const rearmed = db.transaction(
      tx =>
        rearmClockSkewBlockedIntents(tx, {
          tenantId: h.tenantId,
          actorId: h.userId,
          countryCode: 'CO',
          now: fixedNow,
          timezone: 'America/Bogota',
        }),
      { behavior: 'immediate' }
    );
    expect(rearmed).toBe(1);

    const materialized = await materializeFiscalEmissionIntent({
      db,
      tenantId: h.tenantId,
      intentId: preparedSkew!.id,
      log: silentLog,
    });
    expect(materialized).toMatchObject({ documentNumber: 'POS1', status: 'pending' });
    const storedDoc = db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, materialized!.id))
      .get();
    expect(storedDoc?.emittedAt).toBe(fixedNow.toISOString());
  });

  it('defers already-enqueued outbox row without opening circuit breaker, then restamps & emits after probe recovers', async () => {
    const db = getDatabase();
    const h = await seedTenant({
      lastClockSkewMs: 30_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const saleId = await h.seedSale('CS-OUTBOX-1');

    // Enqueue succeeds while skew is 30s (within threshold).
    const queued = await enqueueFiscalEmission({
      db,
      tenantId: h.tenantId,
      userId: h.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
      log: silentLog,
    });
    expect(queued).not.toBeNull();

    // Now skew degrades to 10m before worker processes the row.
    // Anchor in the past so outbox's real-wall-clock nextRetryAt eligibility check picks up Tick 2 immediately.
    const tBad = Date.now() - 120_000;
    recordCoClockSkewMeasurement(
      db,
      h.tenantId,
      {
        serverDateIso: new Date(tBad - 600_000).toISOString(),
        clockSkewMs: 600_000,
        measuredAtIso: new Date(tBad).toISOString(),
      },
      { force: true }
    );

    const receivedInputs: FiscalAdapterIssueInput[] = [];
    const stubAdapter: FiscalAdapter = {
      providerId: 'mock-co',
      countryCode: 'CO',
      maturity: 'draft',
      capabilities: {
        transmits: true,
        supportsFetchStatus: false,
        supportsDebitNote: true,
        supportsVoid: true,
      },
      validateConfig: async () => ({ ok: true, issues: [] }),
      issue: async (input): Promise<FiscalAdapterIssueResult> => {
        receivedInputs.push(input);
        return {
          cufe: 'c'.repeat(96),
          status: 'accepted',
          providerId: 'mock-co',
          providerResponse: { isValid: true },
          xmlRef: `<Invoice><cbc:IssueDate>${input.issueDate}</cbc:IssueDate></Invoice>`,
        };
      },
      voidDocument: async () => ({
        cufe: 'v'.repeat(96),
        status: 'voided',
        providerId: 'mock-co',
        providerResponse: null,
        xmlRef: null,
      }),
      fetchStatus: async () => 'accepted',
    };

    let probeSkewMs = 600_000;
    let fakeNowMs = tBad + 1_000;
    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => stubAdapter,
      now: () => fakeNowMs,
      sentPollIntervalMs: 1,
      probeClock: async () => ({
        serverDateIso: new Date(fakeNowMs - probeSkewMs).toISOString(),
        clockSkewMs: probeSkewMs,
        measuredAtIso: new Date(fakeNowMs).toISOString(),
      }),
    });

    // Tick 1: still skewed -> defers as retrying, does NOT call adapter.issue, does NOT open circuit breaker.
    await worker.tickOnce(h.tenantId);
    expect(receivedInputs).toHaveLength(0);
    expect(worker.getCircuitSnapshot(h.tenantId, 'mock-co').state).toBe('closed');
    const outboxAfterBlock = db
      .select({ status: fiscalOutbox.status, lastError: fiscalOutbox.lastError })
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.fiscalDocumentId, queued!.id))
      .get();
    expect(outboxAfterBlock?.status).toBe('retrying');
    expect(outboxAfterBlock?.lastError).toMatchObject({
      details: { providerCode: 'FISCAL_CLOCK_SKEW_EXCEEDED' },
    });

    // Tick 2: clock fixed to 5s skew, advance fake time past nextRetryAt -> probe recalibrates, restamps, and emits.
    probeSkewMs = 5_000;
    fakeNowMs += 60_000;
    await worker.tickOnce(h.tenantId);
    expect(receivedInputs).toHaveLength(1);
    expect(receivedInputs[0]?.submissionUnconfirmed).toBe(false);
    const docAfterRecovery = db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, queued!.id))
      .get();
    expect(docAfterRecovery?.status).toBe('accepted');
    expect(docAfterRecovery?.emittedAt).toBe(new Date(fakeNowMs).toISOString());
  });

  it('validates clockSkewThresholdSeconds bounds and prevents client writes to lastClockSkewMs', async () => {
    const db = getDatabase();
    const h = await seedTenant({
      lastClockSkewMs: 420_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });

    await expect(
      h.caller.fiscalSettings.updateCo({ clockSkewThresholdSeconds: 10 })
    ).rejects.toThrow();

    await h.caller.fiscalSettings.updateCo({
      clockSkewThresholdSeconds: 600,
      ...({ lastClockSkewMs: 0 } as Record<string, unknown>),
    });

    const row = db
      .select({ settings: tenants.settings })
      .from(tenants)
      .where(eq(tenants.id, h.tenantId))
      .get();
    const co = readCoFiscalSettings((row?.settings ?? {}) as Record<string, unknown>);
    expect(co.clockSkewThresholdSeconds).toBe(600);
    // Client-injected lastClockSkewMs=0 was ignored; server measurement stays 420_000.
    expect(co.lastClockSkewMs).toBe(420_000);
  });

  const STALE_REQUESTED_AT = '2020-01-15T10:00:00.000Z';

  function measureSkew(tenantId: string, clockSkewMs: number, atMs = Date.now()) {
    recordCoClockSkewMeasurement(
      getDatabase(),
      tenantId,
      {
        serverDateIso: new Date(atMs - clockSkewMs).toISOString(),
        clockSkewMs,
        measuredAtIso: new Date(atMs).toISOString(),
      },
      { force: true }
    );
  }

  /** A sale intent blocked on clock skew, stored with a stale stamp so a restamp is visible. */
  async function seedClockBlockedIntent(h: Awaited<ReturnType<typeof seedTenant>>, ref: string) {
    const db = getDatabase();
    const saleId = await h.seedSale(ref);
    const prepared = await prepareSaleFiscalIntent({
      db,
      tenantId: h.tenantId,
      userId: h.userId,
      saleId,
      siteId: h.siteId,
      customerId: h.customerId,
      paymentMethod: 'cash',
      amounts: { subtotal: 100, taxAmount: 19, discountAmount: 0, total: 119 },
      lines: [
        {
          lineNumber: 1,
          productId: h.productId,
          productName: 'Prod',
          productSku: 'SKU',
          quantity: 1,
          unitPrice: 100,
          discountAmount: 0,
          taxRate: 19,
          taxKind: 'iva',
          taxAmount: 19,
          lineTotal: 119,
          unitStandardCode: null,
        },
      ],
      completedAt: new Date().toISOString(),
      log: silentLog,
      kind: 'DEE',
    });
    expect(prepared?.lastError).toMatchObject({ reason: 'clock_skew_exceeded' });
    db.transaction(
      tx =>
        insertFiscalIntentInTransaction(tx, {
          ...prepared!,
          payload: { ...prepared!.payload, requestedAt: STALE_REQUESTED_AT },
        }),
      { behavior: 'immediate' }
    );
    return prepared!.id;
  }

  function patchIntentPayload(id: string, patch: Record<string, unknown>) {
    const db = getDatabase();
    const row = db
      .select({ payload: fiscalEmissionIntents.payload })
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.id, id))
      .get();
    db.update(fiscalEmissionIntents)
      .set({ payload: { ...row!.payload, ...patch } })
      .where(eq(fiscalEmissionIntents.id, id))
      .run();
  }

  function readIntent(id: string) {
    const row = getDatabase()
      .select({
        status: fiscalEmissionIntents.status,
        payload: fiscalEmissionIntents.payload,
        lastError: fiscalEmissionIntents.lastError,
      })
      .from(fiscalEmissionIntents)
      .where(eq(fiscalEmissionIntents.id, id))
      .get();
    return {
      status: row?.status,
      lastError: row?.lastError,
      requestedAt: (row?.payload as { requestedAt?: string }).requestedAt,
    };
  }

  it('re-arms clock-skew intents on a settings save only when the threshold changes', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-SAVE-1');

    measureSkew(h.tenantId, 120_000);
    await h.caller.fiscalSettings.updateCo({ clockSkewThresholdSeconds: 300 });
    expect(readIntent(intentId).status).toBe('blocked');

    await h.caller.fiscalSettings.updateCo({ clockSkewThresholdSeconds: 400 });
    const rearmed = readIntent(intentId);
    expect(rearmed.status).not.toBe('blocked');
    expect(rearmed.requestedAt).not.toBe(STALE_REQUESTED_AT);
  });

  it('restamps intents re-armed by a clock check that lands in the warning band', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-CHECK-1');
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockImplementation(
        async () =>
          new Response(null, { headers: { Date: new Date(Date.now() - 120_000).toUTCString() } })
      );
    try {
      const result = await h.caller.fiscalSettings.checkDianClock();
      expect(result.evaluation.state).toBe('warn');
      expect(result.rearmedIntents).toBe(1);
    } finally {
      fetchSpy.mockRestore();
    }
    expect(readIntent(intentId).requestedAt).not.toBe(STALE_REQUESTED_AT);
  });

  it('restamps a retried clock-skew intent even while the clock is still off', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-RETRY-1');
    await h.caller.reports.fiscal.retryIntent({ intentId });
    expect(readIntent(intentId).requestedAt).not.toBe(STALE_REQUESTED_AT);
  });

  it('re-arms a clock-skew intent with the current time and without its old reason', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-REARM-1');
    const rearmed = getDatabase().transaction(
      tx =>
        rearmClockSkewBlockedIntents(tx, {
          tenantId: h.tenantId,
          actorId: h.userId,
          countryCode: 'CO',
          timezone: 'America/Bogota',
        }),
      { behavior: 'immediate' }
    );
    expect(rearmed).toBe(1);
    expect(readIntent(intentId)).toMatchObject({ status: 'queued', lastError: null });
    expect(readIntent(intentId).requestedAt).not.toBe(STALE_REQUESTED_AT);
  });

  function workerHarness(
    issue: (input: FiscalAdapterIssueInput) => Promise<FiscalAdapterIssueResult>,
    probeSkewMs: { value: number | null; delayMs?: number },
    clock: { nowMs: number },
    transmit?: FiscalAdapter['transmitSignedContingencyXml']
  ) {
    let probes = 0;
    const adapter: FiscalAdapter = {
      providerId: 'mock-co',
      countryCode: 'CO',
      maturity: 'draft',
      capabilities: {
        transmits: true,
        supportsFetchStatus: false,
        supportsDebitNote: true,
        supportsVoid: true,
      },
      validateConfig: async () => ({ ok: true, issues: [] }),
      issue,
      voidDocument: async () => ({
        cufe: 'v'.repeat(96),
        status: 'voided',
        providerId: 'mock-co',
        providerResponse: null,
        xmlRef: null,
      }),
      fetchStatus: async () => 'accepted',
      ...(transmit ? { transmitSignedContingencyXml: transmit } : {}),
    };
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => adapter,
      now: () => clock.nowMs,
      sentPollIntervalMs: 1,
      probeClock: async () => {
        probes += 1;
        if (probeSkewMs.delayMs) await new Promise(r => setTimeout(r, probeSkewMs.delayMs));
        if (probeSkewMs.value === null) return null;
        return {
          serverDateIso: new Date(clock.nowMs - probeSkewMs.value).toISOString(),
          clockSkewMs: probeSkewMs.value,
          measuredAtIso: new Date(clock.nowMs).toISOString(),
        };
      },
    });
    return { worker, probes: () => probes };
  }

  async function enqueueSale(h: Awaited<ReturnType<typeof seedTenant>>, ref: string) {
    const saleId = await h.seedSale(ref);
    const queued = await enqueueFiscalEmission({
      db: getDatabase(),
      tenantId: h.tenantId,
      userId: h.userId,
      source: 'sale',
      sourceId: saleId,
      saleId,
      kind: 'DEE',
      log: silentLog,
    });
    return queued!.id;
  }

  function readOutbox(documentId: string) {
    return getDatabase()
      .select({ payload: fiscalOutbox.payload, lastError: fiscalOutbox.lastError })
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
      .get();
  }

  function makeDue(documentId: string) {
    getDatabase()
      .update(fiscalOutbox)
      .set({ nextRetryAt: null })
      .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
      .run();
  }

  const accepted = (input: FiscalAdapterIssueInput): FiscalAdapterIssueResult => ({
    cufe: nanoid(32).padEnd(96, 'c'),
    status: 'accepted',
    providerId: 'mock-co',
    providerResponse: { isValid: true },
    xmlRef: `<Invoice><cbc:IssueTime>${input.issueTime}</cbc:IssueTime></Invoice>`,
  });
  const unconfirmed = () =>
    new FiscalProviderError('UNKNOWN', { message: 'no answer', providerCode: 'SEND_UNCONFIRMED' });

  it('keeps an unconfirmed send across a clock-skew defer and signs it again unchanged', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 0,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const documentId = await enqueueSale(h, 'CS-UNCONF-1');
    const inputs: FiscalAdapterIssueInput[] = [];
    const probe = { value: 600_000 };
    const clock = { nowMs: Date.now() };
    const { worker } = workerHarness(
      async input => {
        inputs.push(input);
        if (inputs.length === 1) throw unconfirmed();
        return accepted(input);
      },
      probe,
      clock
    );

    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(1);

    measureSkew(h.tenantId, 600_000, clock.nowMs);
    makeDue(documentId);
    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(1);
    expect(readOutbox(documentId)?.lastError).toMatchObject({
      details: { providerCode: 'SEND_UNCONFIRMED' },
    });

    probe.value = 90_000;
    clock.nowMs += 120_000;
    makeDue(documentId);
    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(2);
    expect(inputs[1]?.submissionUnconfirmed).toBe(true);
    expect(inputs[1]?.issueTime).toBe(inputs[0]?.issueTime);
  });

  it('persists a clock-skew restamp so a retry signs the same issue time', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 0,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const documentId = await enqueueSale(h, 'CS-RESTAMP-1');
    const original = readOutbox(documentId)?.payload as { adapterInput: FiscalAdapterIssueInput };
    const inputs: FiscalAdapterIssueInput[] = [];
    const probe = { value: 600_000 };
    const clock = { nowMs: Date.now() };
    const { worker } = workerHarness(
      async input => {
        inputs.push(input);
        if (inputs.length === 1) throw unconfirmed();
        return accepted(input);
      },
      probe,
      clock
    );

    measureSkew(h.tenantId, 600_000, clock.nowMs);
    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(0);

    probe.value = 90_000;
    clock.nowMs += 120_000;
    makeDue(documentId);
    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(1);
    expect(inputs[0]?.issueTime).not.toBe(original.adapterInput.issueTime);
    const stored = readOutbox(documentId)?.payload as { adapterInput: FiscalAdapterIssueInput };
    expect(stored.adapterInput.issueTime).toBe(inputs[0]?.issueTime);

    clock.nowMs += 120_000;
    makeDue(documentId);
    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(2);
    expect(inputs[1]?.issueTime).toBe(inputs[0]?.issueTime);
    const doc = getDatabase()
      .select({ emittedAt: fiscalDocuments.emittedAt })
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, documentId))
      .get();
    expect(doc?.emittedAt).toBe(new Date(clock.nowMs - 120_000).toISOString());
  });

  /** Merges fields into the frozen input of a document with a single attempt. */
  function patchOutboxInput(documentId: string, patch: Partial<FiscalAdapterIssueInput>) {
    const payload = readOutbox(documentId)!.payload as { adapterInput: FiscalAdapterIssueInput };
    getDatabase()
      .update(fiscalOutbox)
      .set({ payload: { ...payload, adapterInput: { ...payload.adapterInput, ...patch } } })
      .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
      .run();
  }

  /**
   * A 30-day credit sale made at `soldAt`, sent once per scripted outcome by the
   * real retry and worker. A retry with `skewMs` waits until the clock is fixed.
   */
  async function resendCreditSale(
    soldAt: string,
    creditDueDate: string,
    outcomes: Array<'rejected' | 'failed' | 'accepted' | 'contingency'>,
    retries: Array<{ at: string; skewMs: number }>,
    andThen: (sent: {
      h: Awaited<ReturnType<typeof seedTenant>>;
      saleId: string;
      documentId: string;
      worker: ReturnType<typeof createFiscalWorker>;
      advance: (ms: number) => void;
    }) => Promise<void> = async () => undefined
  ) {
    vi.useFakeTimers({ toFake: ['Date'], now: new Date(soldAt) });
    // The harness worker sends, so the server's own one must not claim the row first.
    const wake = vi.spyOn(getDefaultFiscalWorker()!, 'tickOnce').mockResolvedValue(false as never);
    try {
      const h = await seedTenant({
        lastClockSkewMs: 0,
        lastClockSkewMeasuredAt: new Date().toISOString(),
      });
      const documentId = await enqueueSale(h, 'CS-DUE-RESEND');
      patchOutboxInput(documentId, { creditDueDate });
      const payload = readOutbox(documentId)!.payload as { adapterInput: FiscalAdapterIssueInput };
      const signed: Array<{ issueDate: string; dueDate: string }> = [];
      // DIAN refuses the signed contingency document for good once, then takes it.
      const transmit = vi
        .fn<NonNullable<FiscalAdapter['transmitSignedContingencyXml']>>()
        .mockRejectedValueOnce(
          new FiscalProviderError('MALFORMED_REQUEST', { message: 'bad request' })
        )
        .mockImplementation(async ({ cufe, signedXml }) => ({
          cufe,
          status: 'accepted',
          providerId: 'mock-co',
          providerResponse: { isValid: true },
          xmlRef: signedXml,
        }));
      const probe = { value: 0 };
      const clock = { nowMs: Date.now() };
      const { worker } = workerHarness(
        async input => {
          signed.push({ issueDate: input.issueDate, dueDate: declaredDueDate(input) });
          const outcome = outcomes[signed.length - 1]!;
          if (outcome === 'failed') {
            throw new FiscalProviderError('MALFORMED_REQUEST', { message: 'bad request' });
          }
          const result = { ...accepted(input), status: outcome };
          if (outcome !== 'contingency') return result;
          const contingencyStartedAt = new Date(clock.nowMs).toISOString();
          return {
            ...result,
            providerResponse: {
              contingencyType: '04',
              contingencyCause: 'dian_outage',
              contingencyReason: 'DIAN_HTTP_503',
              contingencyStartedAt,
            },
          };
        },
        probe,
        clock,
        transmit
      );
      const advance = (ms: number) => {
        clock.nowMs += ms;
        vi.setSystemTime(clock.nowMs);
      };
      await worker.tickOnce(h.tenantId);
      for (const { at, skewMs } of retries) {
        vi.setSystemTime(new Date(at));
        clock.nowMs = Date.now();
        probe.value = skewMs;
        measureSkew(h.tenantId, skewMs, clock.nowMs);
        const { requeuedAs } = await h.caller.reports.fiscal.retryDocument({
          fiscalDocumentId: documentId,
        });
        expect(requeuedAs).toBeTruthy();
        await worker.tickOnce(h.tenantId);
        if (skewMs === 0) continue;
        probe.value = 90_000;
        advance(300_000);
        makeDue(documentId);
        await worker.tickOnce(h.tenantId);
      }
      expect(signed).toHaveLength(outcomes.length);
      await andThen({ h, saleId: payload.adapterInput.sourceId, documentId, worker, advance });
      return signed;
    } finally {
      wake.mockRestore();
      vi.useRealTimers();
    }
  }

  it('un documento reenviado después del plazo vence el día en que se emite', async () => {
    const signed = await resendCreditSale(
      '2026-12-01T15:00:00Z',
      '2026-12-31',
      ['rejected', 'accepted'],
      [{ at: '2027-01-10T15:00:00Z', skewMs: 400_000 }]
    );
    expect(signed).toEqual([
      { issueDate: '2026-12-01', dueDate: '2026-12-31' },
      { issueDate: '2027-01-10', dueDate: '2027-01-10' },
    ]);
  });

  // The first attempt was dated a month ahead, so every timestamp makes it look the newest.
  it.each(['rejected', 'failed'] as const)(
    'otro reintento copia el intento corregido cuando ese quedó %s',
    async second => {
      const signed = await resendCreditSale(
        '2027-01-25T15:00:00Z',
        '2027-02-24',
        ['rejected', second, 'accepted'],
        [
          { at: '2026-12-25T15:00:00Z', skewMs: 600_000 },
          { at: '2026-12-26T15:00:00Z', skewMs: 0 },
        ]
      );
      const corrected = { issueDate: '2026-12-25', dueDate: '2027-02-24' };
      expect(signed.slice(1)).toEqual([corrected, corrected]);
    }
  );

  const sqliteOf = (db: ReturnType<typeof getDatabase>) =>
    (db as typeof db & { $client: Database.Database }).$client;
  /** Attempts of a document in the order they were inserted. */
  const attemptsOf = (documentId: string, sqlite = sqliteOf(getDatabase())) =>
    sqlite
      .prepare<[string], { id: string; status: string }>(
        'SELECT id, status FROM fiscal_outbox WHERE fiscal_document_id = ? ORDER BY rowid'
      )
      .all(documentId);

  it('levantar la caída de la DIAN y reintentar usan el mismo intento, y la nota toma sus fechas', async () => {
    await resendCreditSale(
      '2027-01-25T15:00:00Z',
      '2027-02-24',
      ['rejected', 'contingency'],
      [{ at: '2026-12-25T15:00:00Z', skewMs: 600_000 }],
      async ({ h, saleId, documentId, worker, advance }) => {
        const send = async () => {
          advance(3_600_000);
          makeDue(documentId);
          worker.allowProbeNow(h.tenantId);
          await worker.reconcileOnce(h.tenantId);
          return attemptsOf(documentId).map(attempt => attempt.status);
        };
        expect(await send()).toEqual(['dead_letter', 'dead_letter']);

        await h.caller.fiscalSettings.updateCo({ dianOutageDeclared: true });
        await h.caller.fiscalSettings.updateCo({ dianOutageDeclared: false });
        const [first, latest] = attemptsOf(documentId);
        expect([first!.status, latest!.status]).toEqual(['dead_letter', 'contingency']);

        const reconcile = vi
          .spyOn(getDefaultFiscalWorker()!, 'reconcileOnce')
          .mockResolvedValue({ processed: false });
        try {
          expect(
            await h.caller.reports.fiscal.retryDocument({ fiscalDocumentId: documentId })
          ).toEqual({ rearmed: true, outboxRowId: latest!.id });
        } finally {
          reconcile.mockRestore();
        }

        expect(await send()).toEqual(['dead_letter', 'accepted']);
        expect(resolveOriginalSaleFiscalDocument(getDatabase(), h.tenantId, saleId)).toMatchObject({
          status: 'accepted',
          issueDate: '2026-12-25',
          creditDueDate: '2027-02-24',
        });
      }
    );
  });

  it('reintentar con el reloj todavía errado no pierde el vencimiento acordado', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const db = getDatabase();
    const intentId = await seedClockBlockedIntent(h, 'CS-DUE-WRONG');
    const thisIntent = eq(fiscalEmissionIntents.id, intentId);
    const input = () =>
      db
        .select({ payload: fiscalEmissionIntents.payload })
        .from(fiscalEmissionIntents)
        .where(thisIntent)
        .get()!.payload.adapterInput as FiscalAdapterIssueInput;
    patchIntentPayload(intentId, { adapterInput: { ...input(), creditDueDate: '2027-01-24' } });
    const rearmAt = (now: string) => {
      db.update(fiscalEmissionIntents)
        .set({ status: 'blocked', lastError: { reason: 'clock_skew_exceeded' } })
        .where(thisIntent)
        .run();
      const args = { tenantId: h.tenantId, countryCode: 'CO', now: new Date(now) };
      db.transaction(tx => rearmClockSkewBlockedIntents(tx, args), { behavior: 'immediate' });
      return [input().issueDate, declaredDueDate(input())];
    };
    expect(rearmAt('2027-12-25T15:00:00Z')).toEqual(['2027-12-25', '2027-12-25']);
    expect(rearmAt('2026-12-25T16:00:00Z')).toEqual(['2026-12-25', '2027-01-24']);
  });

  it('el orden de los intentos se conserva después de VACUUM y al restaurar un respaldo', async () => {
    const h = await seedTenant();
    const documentId = await enqueueSale(h, 'CS-DUE-VACUUM');
    const db = getDatabase();
    const first = db
      .select()
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
      .get()!;
    // Ids and dates run against the insertion order, and the deleted row leaves a gap.
    const ids = ['c', 'gap', 'b', 'a'].map(suffix => `${suffix}-${nanoid()}`);
    ids.forEach((id, index) => {
      const createdAt = new Date(Date.now() - (index + 1) * 86_400_000).toISOString();
      db.insert(fiscalOutbox)
        .values({ ...first, id, createdAt, updatedAt: createdAt })
        .run();
    });
    db.delete(fiscalOutbox).where(eq(fiscalOutbox.id, ids[1]!)).run();
    const expected = [first.id, ids[0], ids[2], ids[3]];
    const sqlite = sqliteOf(db);
    const order = (source: Database.Database) =>
      attemptsOf(documentId, source).map(attempt => attempt.id);
    expect(order(sqlite)).toEqual(expected);
    sqlite.exec('VACUUM');
    expect(order(sqlite)).toEqual(expected);

    const dir = await mkdtemp(join(tmpdir(), 'puntovivo-attempt-order-'));
    let backup: Database.Database | undefined;
    try {
      const path = join(dir, 'backup.db');
      sqlite.prepare('VACUUM INTO ?').run(path);
      backup = new Database(path);
      expect(order(backup)).toEqual(expected);
      backup.exec('VACUUM');
      expect(order(backup)).toEqual(expected);
    } finally {
      backup?.close();
      await rm(dir, { recursive: true, force: true });
    }
  });

  it('frees the circuit probe when the clock defers it, so sending resumes without a restart', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 0,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const documentIds = [
      await enqueueSale(h, 'CS-CIRCUIT-1'),
      await enqueueSale(h, 'CS-CIRCUIT-2'),
    ];
    const probe = { value: 600_000 };
    const clock = { nowMs: Date.now() };
    let sends = 0;
    const { worker } = workerHarness(
      async input => {
        sends += 1;
        if (sends === 1) {
          throw new FiscalProviderError('PROVIDER_5XX', {
            message: 'HTTP 503',
            providerCode: 'HTTP_503',
          });
        }
        return accepted(input);
      },
      probe,
      clock
    );
    const circuit = () => worker.getCircuitSnapshot(h.tenantId, 'mock-co');

    await worker.tickOnce(h.tenantId);
    expect(circuit().state).toBe('open');

    // The cooldown is over, but the probe finds the clock ten minutes off.
    clock.nowMs += 61_000;
    measureSkew(h.tenantId, 600_000, clock.nowMs);
    documentIds.forEach(makeDue);
    await worker.tickOnce(h.tenantId);
    expect(sends).toBe(1);
    expect(circuit()).toMatchObject({ state: 'half_open', probeInFlight: false });

    probe.value = 0;
    clock.nowMs += 120_000;
    documentIds.forEach(makeDue);
    await worker.tickOnce(h.tenantId);
    await worker.tickOnce(h.tenantId);
    expect(sends).toBe(3);
    expect(circuit().state).toBe('closed');
    for (const documentId of documentIds) {
      const doc = getDatabase()
        .select({ status: fiscalDocuments.status })
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, documentId))
        .get();
      expect(doc?.status).toBe('accepted');
    }
  });

  it('probes the DIAN clock once per tenant while several documents wait on skew', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 0,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    await enqueueSale(h, 'CS-PROBE-1');
    await enqueueSale(h, 'CS-PROBE-2');
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(
      async input => accepted(input),
      { value: 600_000 },
      clock
    );

    measureSkew(h.tenantId, 600_000, clock.nowMs);
    await worker.tickOnce(h.tenantId);
    await worker.tickOnce(h.tenantId);
    expect(probes()).toBe(1);
  });

  it.each<[skewMs: number, thresholdSeconds: number, signs: boolean]>([
    [90_000, 300, true],
    [-90_000, 300, true],
    [301_000, 300, false],
    [45_000, 30, false],
    [600_000, 3_600, true],
  ])(
    'fecha igual el documento y el intento que esperaban el reloj (desfase %i ms, umbral %i s, firma: %s)',
    async (skewMs, thresholdSeconds, signs) => {
      const db = getDatabase();
      const h = await seedTenant({
        clockSkewThresholdSeconds: thresholdSeconds,
        lastClockSkewMs: 0,
        lastClockSkewMeasuredAt: new Date().toISOString(),
      });
      const stale = splitIssueTimestamp(new Date(STALE_REQUESTED_AT), 'America/Bogota');
      const documentId = await enqueueSale(h, 'CS-PARITY-DOC');
      const readDocument = () =>
        db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, documentId)).get()!;
      const readInput = () =>
        (readOutbox(documentId)!.payload as { adapterInput: FiscalAdapterIssueInput }).adapterInput;
      const numbered = readDocument();
      db.update(fiscalDocuments)
        .set({ emittedAt: STALE_REQUESTED_AT })
        .where(eq(fiscalDocuments.id, documentId))
        .run();
      db.update(fiscalOutbox)
        .set({
          payload: {
            ...(readOutbox(documentId)!.payload as Record<string, unknown>),
            adapterInput: { ...readInput(), ...stale },
          },
        })
        .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
        .run();

      const inputs: FiscalAdapterIssueInput[] = [];
      const probe = { value: 7_200_000 };
      // Intents check the gate with the real clock, so the last measurement must not be ahead of it.
      const clock = { nowMs: Date.now() - 120_000 };
      const { worker } = workerHarness(
        async input => {
          inputs.push(input);
          return accepted(input);
        },
        probe,
        clock
      );
      measureSkew(h.tenantId, probe.value, clock.nowMs);
      const intentId = await seedClockBlockedIntent(h, 'CS-PARITY-INTENT');
      const readIntentInput = () =>
        (
          db
            .select({ payload: fiscalEmissionIntents.payload })
            .from(fiscalEmissionIntents)
            .where(eq(fiscalEmissionIntents.id, intentId))
            .get()!.payload as { adapterInput: FiscalAdapterIssueInput }
        ).adapterInput;
      patchIntentPayload(intentId, { adapterInput: { ...readIntentInput(), ...stale } });
      await worker.tickOnce(h.tenantId);
      expect(inputs).toHaveLength(0);
      expect(readOutbox(documentId)?.lastError).toMatchObject({
        details: { providerCode: 'FISCAL_CLOCK_SKEW_EXCEEDED' },
      });

      probe.value = skewMs;
      clock.nowMs += 120_000;
      makeDue(documentId);
      // Each tick settles one row, and the intent needs one more to become a document.
      for (let tick = 0; tick < 4; tick += 1) await worker.tickOnce(h.tenantId);

      const expected = signs ? splitIssueTimestamp(new Date(clock.nowMs), 'America/Bogota') : stale;
      const expectedAt = signs ? new Date(clock.nowMs).toISOString() : STALE_REQUESTED_AT;
      const sources = [readInput().sourceId, readIntentInput().sourceId];
      expect(inputs.map(input => input.sourceId).sort()).toEqual(signs ? sources.sort() : []);
      for (const input of inputs) expect(input).toMatchObject(expected);
      expect(readInput()).toMatchObject(expected);
      expect(readIntentInput()).toMatchObject(expected);
      expect(readDocument()).toMatchObject({
        emittedAt: expectedAt,
        consecutive: numbered.consecutive,
        documentNumber: numbered.documentNumber,
      });
      expect(readIntent(intentId)).toMatchObject({
        status: signs ? 'materialized' : 'blocked',
        requestedAt: expectedAt,
      });
    }
  );

  it('un documento que vuelve a esperar sin haberse enviado toma la fecha del día en que se firma', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 0,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const documentId = await enqueueSale(h, 'CS-TAKEN-1');
    const takenId = await enqueueSale(h, 'CS-TAKEN-2');
    getDatabase()
      .update(fiscalOutbox)
      .set({ nextRetryAt: new Date(Date.now() + 7 * 86_400_000).toISOString() })
      .where(eq(fiscalOutbox.fiscalDocumentId, takenId))
      .run();
    const taken = getDatabase()
      .select({ documentNumber: fiscalDocuments.documentNumber })
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, takenId))
      .get()!;
    const inputs: FiscalAdapterIssueInput[] = [];
    const probe = { value: 600_000 };
    const clock = { nowMs: Date.now() };
    const { worker } = workerHarness(
      async input => {
        inputs.push(input);
        if (inputs.length > 1) return accepted(input);
        // Its contingency number is already taken, so it waits without being sent.
        return {
          ...accepted(input),
          status: 'contingency',
          providerResponse: { contingencyDocumentNumber: taken.documentNumber },
        };
      },
      probe,
      clock
    );
    measureSkew(h.tenantId, probe.value, clock.nowMs);
    await worker.tickOnce(h.tenantId);

    probe.value = 90_000;
    clock.nowMs += 120_000;
    makeDue(documentId);
    await worker.tickOnce(h.tenantId);

    clock.nowMs += 86_400_000;
    makeDue(documentId);
    await worker.tickOnce(h.tenantId);
    expect(inputs).toHaveLength(2);
    expect(inputs[1]).toMatchObject(splitIssueTimestamp(new Date(clock.nowMs), 'America/Bogota'));
  });

  it('resumes clock-skew intents by itself once a worker probe finds the clock in sync', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-AUTO-1');
    const other = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const otherIntentId = await seedClockBlockedIntent(other, 'CS-AUTO-2');
    const probe = { value: 600_000 };
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(async input => accepted(input), probe, clock);

    await worker.tickOnce(h.tenantId);
    expect(probes()).toBe(1);
    expect(readIntent(intentId)).toMatchObject({
      status: 'blocked',
      requestedAt: STALE_REQUESTED_AT,
    });

    probe.value = 5_000;
    clock.nowMs += 60_000;
    await worker.tickOnce(h.tenantId);
    const resumed = readIntent(intentId);
    expect(resumed.status).not.toBe('blocked');
    expect(resumed.requestedAt).not.toBe(STALE_REQUESTED_AT);
    expect(readIntent(otherIntentId)).toMatchObject({
      status: 'blocked',
      requestedAt: STALE_REQUESTED_AT,
    });
    const audit = getDatabase()
      .select()
      .from(auditLogs)
      .where(eq(auditLogs.resourceId, intentId))
      .all()
      .find(row => row.action === 'fiscal.intent.rearmed');
    expect(audit).toMatchObject({ actorId: h.userId, metadata: { trigger: 'clock_probe' } });
    expect(audit?.before).toMatchObject({ requestedAt: STALE_REQUESTED_AT });
    expect(audit?.after).toMatchObject({ requestedAt: resumed.requestedAt });
  });

  it('never probes DIAN for blocked intents during a declared outage', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
      dianOutageDeclared: true,
      dianOutageStartedAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-OUTAGE-1');
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(
      async input => accepted(input),
      { value: 5_000, delayMs: 4_000 },
      clock
    );
    await worker.tickOnce(h.tenantId);
    expect(probes()).toBe(0);
    expect(readIntent(intentId).status).toBe('blocked');
  });

  it('keeps intents blocked when the probe gets no answer and waits a minute to retry it', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-NOANSWER-1');
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(
      async input => accepted(input),
      { value: null },
      clock
    );
    await worker.tickOnce(h.tenantId);
    clock.nowMs += 30_000;
    await worker.tickOnce(h.tenantId);
    expect(probes()).toBe(1);
    expect(readIntent(intentId).status).toBe('blocked');
  });

  it('throttles the clock probe per tenant, not across tenants', async () => {
    const a = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    await seedClockBlockedIntent(a, 'CS-THROTTLE-A');
    const b = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    await seedClockBlockedIntent(b, 'CS-THROTTLE-B');
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(
      async input => accepted(input),
      { value: 600_000 },
      clock
    );
    await worker.tickOnce(b.tenantId);
    await worker.tickOnce(a.tenantId);
    expect(probes()).toBe(2);
  });

  it('resumes intents from an in-sync stored measurement even when the probe fails', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-STORED-1');
    measureSkew(h.tenantId, 5_000);
    const clock = { nowMs: Date.now() };
    const { worker } = workerHarness(async input => accepted(input), { value: null }, clock);
    await worker.tickOnce(h.tenantId);
    expect(readIntent(intentId).status).not.toBe('blocked');
  });

  it('skips the worker probe right after a manual clock check', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    await seedClockBlockedIntent(h, 'CS-MANUAL-1');
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(
      async input => accepted(input),
      { value: 600_000 },
      clock
    );
    worker.noteClockProbed(h.tenantId);
    await worker.tickOnce(h.tenantId);
    expect(probes()).toBe(0);
  });

  it('never probes DIAN for a clock-skew intent of another country', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-MX-1');
    patchIntentPayload(intentId, { countryCode: 'MX' });
    const clock = { nowMs: Date.now() };
    const { worker, probes } = workerHarness(
      async input => accepted(input),
      { value: 5_000 },
      clock
    );
    await worker.tickOnce(h.tenantId);
    expect(probes()).toBe(0);
  });

  it('re-queues a retried clock-skew intent whose payload the re-arm cannot read', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-V2-RETRY-1');
    patchIntentPayload(intentId, { version: 2 });
    const result = await h.caller.reports.fiscal.retryIntent({ intentId });
    expect(result).toMatchObject({ rearmed: true, status: 'queued' });
  });

  it('re-blocks a clock-skew intent retried while the clock is off, with a fresh reason', async () => {
    const h = await seedTenant({
      lastClockSkewMs: 600_000,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const intentId = await seedClockBlockedIntent(h, 'CS-REBLOCK-1');
    await h.caller.reports.fiscal.retryIntent({ intentId });
    await materializeFiscalEmissionIntent({
      db: getDatabase(),
      tenantId: h.tenantId,
      intentId,
      log: silentLog,
    });
    const reblocked = readIntent(intentId);
    expect(reblocked).toMatchObject({
      status: 'blocked',
      lastError: { reason: 'clock_skew_exceeded', details: { clockSkewMs: 600_000 } },
    });
    expect(reblocked.requestedAt).not.toBe(STALE_REQUESTED_AT);
  });

  describe('reloj adelantado que se corrige con la aplicación en uso', () => {
    const HOUR = 3_600_000;
    const CYCLE_MS = 30_000;

    beforeEach(() => {
      vi.useFakeTimers({ toFake: ['Date'], now: Date.now() });
    });
    afterEach(() => {
      vi.useRealTimers();
    });

    /** One computer: database, worker and gate read the same clock, `aheadMs` off DIAN time. */
    function computer(issue: FiscalAdapter['issue'], fetchStatus?: FiscalAdapter['fetchStatus']) {
      const realStartMs = Date.now();
      let elapsedMs = 0;
      let aheadMs = 0;
      let probes = 0;
      let online = true;
      const sync = () => vi.setSystemTime(realStartMs + elapsedMs + aheadMs);
      const adapter: FiscalAdapter = {
        providerId: 'mock-co',
        countryCode: 'CO',
        maturity: 'draft',
        capabilities: {
          transmits: true,
          supportsFetchStatus: true,
          supportsDebitNote: true,
          supportsVoid: true,
        },
        validateConfig: async () => ({ ok: true, issues: [] }),
        issue,
        voidDocument: async () => {
          throw new Error('not used');
        },
        fetchStatus: fetchStatus ?? (async () => 'accepted'),
        // Lets a declared outage sign offline instead of only waiting for the provider.
        transmitSignedContingencyXml: async () => {
          throw new Error('not used');
        },
      };
      return {
        probes: () => probes,
        setOnline(value: boolean) {
          online = value;
        },
        setAhead(ms: number) {
          aheadMs = ms;
          sync();
        },
        skip(ms: number) {
          elapsedMs += ms;
          sync();
        },
        start: () =>
          createFiscalWorker({
            db: getDatabase(),
            resolveAdapter: () => adapter,
            probeClock: async () => {
              probes += 1;
              if (!online) return null;
              return {
                serverDateIso: new Date(realStartMs + elapsedMs).toISOString(),
                clockSkewMs: aheadMs,
                measuredAtIso: new Date().toISOString(),
              };
            },
          }),
        async cycles(
          worker: ReturnType<typeof createFiscalWorker>,
          tenantId: string,
          count: number
        ) {
          for (let i = 0; i < count; i += 1) {
            elapsedMs += CYCLE_MS;
            sync();
            for (let row = 0; row < 25; row += 1) {
              if (!(await worker.tickOnce(tenantId)).processed) break;
            }
          }
        },
      };
    }

    const inSync = () => ({
      lastClockSkewMs: 0,
      lastClockSkewMeasuredAt: new Date().toISOString(),
    });
    const issuedAt = (input: FiscalAdapterIssueInput) =>
      Date.parse(`${input.issueDate}T${input.issueTime}`);
    const outboxRow = (documentId: string) =>
      getDatabase()
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.fiscalDocumentId, documentId))
        .get()!;
    const documentStatus = (documentId: string) =>
      getDatabase()
        .select({ status: fiscalDocuments.status })
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, documentId))
        .get()?.status;

    it.each([
      { aheadHours: 12, restart: false },
      { aheadHours: 12, restart: true },
      { aheadHours: 24, restart: false },
      { aheadHours: 24, restart: true },
      { aheadHours: -24, restart: false },
    ])(
      'reanuda el documento y el intento en dos ciclos ($aheadHours h, reinicio: $restart)',
      async ({ aheadHours, restart }) => {
        const pc = computer(async input => accepted(input));
        const h = await seedTenant(inSync());
        const documentId = await enqueueSale(h, 'CS-STEP-1');
        pc.setAhead(aheadHours * HOUR);
        measureSkew(h.tenantId, aheadHours * HOUR);
        const intentId = await seedClockBlockedIntent(h, 'CS-STEP-2');
        let worker = pc.start();
        await pc.cycles(worker, h.tenantId, 3);
        expect(outboxRow(documentId).lastError).toMatchObject({
          details: { providerCode: 'FISCAL_CLOCK_SKEW_EXCEEDED' },
        });
        expect(readIntent(intentId).status).toBe('blocked');

        pc.setAhead(0);
        if (restart) worker = pc.start();
        const probesBefore = pc.probes();
        await pc.cycles(worker, h.tenantId, 2);
        expect(documentStatus(documentId)).toBe('accepted');
        expect(readIntent(intentId).status).toBe('materialized');
        expect(pc.probes() - probesBefore).toBe(1);
      }
    );

    const failingOnce = (inputs: FiscalAdapterIssueInput[], providerCode: string) =>
      computer(async input => {
        inputs.push(input);
        if (inputs.length > 1) return accepted(input);
        throw new FiscalProviderError('PROVIDER_5XX', { message: 'no answer', providerCode });
      });

    it('un documento que nunca salió conserva su espera y toma la fecha corregida', async () => {
      const inputs: FiscalAdapterIssueInput[] = [];
      const pc = failingOnce(inputs, 'ISSUER_NETWORK_UNAVAILABLE');
      const h = await seedTenant();
      pc.setAhead(24 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-WAIT');
      const worker = pc.start();
      await pc.cycles(worker, h.tenantId, 1);

      pc.setAhead(0);
      await pc.cycles(worker, h.tenantId, 2);
      expect(inputs).toHaveLength(1);
      await pc.cycles(worker, h.tenantId, 1);
      expect(inputs).toHaveLength(2);
      expect(inputs[1]!.submissionUnconfirmed).toBe(false);
      expect(issuedAt(inputs[1]!)).toBe(Math.floor(Date.now() / 1_000) * 1_000);
      expect(documentStatus(documentId)).toBe('accepted');
      expect(worker.getCircuitSnapshot(h.tenantId, 'mock-co').state).toBe('closed');
    });

    it.each([
      { first: 'INCOMPLETE_ISSUER_FISCAL_PROFILE', sentBefore: false },
      { first: 'INCOMPLETE_ISSUER_FISCAL_PROFILE', sentBefore: true },
      { first: 'CONTINGENCY_NUMBER_TAKEN', sentBefore: false },
    ])(
      'un fallo local ($first) solo permite otra fecha si no hubo un envío antes ($sentBefore)',
      async ({ first, sentBefore }) => {
        const codes = [...(sentBefore ? ['SUBMISSION_UNCONFIRMED'] : []), first];
        const inputs: FiscalAdapterIssueInput[] = [];
        const pc = computer(async input => {
          inputs.push(input);
          const providerCode = codes[inputs.length - 1];
          if (!providerCode) return accepted(input);
          throw new FiscalProviderError('UNKNOWN', { message: 'not now', providerCode });
        });
        const h = await seedTenant();
        pc.setAhead(24 * HOUR);
        const documentId = await enqueueSale(h, 'CS-STEP-LOCAL');
        const worker = pc.start();
        for (const _ of codes) {
          makeDue(documentId);
          await pc.cycles(worker, h.tenantId, 1);
        }
        expect(inputs).toHaveLength(codes.length);

        pc.setAhead(0);
        makeDue(documentId);
        await pc.cycles(worker, h.tenantId, 1);
        if (sentBefore) {
          expect(inputs).toHaveLength(codes.length);
          expect(Date.parse(outboxRow(documentId).nextRetryAt!)).toBe(issuedAt(inputs[0]!));
          return;
        }
        expect(inputs[1]!.submissionUnconfirmed).toBe(false);
        expect(issuedAt(inputs[1]!)).toBe(Math.floor(Date.now() / 1_000) * 1_000);
        expect(documentStatus(documentId)).toBe('accepted');
      }
    );

    it('un documento con número de un rango que aún no rige espera el inicio del rango', async () => {
      const inputs: FiscalAdapterIssueInput[] = [];
      const pc = computer(async input => {
        inputs.push(input);
        return accepted(input);
      });
      const h = await seedTenant();
      const validFrom = new Date(Date.now() + 10 * HOUR).toISOString();
      getDatabase()
        .update(fiscalNumberingResolutions)
        .set({ validFrom })
        .where(eq(fiscalNumberingResolutions.tenantId, h.tenantId))
        .run();
      pc.setAhead(12 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-RANGE');
      const worker = pc.start();

      pc.setAhead(0);
      await pc.cycles(worker, h.tenantId, 3);
      expect(inputs).toHaveLength(0);
      expect(outboxRow(documentId)).toMatchObject({ status: 'retrying', nextRetryAt: validFrom });

      pc.skip(10 * HOUR);
      await pc.cycles(worker, h.tenantId, 1);
      expect(documentStatus(documentId)).toBe('accepted');
      expect(issuedAt(inputs[0]!)).toBe(Math.floor(Date.now() / 1_000) * 1_000);
    });

    it('un envío sin confirmar espera la fecha que ya lleva y no la cambia', async () => {
      const inputs: FiscalAdapterIssueInput[] = [];
      const pc = failingOnce(inputs, 'SUBMISSION_UNCONFIRMED');
      const h = await seedTenant();
      pc.setAhead(12 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-DOUBT');
      const worker = pc.start();
      await pc.cycles(worker, h.tenantId, 1);

      pc.setAhead(0);
      await pc.cycles(worker, h.tenantId, 4);
      expect(inputs).toHaveLength(1);
      const { nextRetryAt, lastError } = outboxRow(documentId);
      expect(Date.parse(nextRetryAt!)).toBe(issuedAt(inputs[0]!));
      expect(lastError).toMatchObject({ details: { providerCode: 'SUBMISSION_UNCONFIRMED' } });

      pc.skip(12 * HOUR);
      await pc.cycles(worker, h.tenantId, 1);
      expect(inputs[1]).toMatchObject({
        submissionUnconfirmed: true,
        issueDate: inputs[0]!.issueDate,
        issueTime: inputs[0]!.issueTime,
      });
      expect(documentStatus(documentId)).toBe('accepted');
    });

    it('un reloj atrasado por error no le pone su fecha a un documento bien fechado', async () => {
      const inputs: FiscalAdapterIssueInput[] = [];
      const pc = failingOnce(inputs, 'ISSUER_NETWORK_UNAVAILABLE');
      const h = await seedTenant();
      const documentId = await enqueueSale(h, 'CS-STEP-BEHIND');
      const worker = pc.start();
      await pc.cycles(worker, h.tenantId, 1);

      pc.setAhead(-12 * HOUR);
      await pc.cycles(worker, h.tenantId, 4);
      expect(inputs).toHaveLength(1);
      pc.setAhead(0);
      await pc.cycles(worker, h.tenantId, 2);
      expect(issuedAt(inputs[1]!)).toBeGreaterThanOrEqual(issuedAt(inputs[0]!));
      expect(documentStatus(documentId)).toBe('accepted');
    });

    it.each(
      (
        [
          ['equipo en 2020', () => Date.UTC(2020, 0, 1) - Date.now()],
          ['equipo 12 h atrasado', () => -12 * HOUR],
        ] as const
      ).flatMap(([clock, offset]) =>
        (['no responde', 'no toca todavía', 'no se hace por una caída declarada'] as const).map(
          probe => ({ clock, offset, probe })
        )
      )
    )(
      'un documento bien fechado conserva su fecha si la medición $probe ($clock)',
      async ({ offset, probe }) => {
        const inputs: FiscalAdapterIssueInput[] = [];
        const pc = computer(async input => {
          inputs.push(input);
          return accepted(input);
        });
        const h = await seedTenant({ dianOutageDeclared: probe.includes('caída') });
        const documentId = await enqueueSale(h, 'CS-STEP-KEEP');
        const emittedAt = () =>
          getDatabase()
            .select({ emittedAt: fiscalDocuments.emittedAt })
            .from(fiscalDocuments)
            .where(eq(fiscalDocuments.id, documentId))
            .get()!.emittedAt;
        const before = { emittedAt: emittedAt(), payload: outboxRow(documentId).payload };

        pc.setAhead(offset());
        pc.setOnline(probe !== 'no responde');
        const worker = pc.start();
        if (probe === 'no toca todavía') worker.noteClockProbed(h.tenantId);
        await pc.cycles(worker, h.tenantId, 1);
        expect(inputs).toHaveLength(0);
        expect(pc.probes()).toBe(probe === 'no responde' ? 1 : 0);
        expect(outboxRow(documentId)).toMatchObject({
          status: 'retrying',
          attempts: 0,
          payload: before.payload,
          lastError: { details: { providerCode: 'CLOCK_UNCONFIRMED' } },
        });

        pc.setAhead(0);
        await pc.cycles(worker, h.tenantId, 1);
        expect(inputs).toHaveLength(1);
        expect(inputs[0]!.submissionUnconfirmed).toBe(false);
        expect(documentStatus(documentId)).toBe('accepted');
        expect({ emittedAt: emittedAt(), payload: outboxRow(documentId).payload }).toEqual(before);
      }
    );

    it.each([
      { name: 'reciente y de antes de un retroceso de 40 s', daysAgo: 0, aheadMs: -40_000 },
      { name: 'de hace tres días', daysAgo: 3, aheadMs: -12 * HOUR },
    ])('una medición guardada no confirma el reloj ($name)', async ({ daysAgo, aheadMs }) => {
      const pc = computer(async input => accepted(input));
      const h = await seedTenant();
      measureSkew(h.tenantId, 0, Date.now() - daysAgo * 24 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-STORED');
      const { payload } = outboxRow(documentId);
      pc.setOnline(false);
      pc.setAhead(aheadMs);
      await pc.cycles(pc.start(), h.tenantId, 1);
      expect(outboxRow(documentId)).toMatchObject({ status: 'retrying', payload });
    });

    it('sin conexión, un documento con fecha futura sale cuando llega esa fecha', async () => {
      const inputs: FiscalAdapterIssueInput[] = [];
      const pc = failingOnce(inputs, 'ISSUER_NETWORK_UNAVAILABLE');
      const h = await seedTenant();
      pc.setAhead(12 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-OFFLINE');
      const worker = pc.start();
      await pc.cycles(worker, h.tenantId, 1);

      pc.setAhead(0);
      pc.setOnline(false);
      await pc.cycles(worker, h.tenantId, 10);
      expect(inputs).toHaveLength(1);
      expect(outboxRow(documentId).lastError).toMatchObject({
        details: { providerCode: 'ISSUER_NETWORK_UNAVAILABLE' },
      });

      pc.skip(12 * HOUR);
      await pc.cycles(worker, h.tenantId, 1);
      expect(inputs).toHaveLength(2);
      expect(issuedAt(inputs[1]!)).toBe(issuedAt(inputs[0]!));
      expect(documentStatus(documentId)).toBe('accepted');
    });

    it('una sola medición reanuda todos los documentos con fecha futura', async () => {
      const inputs: FiscalAdapterIssueInput[] = [];
      const pc = computer(async input => {
        inputs.push(input);
        return accepted(input);
      });
      const h = await seedTenant();
      pc.setAhead(24 * HOUR);
      const documentIds = [
        await enqueueSale(h, 'CS-STEP-MANY-1'),
        await enqueueSale(h, 'CS-STEP-MANY-2'),
        await enqueueSale(h, 'CS-STEP-MANY-3'),
      ];
      pc.setAhead(0);
      await pc.cycles(pc.start(), h.tenantId, 1);
      expect(documentIds.map(documentStatus)).toEqual(['accepted', 'accepted', 'accepted']);
      expect(pc.probes()).toBe(1);
      for (const input of inputs) expect(issuedAt(input)).toBeLessThanOrEqual(Date.now());
    });

    it.each([
      {
        name: 'sin internet',
        error: new TypeError('fetch failed', { cause: { code: 'ENOTFOUND' } }),
      },
      { name: 'sin respuesta', error: new DOMException('timed out', 'TimeoutError') },
    ])('el adaptador real firma con la fecha del documento ($name)', async ({ error }) => {
      let answer: (() => Response) | null = null;
      const real = new ColombiaDianAdapter({
        credentials: makeSelfSignedTestCreds(),
        fetchImpl: async () => {
          if (!answer) throw error;
          return answer();
        },
      });
      const pc = computer(input => real.issue(input));
      const h = await seedTenant();
      pc.setAhead(24 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-REAL');
      const worker = pc.start();
      await pc.cycles(worker, h.tenantId, 1);
      expect(documentStatus(documentId)).toBe('contingency');

      pc.setAhead(0);
      answer = () =>
        new Response(
          '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><SendBillSyncResponse><SendBillSyncResult><b:IsValid>true</b:IsValid><b:StatusCode>00</b:StatusCode></SendBillSyncResult></SendBillSyncResponse></s:Body></s:Envelope>',
          { status: 200 }
        );
      await pc.cycles(worker, h.tenantId, 4);
      if (documentStatus(documentId) !== 'accepted') {
        pc.skip(24 * HOUR);
        await pc.cycles(worker, h.tenantId, 1);
      }
      const doc = getDatabase()
        .select()
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, documentId))
        .get()!;
      expect(doc.status).toBe('accepted');
      const tag = (name: string) => doc.xmlRef!.match(new RegExp(`<${name}>([^<]+)`))![1]!;
      const issued = Date.parse(`${tag('cbc:IssueDate')}T${tag('cbc:IssueTime')}`);
      const signed = Date.parse(tag('xades:SigningTime'));
      expect(Math.abs(signed - issued)).toBeLessThan(10 * CYCLE_MS);
    });

    it('reintenta un intento sin numerar que quedó aplazado en el futuro', async () => {
      const pc = computer(async input => accepted(input));
      const h = await seedTenant({ ...inSync(), lastClockSkewMs: 600_000 });
      const intentId = await seedClockBlockedIntent(h, 'CS-STEP-INTENT');
      patchIntentPayload(intentId, { requestedAt: new Date().toISOString() });
      const worker = pc.start();
      pc.setAhead(24 * HOUR);
      measureSkew(h.tenantId, 24 * HOUR);
      await pc.cycles(worker, h.tenantId, 1);
      getDatabase()
        .update(fiscalEmissionIntents)
        .set({
          status: 'retrying',
          lastError: null,
          nextRetryAt: new Date(Date.now() + CYCLE_MS).toISOString(),
          updatedAt: new Date().toISOString(),
        })
        .where(eq(fiscalEmissionIntents.id, intentId))
        .run();

      pc.setAhead(0);
      measureSkew(h.tenantId, 0);
      await pc.cycles(worker, h.tenantId, 2);
      expect(readIntent(intentId).status).toBe('materialized');
    });

    it('programa la próxima consulta con la hora corregida si el reloj cambia durante la consulta', async () => {
      const pc = computer(
        async input => ({ ...accepted(input), status: 'sent' }),
        async () => {
          pc.setAhead(0);
          return 'sent';
        }
      );
      const h = await seedTenant();
      pc.setAhead(24 * HOUR);
      const documentId = await enqueueSale(h, 'CS-STEP-POLL');
      const worker = pc.start();
      await pc.cycles(worker, h.tenantId, 2);
      expect(Date.parse(outboxRow(documentId).nextRetryAt!) - Date.now()).toBeLessThanOrEqual(
        CYCLE_MS
      );
    });
  });
});
