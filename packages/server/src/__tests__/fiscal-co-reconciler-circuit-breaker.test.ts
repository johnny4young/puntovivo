/**
 * Reconciler, contingency retransmission, circuit breaker and document retries.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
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
import {
  createFiscalWorker,
  getDefaultFiscalWorker,
  type FiscalOutboxPayload,
} from '../services/fiscal/fiscal-worker.js';
import { FiscalCircuitBreaker } from '../services/fiscal/circuit-breaker.js';
import type {
  FiscalAdapter,
  FiscalAdapterIssueInput,
  FiscalAdapterIssueResult,
} from '../services/fiscal/adapter.js';
import { restoreContingencyDocuments } from '../services/fiscal/contingency-restoration.js';
import { readCoFiscalSettings } from '../services/fiscal/packs/co/settings.js';
import { FiscalProviderError } from '../services/fiscal/errors.js';
import { __withExpectedTestLogs } from '../logging/logger.js';
import { appRouter } from '../trpc/router.js';
import { makeFreshContextFactory } from './utils/criticalCommandFixture.js';

function makeIssueInput(
  tenantId: string,
  resolutionId: string,
  consecutive: number
): FiscalAdapterIssueInput {
  return {
    tenantId,
    source: 'sale',
    sourceId: `sale-${consecutive}`,
    kind: 'FEV',
    issueDate: '2026-12-01',
    issueTime: '05:00:00-05:00',
    environment: '2',
    issuerNit: '900373115-3',
    issuerName: 'Comercializadora Andina SAS',
    currencyCode: 'COP',
    localeCode: 'es-CO',
    paymentMethod: 'cash',
    resolution: {
      id: resolutionId,
      resolutionNumber: '18760000001',
      prefix: 'SETP',
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      consecutive,
      documentNumber: `SETP${consecutive}`,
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
    subtotal: 10000,
    ivaAmount: 1900,
    incAmount: 0,
    icaAmount: 0,
    discountAmount: 0,
    totalAmount: 11900,
    lines: [
      {
        lineNumber: 1,
        productName: 'Producto prueba',
        productSku: 'SKU-1',
        unitMeasureCode: '94',
        quantity: 1,
        unitPrice: 10000,
        taxRate: 19,
        taxAmount: 1900,
        discountAmount: 0,
        taxCategoryCode: '01',
        lineTotal: 10000,
      },
    ],
  };
}

describe('DIAN reconciler, contingency retransmission, circuit breaker & retryDocument', () => {
  let server: PuntovivoServer;
  let tenantId: string;
  let userId: string;
  let userEmail: string;
  let siteId: string;
  let resolutionId: string;
  let consecutiveSeq = 990001000;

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

    const nowIso = new Date().toISOString();
    await db
      .insert(tenantLocaleSettings)
      .values({
        tenantId,
        countryCode: 'CO',
        localeOverride: null,
        currencyOverride: null,
        timezoneOverride: null,
        firstDayOfWeekOverride: null,
        updatedAt: nowIso,
      })
      .onConflictDoUpdate({
        target: tenantLocaleSettings.tenantId,
        set: { countryCode: 'CO', updatedAt: nowIso },
      });

    resolutionId = `res-rec-${nanoid(6)}`;
    await db.insert(fiscalNumberingResolutions).values({
      id: resolutionId,
      tenantId,
      siteId,
      kind: 'FEV',
      prefix: 'SETP',
      resolutionNumber: '18760000001',
      fromNumber: 990000000,
      toNumber: 995000000,
      currentNumber: 990001000,
      validFrom: '2026-01-01T00:00:00.000Z',
      validUntil: '2027-12-31T23:59:59.000Z',
      technicalKey: 'fc8eac422eba16e22ffd8c6f94b3f40a6e38162c',
      isActive: true,
    });
  });

  beforeEach(async () => {
    const db = getDatabase();
    await db.delete(fiscalOutbox).where(eq(fiscalOutbox.tenantId, tenantId));
    await db.delete(fiscalDocuments).where(eq(fiscalDocuments.tenantId, tenantId));
  });

  afterAll(async () => {
    await server.close();
  });

  async function seedQueuedDoc(opts?: {
    docStatus?: 'pending' | 'sent' | 'contingency' | 'accepted' | 'rejected';
    outboxStatus?:
      'queued' | 'awaiting_confirmation' | 'contingency' | 'accepted' | 'retrying' | 'dead_letter';
    providerResponse?: Record<string, unknown> | null;
    nextRetryAt?: string | null;
    cufe?: string;
    xmlRef?: string;
    lastError?: Record<string, unknown>;
  }) {
    const db = getDatabase();
    const consecutive = ++consecutiveSeq;
    const docId = `doc-rec-${nanoid(6)}`;
    const outboxId = `ob-rec-${nanoid(6)}`;
    const cufe = opts?.cufe ?? `cufe-${docId}`;
    const adapterInput = makeIssueInput(tenantId, resolutionId, consecutive);
    const payload: FiscalOutboxPayload = {
      countryCode: 'CO',
      providerId: 'co-dian-direct',
      fiscalDocumentId: docId,
      adapterInput,
    };

    await db.insert(fiscalDocuments).values({
      id: docId,
      tenantId,
      source: 'sale',
      sourceId: adapterInput.sourceId,
      kind: 'FEV',
      resolutionId,
      consecutive,
      documentNumber: adapterInput.resolution.documentNumber,
      cufe,
      status: opts?.docStatus ?? 'pending',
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
      providerResponse: opts?.providerResponse ?? null,
      xmlRef: opts?.xmlRef ?? null,
      emittedByUserId: userId,
      emittedAt: '2026-12-01T10:00:00.000Z',
    });

    await db.insert(fiscalOutbox).values({
      id: outboxId,
      tenantId,
      fiscalDocumentId: docId,
      providerId: 'co-dian-direct',
      cufe,
      status: opts?.outboxStatus ?? 'queued',
      attempts: 0,
      nextRetryAt: opts?.nextRetryAt ?? null,
      lastError: opts?.lastError ?? null,
      payload: payload as unknown as Record<string, unknown>,
    });

    return { docId, outboxId, cufe, documentNumber: adapterInput.resolution.documentNumber };
  }

  function makeStubAdapter(impl: {
    issue?: FiscalAdapter['issue'];
    fetchStatus?: FiscalAdapter['fetchStatus'];
    transmit?: NonNullable<FiscalAdapter['transmitSignedContingencyXml']>;
  }): FiscalAdapter {
    return {
      ...(impl.transmit ? { transmitSignedContingencyXml: impl.transmit } : {}),
      providerId: 'co-dian-direct',
      countryCode: 'CO',
      maturity: 'certified',
      capabilities: {
        supportsVoid: true,
        supportsDebitNote: true,
        supportsFetchStatus: true,
        transmits: true,
      },
      validateConfig: async () => ({ ok: true, issues: [] }),
      issue:
        impl.issue ??
        (async () => ({
          cufe: 'cufe-ok',
          status: 'accepted',
          providerId: 'co-dian-direct',
          providerResponse: { ok: true },
          xmlRef: '<Invoice/>',
        })),
      voidDocument: async () => {
        throw new Error('unused');
      },
      fetchStatus: impl.fetchStatus ?? (async () => 'accepted'),
    };
  }

  it('keeps contingency non-terminal and reconciler retransmits when adapter recovers', async () => {
    const db = getDatabase();
    let clockMs = Date.parse('2026-12-01T10:00:00.000Z');

    const issueSpy = vi.fn<FiscalAdapter['issue']>();
    issueSpy
      .mockResolvedValueOnce({
        cufe: 'cufe-cont-1',
        status: 'contingency',
        providerId: 'co-dian-direct',
        providerResponse: {
          contingencyReason: 'DIAN_HTTP_503',
          contingencyStartedAt: '2026-12-01T10:00:00.000Z',
          contingencyDeadlineAt: '2026-12-03T10:00:00.000Z',
        },
        xmlRef: '<Invoice>contingency</Invoice>',
      } satisfies FiscalAdapterIssueResult)
      .mockResolvedValueOnce({
        cufe: 'cufe-cont-1',
        status: 'accepted',
        providerId: 'co-dian-direct',
        providerResponse: { retransmitted: true },
        xmlRef: '<Invoice>accepted</Invoice>',
      } satisfies FiscalAdapterIssueResult);

    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue: issueSpy }),
      circuitCooldownMs: 30_000,
      now: () => clockMs,
    });

    const { docId, outboxId } = await seedQueuedDoc();

    // 1. First tick hits outage -> doc=contingency, outbox=contingency (non-terminal), circuit opens.
    const r1 = await worker.tickOnce(tenantId);
    expect(r1.outcome).toBe('retrying');

    const [doc1] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId));
    const [ob1] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    expect(doc1?.status).toBe('contingency');
    expect(ob1?.status).toBe('contingency');
    expect(ob1?.nextRetryAt).toBe('2026-12-01T10:00:30.000Z');
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('open');

    // 2. Advance past cooldown -> reconciler retransmits and settles to accepted, closing circuit.
    clockMs += 31_000;
    const r2 = await worker.reconcileOnce(tenantId);
    expect(r2.outcome).toBe('completed');

    const [doc2] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId));
    const [ob2] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    expect(doc2?.status).toBe('accepted');
    expect(ob2?.status).toBe('accepted');
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('closed');
  });

  it('defers sent documents to awaiting_confirmation and reconciles via fetchStatus to accepted or rejected', async () => {
    const db = getDatabase();
    let clockMs = Date.parse('2026-12-01T11:00:00.000Z');

    const issueSpy = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => ({
      cufe: `cufe-sent-${input.resolution.consecutive}`,
      status: 'sent',
      providerId: 'co-dian-direct',
      providerResponse: { zipKey: `zip-${input.resolution.consecutive}` },
      xmlRef: '<Invoice>sent</Invoice>',
    }));
    const fetchStatusSpy = vi.fn<FiscalAdapter['fetchStatus']>();
    fetchStatusSpy
      .mockResolvedValueOnce('sent') // still processing on first poll
      .mockResolvedValueOnce('accepted') // accepted on second poll
      .mockResolvedValueOnce('rejected'); // second doc rejected

    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue: issueSpy, fetchStatus: fetchStatusSpy }),
      sentPollIntervalMs: 10_000,
      now: () => clockMs,
    });

    const d1 = await seedQueuedDoc();
    const d2 = await seedQueuedDoc();

    // Emit both -> both land in awaiting_confirmation (non-terminal) with doc=sent.
    await worker.tickOnce(tenantId);
    await worker.tickOnce(tenantId);
    expect(issueSpy).toHaveBeenCalledTimes(2);

    const [ob1] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, d1.outboxId));
    const [doc1] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, d1.docId));
    expect(ob1?.status).toBe('awaiting_confirmation');
    expect(doc1?.status).toBe('sent');

    // Advance past first poll interval -> poll d1 returns 'sent' (stays awaiting_confirmation).
    clockMs += 11_000;
    const poll1 = await worker.reconcileOnce(tenantId);
    expect(poll1.outcome).toBe('retrying');
    expect(fetchStatusSpy).toHaveBeenCalledTimes(1);

    // Advance further -> poll d1 returns 'accepted', poll d2 returns 'rejected'.
    clockMs += 60_000;
    await worker.reconcileOnce(tenantId);
    await worker.reconcileOnce(tenantId);

    const [doc1Final] = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, d1.docId));
    const [ob1Final] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, d1.outboxId));
    const [doc2Final] = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, d2.docId));
    const [ob2Final] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, d2.outboxId));

    // Either order of d1/d2 poll resolves one accepted and one rejected without re-calling issue.
    expect(issueSpy).toHaveBeenCalledTimes(2);
    expect([doc1Final?.status, doc2Final?.status].sort()).toEqual(['accepted', 'rejected']);
    expect([ob1Final?.status, ob2Final?.status].sort()).toEqual(['accepted', 'dead_letter']);
  });

  it('short-circuits subsequent queued documents into contingency immediately when circuit breaker is open', async () => {
    const db = getDatabase();
    const clockMs = Date.parse('2026-12-01T12:00:00.000Z');
    const breaker = new FiscalCircuitBreaker({ cooldownMs: 60_000, now: () => clockMs });

    const issueSpy = vi.fn<FiscalAdapter['issue']>().mockResolvedValueOnce({
      cufe: 'cufe-outage-1',
      status: 'contingency',
      providerId: 'co-dian-direct',
      providerResponse: { contingencyReason: 'NETWORK_TIMEOUT' },
      xmlRef: '<Invoice>cont</Invoice>',
    });

    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue: issueSpy }),
      circuitBreaker: breaker,
      now: () => clockMs,
    });

    const d1 = await seedQueuedDoc();
    const d2 = await seedQueuedDoc();

    // First doc calls adapter.issue and opens circuit breaker.
    await worker.tickOnce(tenantId);
    expect(issueSpy).toHaveBeenCalledTimes(1);
    expect(breaker.getSnapshot(tenantId, 'co-dian-direct').state).toBe('open');

    // Second doc MUST short-circuit without calling adapter.issue at all.
    const r2 = await worker.tickOnce(tenantId);
    expect(r2.outcome).toBe('retrying');
    expect(issueSpy).toHaveBeenCalledTimes(1);

    const [doc2] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, d2.docId));
    const [ob2] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, d2.outboxId));
    expect(doc2?.status).toBe('contingency');
    // It was never signed, so no legal deadline may show on it.
    expect(doc2?.providerResponse).toBeNull();
    expect(ob2?.status).toBe('contingency');
    expect(d1.docId).not.toBe(d2.docId);
  });

  it('prioritizes contingency retransmission by earliest deadline', async () => {
    const db = getDatabase();
    const clockMs = Date.parse('2026-12-02T00:00:00.000Z');
    const retransmittedOrder: string[] = [];

    const issueSpy = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => {
      retransmittedOrder.push(input.resolution.documentNumber);
      return {
        cufe: `cufe-ok-${input.resolution.consecutive}`,
        status: 'accepted',
        providerId: 'co-dian-direct',
        providerResponse: { ok: true },
        xmlRef: '<Invoice/>',
      };
    });

    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue: issueSpy }),
      now: () => clockMs,
    });

    const later = await seedQueuedDoc({
      docStatus: 'contingency',
      outboxStatus: 'contingency',
      providerResponse: { transmitted: false, contingencyDeadlineAt: '2026-12-05T00:00:00.000Z' },
      nextRetryAt: null,
    });
    const urgent = await seedQueuedDoc({
      docStatus: 'contingency',
      outboxStatus: 'contingency',
      providerResponse: { transmitted: false, contingencyDeadlineAt: '2026-12-02T06:00:00.000Z' },
      nextRetryAt: null,
    });

    await worker.reconcileOnce(tenantId);
    await worker.reconcileOnce(tenantId);

    expect(retransmittedOrder).toEqual([urgent.documentNumber, later.documentNumber]);
  });

  it('retryDocument rearms sent and contingency documents', async () => {
    const db = getDatabase();
    const fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      siteId,
      deviceId: 'dev-rec',
      defaultRole: 'admin',
    });
    const caller = appRouter.createCaller(fresh());

    const deferredSent = await seedQueuedDoc({
      docStatus: 'sent',
      outboxStatus: 'awaiting_confirmation',
      nextRetryAt: '2099-01-01T00:00:00.000Z',
    });
    const acceptedDoc = await seedQueuedDoc({
      docStatus: 'accepted',
      outboxStatus: 'accepted',
      nextRetryAt: null,
    });

    const tickSpy = vi
      .spyOn(getDefaultFiscalWorker()!, 'tickOnce')
      .mockResolvedValue({ processed: false });
    const reconcileSpy = vi
      .spyOn(getDefaultFiscalWorker()!, 'reconcileOnce')
      .mockResolvedValue({ processed: false });
    try {
      // Deferred awaiting_confirmation clears nextRetryAt and wakes reconciler.
      const rDef = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: deferredSent.docId,
      });
      expect(rDef.rearmed).toBe(true);
      const [obDef] = await db
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.id, deferredSent.outboxId));
      expect(obDef?.nextRetryAt).toBeNull();

      // Dead-lettered `sent` document requeues into `awaiting_confirmation` without downgrading doc to `pending`.
      const deadLetterSent = await seedQueuedDoc({
        docStatus: 'sent',
        outboxStatus: 'dead_letter',
        cufe: 'real-sent-cufe-deadletter',
      });
      const rDlSent = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: deadLetterSent.docId,
      });
      expect(rDlSent.requeuedAs).toBeTruthy();
      const [dlDocAfter] = await db
        .select()
        .from(fiscalDocuments)
        .where(eq(fiscalDocuments.id, deadLetterSent.docId));
      const [dlObNew] = await db
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.id, rDlSent.requeuedAs!));
      expect(dlDocAfter?.status).toBe('sent');
      expect(dlObNew?.status).toBe('awaiting_confirmation');

      // An unsigned document that may have arrived keeps that evidence in its new attempt.
      const lastError = {
        errorCode: 'PROVIDER_5XX',
        details: { providerCode: 'SUBMISSION_UNCONFIRMED' },
      };
      const doubtful = await seedQueuedDoc({
        docStatus: 'contingency',
        outboxStatus: 'dead_letter',
        lastError,
      });
      const requeued = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: doubtful.docId,
      });
      const [doubtfulRow] = await db
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.id, requeued.requeuedAs!));
      expect(doubtfulRow).toMatchObject({ status: 'contingency', lastError });

      // Refused credentials are not a verdict on the document; a rejection is.
      for (const [errorCode, kept] of [
        ['AUTH_FAILED', { errorCode: 'AUTH_FAILED' }],
        ['PROVIDER_REJECTED', null],
      ] as const) {
        const refused = await seedQueuedDoc({
          docStatus: 'rejected',
          outboxStatus: 'dead_letter',
          lastError: { errorCode },
        });
        const again = await caller.reports.fiscal.retryDocument({
          fiscalDocumentId: refused.docId,
        });
        const [againRow] = await db
          .select()
          .from(fiscalOutbox)
          .where(eq(fiscalOutbox.id, again.requeuedAs!));
        expect(againRow?.lastError).toEqual(kept);
      }

      // Truly accepted document remains a safe no-op.
      const rAcc = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: acceptedDoc.docId,
      });
      expect(rAcc.rearmed).toBe(false);
      expect(tickSpy.mock.calls.length + reconcileSpy.mock.calls.length).toBe(5);
    } finally {
      tickSpy.mockRestore();
      reconcileSpy.mockRestore();
    }
  });

  it('completes draft pending adapters (MX/CL) without entering contingency or opening circuit breaker', async () => {
    const db = getDatabase();
    const pendingAdapter = makeStubAdapter({
      issue: async () => ({
        cufe: 'draft-mx-1',
        status: 'pending',
        providerId: 'co-dian-direct',
        providerResponse: { draft: true },
        xmlRef: '<cfdi:Comprobante/>',
      }),
    });
    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => pendingAdapter,
    });
    const { docId, outboxId } = await seedQueuedDoc();

    const r = await worker.tickOnce(tenantId);
    expect(r.outcome).toBe('completed');

    const [doc] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId));
    const [ob] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    expect(doc?.status).toBe('pending');
    expect(ob?.status).toBe('accepted');
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('closed');
  });

  const SIGNED_IN_OUTAGE = {
    transmitted: false,
    contingencyType: '04',
    contingencyCause: 'dian_outage',
    contingencyReason: 'DIAN_HTTP_503',
    contingencyStartedAt: '2026-12-01T10:00:00.000Z',
    contingencyDeadlineAt: '2026-12-03T10:00:00.000Z',
    contingencyDeadlineBasis: 'contingency_started',
  };
  const HELD = { errorCode: 'PROVIDER_5XX', details: { providerCode: 'CONTINGENCY_PENDING' } };
  const seedSigned = (opts: Parameters<typeof seedQueuedDoc>[0] = {}) =>
    seedQueuedDoc({
      docStatus: 'contingency',
      outboxStatus: 'contingency',
      providerResponse: SIGNED_IN_OUTAGE,
      xmlRef: '<Invoice>signed</Invoice>',
      ...opts,
    });
  async function readBoth(seeded: { docId: string; outboxId: string }) {
    const db = getDatabase();
    const doc = await db
      .select()
      .from(fiscalDocuments)
      .where(eq(fiscalDocuments.id, seeded.docId))
      .get();
    const row = await db
      .select()
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.id, seeded.outboxId))
      .get();
    return { doc: doc!, row: row! };
  }
  const unavailable = (providerCode = 'DIAN_HTTP_503', details = {}) =>
    new FiscalProviderError('PROVIDER_5XX', { message: 'down', providerCode, details });

  it('keeps sending the same signed XML, however long the outage lasts', async () => {
    let clockMs = Date.parse('2026-12-01T10:00:00.000Z');
    const issue = vi.fn<FiscalAdapter['issue']>();
    const transmit = vi.fn(async () => {
      throw unavailable();
    });
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ issue, transmit }),
      circuitCooldownMs: 30_000,
      now: () => clockMs,
    });
    const seeded = await seedSigned();

    for (let attempt = 0; attempt < 12; attempt++) {
      await worker.reconcileOnce(tenantId);
      clockMs += 60 * 60_000;
    }

    expect(issue).not.toHaveBeenCalled();
    expect(transmit).toHaveBeenCalledTimes(12);
    expect(transmit).toHaveBeenLastCalledWith(
      expect.objectContaining({ signedXml: '<Invoice>signed</Invoice>', cufe: seeded.cufe })
    );
    const { doc, row } = await readBoth(seeded);
    expect(doc).toMatchObject({ status: 'contingency', retries: 12 });
    expect(doc.providerResponse).toEqual(SIGNED_IN_OUTAGE);
    expect(row).toMatchObject({ status: 'contingency', attempts: 0 });
  });

  it('starts the 48 hours and releases the waiting documents when DIAN answers again', async () => {
    let clockMs = Date.parse('2026-12-04T10:00:00.000Z');
    const transmit = vi
      .fn<NonNullable<FiscalAdapter['transmitSignedContingencyXml']>>()
      .mockRejectedValueOnce(unavailable())
      .mockImplementation(async input => ({
        cufe: input.cufe,
        status: 'accepted',
        providerId: 'co-dian-direct',
        providerResponse: { ...input.previousProviderResponse, transmitted: true },
        xmlRef: input.signedXml,
      }));
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ transmit }),
      circuitCooldownMs: 30_000,
      now: () => clockMs,
    });
    const first = await seedSigned();
    const waiting = await seedSigned({ nextRetryAt: '2099-01-01T00:00:00.000Z', lastError: HELD });
    const issuerSide = await seedSigned({
      lastError: HELD,
      nextRetryAt: '2099-01-01T00:00:00.000Z',
      providerResponse: {
        ...SIGNED_IN_OUTAGE,
        contingencyType: '03',
        contingencyCause: 'issuer_outage',
      },
    });

    await worker.reconcileOnce(tenantId);
    expect((await readBoth(waiting)).doc.providerResponse).toEqual(SIGNED_IN_OUTAGE);
    clockMs += 31_000;
    await worker.reconcileOnce(tenantId);

    expect((await readBoth(first)).doc.status).toBe('accepted');
    const held = await readBoth(waiting);
    expect(held.row.nextRetryAt).toBeNull();
    expect(held.doc.providerResponse).toMatchObject({
      serviceRestoredAt: '2026-12-04T10:00:31.000Z',
      contingencyDeadlineAt: '2026-12-06T10:00:31.000Z',
      contingencyDeadlineBasis: 'service_restored',
    });
    const other = await readBoth(issuerSide);
    expect(other.row.nextRetryAt).toBeNull();
    expect(other.doc.providerResponse).not.toHaveProperty('serviceRestoredAt');
  });

  it('signs the next sale in contingency when the outage is already proved', async () => {
    const clockMs = Date.parse('2026-12-01T12:00:00.000Z');
    const issue = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => ({
      cufe: `cufe-${input.resolution.consecutive}`,
      status: 'contingency',
      providerId: 'co-dian-direct',
      providerResponse: SIGNED_IN_OUTAGE,
      xmlRef: '<Invoice>signed</Invoice>',
    }));
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ issue, transmit: vi.fn() }),
      circuitCooldownMs: 60_000,
      now: () => clockMs,
    });
    await seedQueuedDoc();
    const second = await seedQueuedDoc();
    await worker.tickOnce(tenantId);
    await worker.tickOnce(tenantId);

    expect(issue.mock.calls.map(([input]) => input.knownOutage)).toEqual([
      undefined,
      {
        cause: 'dian_outage',
        reasonCode: 'DIAN_HTTP_503',
        startedAtIso: '2026-12-01T12:00:00.000Z',
      },
    ]);
    const { doc, row } = await readBoth(second);
    expect(doc).toMatchObject({ status: 'contingency', xmlRef: '<Invoice>signed</Invoice>' });
    expect(row).toMatchObject({
      status: 'contingency',
      attempts: 0,
      nextRetryAt: '2026-12-01T12:01:00.000Z',
    });
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').failureCount).toBe(1);
  });

  it('remembers when the outage began after a restart', async () => {
    const restartedAt = '2026-12-01T15:00:00.000Z';
    const issue = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => ({
      cufe: `cufe-${input.resolution.consecutive}`,
      status: 'contingency',
      providerId: 'co-dian-direct',
      providerResponse: { ...SIGNED_IN_OUTAGE, contingencyStartedAt: restartedAt },
      xmlRef: '<Invoice>signed</Invoice>',
    }));
    await seedSigned({ nextRetryAt: '2099-01-01T00:00:00.000Z', lastError: HELD });
    const first = await seedQueuedDoc();
    await seedQueuedDoc();
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ issue, transmit: vi.fn() }),
      now: () => Date.parse(restartedAt),
    });
    await worker.tickOnce(tenantId);
    await worker.tickOnce(tenantId);

    expect((await readBoth(first)).doc.providerResponse).toEqual(SIGNED_IN_OUTAGE);
    expect(issue.mock.calls[1]![0].knownOutage).toMatchObject({
      startedAtIso: SIGNED_IN_OUTAGE.contingencyStartedAt,
    });
  });

  it.each(['dian_outage', 'issuer_outage'] as const)(
    'does not resurrect an ended %s after a restart',
    async contingencyCause => {
      let clockMs = Date.parse('2026-12-02T10:00:00.000Z');
      const waiting = { nextRetryAt: '2099-01-01T00:00:00.000Z' };
      const providerResponse = { ...SIGNED_IN_OUTAGE, contingencyCause };
      const transmit = vi
        .fn<NonNullable<FiscalAdapter['transmitSignedContingencyXml']>>()
        .mockImplementationOnce(async input => ({
          cufe: input.cufe,
          status: 'accepted',
          providerId: 'co-dian-direct',
          providerResponse: null,
          xmlRef: input.signedXml,
        }))
        .mockRejectedValue(unavailable('DOWN', { contingencyCause }));
      const startWorker = () =>
        createFiscalWorker({
          db: getDatabase(),
          resolveAdapter: () => makeStubAdapter({ transmit }),
          now: () => clockMs,
        });
      await seedSigned({ providerResponse });
      const stranded = await seedSigned({ providerResponse, ...waiting });
      await startWorker().reconcileOnce(tenantId);

      await getDatabase()
        .update(fiscalOutbox)
        .set({ nextRetryAt: null })
        .where(eq(fiscalOutbox.id, stranded.outboxId));
      clockMs = Date.parse('2026-12-05T10:00:00.000Z');
      const restarted = startWorker();
      await restarted.reconcileOnce(tenantId);
      expect(restarted.getCircuitSnapshot(tenantId, 'co-dian-direct')).toMatchObject({
        state: 'open',
        outageStartedAt: '2026-12-05T10:00:00.000Z',
      });
    }
  );

  it('waits unsigned after a timeout, and knows which document may have arrived', async () => {
    let clockMs = Date.parse('2026-12-01T12:00:00.000Z');
    const issue = vi
      .fn<FiscalAdapter['issue']>()
      .mockRejectedValueOnce(unavailable('SUBMISSION_UNCONFIRMED'))
      .mockImplementation(async input => ({
        cufe: `cufe-${input.resolution.consecutive}`,
        status: 'accepted',
        providerId: 'co-dian-direct',
        providerResponse: null,
        xmlRef: '<Invoice/>',
      }));
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ issue, transmit: vi.fn() }),
      circuitCooldownMs: 30_000,
      now: () => clockMs,
    });
    const timedOut = await seedQueuedDoc();
    const neverSent = await seedQueuedDoc();
    await worker.tickOnce(tenantId);
    await worker.tickOnce(tenantId);
    expect(issue).toHaveBeenCalledTimes(1);
    expect((await readBoth(neverSent)).row).toMatchObject({ status: 'contingency', attempts: 0 });

    const makeDue = () =>
      getDatabase()
        .update(fiscalOutbox)
        .set({ nextRetryAt: null })
        .where(eq(fiscalOutbox.id, timedOut.outboxId));
    // Waiting for the open circuit must not erase that the first attempt timed out.
    await makeDue();
    await worker.tickOnce(tenantId);
    expect(issue).toHaveBeenCalledTimes(1);
    clockMs += 31_000;
    await makeDue();
    await worker.tickOnce(tenantId);
    await worker.tickOnce(tenantId);
    const unconfirmed = new Map(
      issue.mock.calls.map(([i]) => [i.resolution.documentNumber, i.submissionUnconfirmed])
    );
    expect(unconfirmed.get(timedOut.documentNumber)).toBe(true);
    expect(unconfirmed.get(neverSent.documentNumber)).toBe(false);
  });

  it.each([
    ['AUTH_FAILED', 'contingency'],
    ['PROVIDER_REJECTED', 'rejected'],
  ] as const)('after %s a signed document ends as %s', async (kind, status) => {
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () =>
        makeStubAdapter({
          transmit: async () => {
            throw new FiscalProviderError(kind, { message: 'no' });
          },
        }),
    });
    const seeded = await seedSigned();
    await __withExpectedTestLogs(
      [{ level: 'warn', module: 'fiscal-outbox-worker', message: 'outbox row failed' }],
      async () => {
        expect((await worker.reconcileOnce(tenantId)).outcome).toBe('dead_letter');
      }
    );
    expect((await readBoth(seeded)).doc.status).toBe(status);
  });

  it('does not take a contingency number for a document that may have arrived', async () => {
    const now = () => Date.parse('2026-12-01T12:00:00.000Z');
    const breaker = new FiscalCircuitBreaker({ now });
    breaker.recordFailure(
      tenantId,
      'co-dian-direct',
      'ISSUER_NETWORK_UNAVAILABLE',
      now(),
      'issuer_outage'
    );
    const issue = vi.fn<FiscalAdapter['issue']>();
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ issue, transmit: vi.fn() }),
      circuitBreaker: breaker,
      now,
    });
    const doubtful = await seedQueuedDoc({
      lastError: {
        errorCode: 'PROVIDER_5XX',
        details: { providerCode: 'SUBMISSION_UNCONFIRMED' },
      },
    });
    await worker.tickOnce(tenantId);
    expect(issue).not.toHaveBeenCalled();
    expect((await readBoth(doubtful)).row.status).toBe('contingency');
  });

  it('a number DIAN already holds does not count as an outage', async () => {
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () =>
        makeStubAdapter({
          transmit: async () => {
            throw unavailable('DIAN_STATUS_UNCONFIRMED');
          },
        }),
    });
    const seeded = await seedSigned();
    await worker.reconcileOnce(tenantId);
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('closed');
    expect((await readBoth(seeded)).row.status).toBe('contingency');
  });

  it('starts the 48 hours when DIAN came back while the app was closed', async () => {
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({}),
    });
    const waiting = await seedSigned({ nextRetryAt: '2099-01-01T00:00:00.000Z', lastError: HELD });
    await seedQueuedDoc();
    await worker.tickOnce(tenantId);
    const { doc, row } = await readBoth(waiting);
    expect(doc.providerResponse).toMatchObject({ contingencyDeadlineBasis: 'service_restored' });
    expect(row.nextRetryAt).toBeNull();
  });

  it('a note outlives a long outage and leaves when DIAN is back', async () => {
    let clockMs = Date.parse('2026-12-01T10:00:00.000Z');
    let down = true;
    const issue = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => {
      if (down) throw unavailable('DIAN_HTTP_503', { contingencyCause: 'dian_outage' });
      return {
        cufe: `cufe-${input.resolution.consecutive}`,
        status: 'accepted',
        providerId: 'co-dian-direct',
        providerResponse: null,
        xmlRef: '<CreditNote/>',
      };
    });
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({ issue, transmit: vi.fn() }),
      now: () => clockMs,
    });
    const note = await seedQueuedDoc();
    for (let i = 0; i < 12; i++) {
      await worker.tickOnce(tenantId);
      clockMs += 31 * 60_000;
    }
    expect(issue).toHaveBeenCalledTimes(12);
    const waiting = await readBoth(note);
    expect(waiting.row).toMatchObject({ status: 'contingency', attempts: 0 });
    // Repeated failures space it out, so it cannot take every probe of the others.
    const lastAttempt = clockMs - 31 * 60_000;
    expect(Date.parse(waiting.row.nextRetryAt!) - lastAttempt).toBe(30 * 60_000);

    down = false;
    await worker.tickOnce(tenantId);
    expect((await readBoth(note)).doc.status).toBe('accepted');
  });

  it('keeps a sent document when asking for its status fails', async () => {
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () =>
        makeStubAdapter({
          fetchStatus: async () => {
            throw unavailable('DIAN_STATUS_UNREACHABLE');
          },
        }),
    });
    const sent = await seedQueuedDoc({ docStatus: 'sent', outboxStatus: 'awaiting_confirmation' });
    await worker.reconcileOnce(tenantId);
    const after = await readBoth(sent);
    expect(after.doc.status).toBe('sent');
    expect(after.row).toMatchObject({ status: 'awaiting_confirmation', attempts: 0 });
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('open');
  });

  it('a demo pack never turns its documents into accepted ones', async () => {
    const fetchStatus = vi.fn<FiscalAdapter['fetchStatus']>(async () => 'accepted');
    const stub = makeStubAdapter({
      fetchStatus,
      issue: async () => ({
        cufe: 'demo',
        status: 'sent',
        providerId: 'co-dian-direct',
        providerResponse: { transmitted: false },
        xmlRef: null,
      }),
    });
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => ({
        ...stub,
        capabilities: { ...stub.capabilities, transmits: false },
      }),
    });
    const fresh = await seedQueuedDoc();
    const old = await seedQueuedDoc({ docStatus: 'sent', outboxStatus: 'awaiting_confirmation' });
    await worker.tickOnce(tenantId);
    await worker.reconcileOnce(tenantId);
    for (const seeded of [fresh, old]) {
      const { doc, row } = await readBoth(seeded);
      expect([doc.status, row.status]).toEqual(['sent', 'accepted']);
    }
    expect(fetchStatus).not.toHaveBeenCalled();
  });

  it('a local defect of one document does not stop the others', async () => {
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () =>
        makeStubAdapter({
          issue: async () => {
            throw new Error('document without lines');
          },
        }),
    });
    const broken = await seedQueuedDoc();
    await __withExpectedTestLogs(
      [{ level: 'warn', module: 'fiscal-outbox-worker', message: 'outbox row failed' }],
      async () => {
        await worker.tickOnce(tenantId);
      }
    );
    expect((await readBoth(broken)).row).toMatchObject({ status: 'retrying', attempts: 1 });
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('closed');
  });

  it('the cause of an outage always belongs to its last reason', () => {
    const breaker = new FiscalCircuitBreaker({ now: () => 0 });
    breaker.recordFailure('t', 'p', 'ISSUER_NETWORK_UNAVAILABLE', 0, 'issuer_outage');
    breaker.recordFailure('t', 'p', 'SUBMISSION_UNCONFIRMED', 0);
    expect(breaker.check('t', 'p', 1)).toMatchObject({
      allowRequest: false,
      reason: 'SUBMISSION_UNCONFIRMED',
      cause: null,
    });
  });

  it('una falla fechada en el futuro permite un sondeo y no deja el circuito abierto', () => {
    const breaker = new FiscalCircuitBreaker({ cooldownMs: 60_000 });
    const day = 86_400_000;
    breaker.recordFailure('t', 'p', 'HTTP_503', day);
    expect(breaker.check('t', 'p', 1_000)).toMatchObject({ allowRequest: true, isProbe: true });
    // The failed probe starts a normal cooldown instead of keeping the later mark.
    expect(breaker.recordFailure('t', 'p', 'HTTP_503', 1_000)).toMatchObject({
      nextProbeAtIso: new Date(61_000).toISOString(),
    });
    expect(breaker.check('t', 'p', 60_999).allowRequest).toBe(false);
    expect(breaker.check('t', 'p', 61_000).allowRequest).toBe(true);
  });

  it('un reloj atrasado por error no adelanta el inicio de una caída abierta', () => {
    const breaker = new FiscalCircuitBreaker({ cooldownMs: 60_000 });
    const start = Date.UTC(2026, 11, 25, 15);
    breaker.recordFailure('t', 'p', 'HTTP_503', start);
    for (const nowMs of [start - 12 * 3_600_000, start + 3_600_000]) {
      expect(breaker.check('t', 'p', nowMs).allowRequest).toBe(true);
      expect(breaker.recordFailure('t', 'p', 'HTTP_503', nowMs).outageStartedAt).toBe(
        new Date(start).toISOString()
      );
    }
  });

  it('retryDocument toma el último intento aunque uno anterior tenga una fecha posterior', async () => {
    const db = getDatabase();
    const caller = appRouter.createCaller(
      makeFreshContextFactory({
        db,
        serverApp: server.app,
        tenantId,
        userId,
        email: userEmail,
        siteId,
        deviceId: 'dev-rec',
        defaultRole: 'admin',
      })()
    );
    const ahead = new Date(Date.now() + 86_400_000).toISOString();
    const { docId, outboxId } = await seedQueuedDoc({
      docStatus: 'contingency',
      outboxStatus: 'dead_letter',
    });
    db.update(fiscalOutbox)
      .set({ createdAt: ahead, updatedAt: ahead })
      .where(eq(fiscalOutbox.id, outboxId))
      .run();
    const first = db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId)).get()!;
    const nowIso = new Date().toISOString();
    db.insert(fiscalOutbox)
      .values({
        ...first,
        id: `${outboxId}-2`,
        status: 'contingency',
        nextRetryAt: ahead,
        createdAt: nowIso,
        updatedAt: nowIso,
      })
      .run();
    const reconcileSpy = vi
      .spyOn(getDefaultFiscalWorker()!, 'reconcileOnce')
      .mockResolvedValue({ processed: false });
    try {
      expect(await caller.reports.fiscal.retryDocument({ fiscalDocumentId: docId })).toMatchObject({
        rearmed: true,
        outboxRowId: `${outboxId}-2`,
      });
    } finally {
      reconcileSpy.mockRestore();
    }
  });

  it('overlapping ticks never sign two sales with the same contingency number', async () => {
    const db = getDatabase();
    const before = await db.select().from(tenants).where(eq(tenants.id, tenantId)).get();
    const breaker = new FiscalCircuitBreaker();
    breaker.recordFailure(
      tenantId,
      'co-dian-direct',
      'ISSUER_NETWORK_UNAVAILABLE',
      Date.now(),
      'issuer_outage'
    );
    const issue = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => {
      const next = (readCoFiscalSettings(input.tenantSettings).contingencyCurrentNumber ?? 0) + 1;
      await new Promise(resolve => setTimeout(resolve, 20));
      return {
        cufe: `cufe-cont-${next}`,
        status: 'contingency',
        providerId: 'co-dian-direct',
        providerResponse: {
          contingencyType: '03',
          contingencyCause: 'issuer_outage',
          contingencyDocumentNumber: `CONT${next}`,
          contingencyConsecutive: next,
        },
        xmlRef: '<Invoice/>',
      };
    });
    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue, transmit: vi.fn() }),
      circuitBreaker: breaker,
    });
    const sales = [await seedQueuedDoc(), await seedQueuedDoc()];
    const settings = { fiscal: { co: { contingencyCurrentNumber: 0 } } };
    await db.update(tenants).set({ settings }).where(eq(tenants.id, tenantId));
    for (const { outboxId } of sales) {
      const { payload } = (await db
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.id, outboxId))
        .get())!;
      const adapterInput = { ...(payload.adapterInput as object), tenantSettings: settings };
      await db
        .update(fiscalOutbox)
        .set({ payload: { ...payload, adapterInput } })
        .where(eq(fiscalOutbox.id, outboxId));
    }
    try {
      await Promise.all([worker.tickOnce(tenantId), worker.tickOnce(tenantId)]);
      const numbers = await Promise.all(
        sales.map(async s => (await readBoth(s)).doc.documentNumber)
      );
      expect(numbers.sort()).toEqual(['CONT1', 'CONT2']);
    } finally {
      await db.update(tenants).set({ settings: before!.settings }).where(eq(tenants.id, tenantId));
    }
  });

  it('a late answer never undoes an accepted document', async () => {
    let fail!: (error: Error) => void;
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () =>
        makeStubAdapter({
          transmit: () => new Promise((_, reject) => (fail = reject)),
        }),
    });
    const seeded = await seedSigned();
    await __withExpectedTestLogs(
      [{ level: 'warn', module: 'fiscal-outbox-worker', message: 'outbox row failed' }],
      async () => {
        const pending = worker.reconcileOnce(tenantId);
        await vi.waitFor(() => expect(fail).toBeTypeOf('function'));
        await getDatabase()
          .update(fiscalDocuments)
          .set({ status: 'accepted' })
          .where(eq(fiscalDocuments.id, seeded.docId));
        fail(new FiscalProviderError('AUTH_FAILED', { message: 'late' }));
        await pending;
      }
    );
    expect((await readBoth(seeded)).doc.status).toBe('accepted');
  });

  it('lifting an outage revives a signed document once, and only if nothing else is live', async () => {
    const db = getDatabase();
    const stranded = await seedSigned({ outboxStatus: 'dead_letter' });
    const live = await seedSigned();
    const retried = await seedSigned({ outboxStatus: 'dead_letter' });
    const later = '2099-01-01T00:00:00.000Z';
    const failing = await seedSigned({
      nextRetryAt: later,
      lastError: { errorCode: 'PROVIDER_5XX', details: { providerCode: 'DIAN_HTTP_500' } },
    });
    // The dead attempt is the newest one.
    await db
      .update(fiscalOutbox)
      .set({ createdAt: '2026-01-01T00:00:00.000Z' })
      .where(eq(fiscalOutbox.id, live.outboxId));
    await db
      .update(fiscalOutbox)
      .set({ fiscalDocumentId: retried.docId })
      .where(eq(fiscalOutbox.id, live.outboxId));

    db.transaction(tx => restoreContingencyDocuments(tx, tenantId, new Date().toISOString()));
    expect((await readBoth(stranded)).row.status).toBe('dead_letter');
    expect((await readBoth(failing)).row.nextRetryAt).toBe(later);
    db.transaction(tx =>
      restoreContingencyDocuments(tx, tenantId, new Date().toISOString(), { liftedByAdmin: true })
    );
    expect((await readBoth(stranded)).row.status).toBe('contingency');
    expect((await readBoth(retried)).row.status).toBe('dead_letter');
    expect((await readBoth(failing)).row.nextRetryAt).toBeNull();
  });

  it('levantar una caída revive el último intento, el mismo que toma retryDocument', async () => {
    const db = getDatabase();
    const { outboxId } = await seedSigned({ outboxStatus: 'dead_letter' });
    const first = db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId)).get()!;
    const latestId = `${outboxId}-2`;
    db.insert(fiscalOutbox)
      .values({ ...first, id: latestId })
      .run();
    // The first attempt was dated by a clock that was ahead.
    db.update(fiscalOutbox)
      .set({ createdAt: new Date(Date.now() + 86_400_000).toISOString() })
      .where(eq(fiscalOutbox.id, outboxId))
      .run();
    db.transaction(tx =>
      restoreContingencyDocuments(tx, tenantId, new Date().toISOString(), { liftedByAdmin: true })
    );
    const status = (id: string) =>
      db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, id)).get()!.status;
    expect([status(outboxId), status(latestId)]).toEqual(['dead_letter', 'contingency']);
  });

  it('stores the number that went out when a rejected type 03 is issued again', async () => {
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => makeStubAdapter({}),
    });
    const seeded = await seedQueuedDoc();
    await getDatabase()
      .update(fiscalDocuments)
      .set({ documentNumber: 'CONT77', consecutive: 77 })
      .where(eq(fiscalDocuments.id, seeded.docId));
    await worker.tickOnce(tenantId);
    expect((await readBoth(seeded)).doc).toMatchObject({
      status: 'accepted',
      documentNumber: seeded.documentNumber,
    });
  });

  it('never issues a document again under another provider', async () => {
    const issue = vi.fn<FiscalAdapter['issue']>();
    const worker = createFiscalWorker({
      db: getDatabase(),
      resolveAdapter: () => ({ ...makeStubAdapter({ issue }), providerId: 'mock-co' }),
    });
    const signed = await seedSigned();
    const sent = await seedQueuedDoc({ docStatus: 'sent', outboxStatus: 'awaiting_confirmation' });
    await worker.reconcileOnce(tenantId);
    await worker.reconcileOnce(tenantId);
    expect(issue).not.toHaveBeenCalled();
    expect((await readBoth(signed)).doc.status).toBe('contingency');
    expect((await readBoth(sent)).doc.status).toBe('sent');
  });

  it('a declared outage makes a note wait without spending its attempts', async () => {
    const db = getDatabase();
    const before = await db.select().from(tenants).where(eq(tenants.id, tenantId)).get();
    await db
      .update(tenants)
      .set({ settings: { fiscal: { co: { dianOutageDeclared: true } } } })
      .where(eq(tenants.id, tenantId));
    try {
      const worker = createFiscalWorker({
        db,
        resolveAdapter: () =>
          makeStubAdapter({
            issue: async () => {
              throw unavailable('DIAN_OUTAGE_DECLARED', { contingencyCause: 'dian_outage' });
            },
            transmit: vi.fn(),
          }),
      });
      const note = await seedQueuedDoc();
      await worker.tickOnce(tenantId);
      const { doc, row } = await readBoth(note);
      expect(doc.status).toBe('contingency');
      expect(row).toMatchObject({ status: 'contingency', attempts: 0 });
      expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('closed');
    } finally {
      await db.update(tenants).set({ settings: before!.settings }).where(eq(tenants.id, tenantId));
    }
  });

  it('treats an attempt cut by a crash as possibly sent, and warns once per deadline', async () => {
    const issue = vi.fn<FiscalAdapter['issue']>().mockImplementation(async input => ({
      cufe: `cufe-${input.resolution.consecutive}`,
      status: 'accepted',
      providerId: 'co-dian-direct',
      providerResponse: null,
      xmlRef: '<Invoice/>',
    }));
    const log = { info: vi.fn(), warn: vi.fn(), debug: vi.fn(), error: vi.fn() };
    const crashed = await seedQueuedDoc();
    await getDatabase()
      .update(fiscalOutbox)
      .set({ status: 'submitting', claimToken: 'dead', lockedAt: '2026-01-01T00:00:00.000Z' })
      .where(eq(fiscalOutbox.id, crashed.outboxId));
    const urgent = await seedSigned({
      nextRetryAt: '2099-01-01T00:00:00.000Z',
      providerResponse: {
        ...SIGNED_IN_OUTAGE,
        serviceRestoredAt: '2026-12-01T10:00:00.000Z',
        contingencyDeadlineAt: new Date(Date.now() + 60 * 60_000).toISOString(),
      },
    });
    const worker = createFiscalWorker({
      db: getDatabase(),
      tenantIdsProvider: async () => [tenantId],
      resolveAdapter: () => makeStubAdapter({ issue }),
      intervalMs: 10,
      log: log as never,
    });
    worker.start();
    const ticked = vi.fn();
    await vi.waitFor(() => {
      ticked();
      expect(issue).toHaveBeenCalledTimes(1);
      expect(ticked.mock.calls.length).toBeGreaterThan(3);
    });
    await worker.stop();

    expect(issue.mock.calls[0]![0].submissionUnconfirmed).toBe(true);
    expect(log.warn.mock.calls.filter(([, text]) => /deadline/.test(String(text)))).toEqual([
      [
        expect.objectContaining({ fiscalDocumentId: urgent.docId }),
        'fiscal contingency deadline approaching',
      ],
    ]);
  });
});
