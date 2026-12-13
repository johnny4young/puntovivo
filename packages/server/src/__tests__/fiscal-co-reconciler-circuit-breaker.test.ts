/**
 * Reconciler, contingency retransmission, circuit breaker, retryDocument & cash-close tests (#662).
 */
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { eq, sql } from 'drizzle-orm';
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
  type FiscalOutageEvent,
  type FiscalOutboxPayload,
} from '../services/fiscal/fiscal-worker.js';
import { FiscalCircuitBreaker } from '../services/fiscal/circuit-breaker.js';
import type {
  FiscalAdapter,
  FiscalAdapterIssueInput,
  FiscalAdapterIssueResult,
} from '../services/fiscal/adapter.js';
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
    issueTime: '10:00:00-05:00',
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

describe('DIAN reconciler, contingency retransmission, circuit breaker & retryDocument (#662)', () => {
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

    resolutionId = `res-662-${nanoid(6)}`;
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
  }) {
    const db = getDatabase();
    const consecutive = ++consecutiveSeq;
    const docId = `doc-662-${nanoid(6)}`;
    const outboxId = `ob-662-${nanoid(6)}`;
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
      payload: payload as unknown as Record<string, unknown>,
    });

    return { docId, outboxId, cufe, documentNumber: adapterInput.resolution.documentNumber };
  }

  function makeStubAdapter(impl: {
    issue?: FiscalAdapter['issue'];
    fetchStatus?: FiscalAdapter['fetchStatus'];
  }): FiscalAdapter {
    return {
      providerId: 'co-dian-direct',
      countryCode: 'CO',
      maturity: 'certified',
      capabilities: { supportsVoid: true, supportsDebitNote: true, supportsFetchStatus: true },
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
    const outageEvents: FiscalOutageEvent[] = [];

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
      onOutageEvent: e => outageEvents.push(e),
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
    expect(outageEvents.map(e => e.kind)).toEqual(['outage_started']);

    // 2. Advance past cooldown -> reconciler retransmits and settles to accepted, closing circuit.
    clockMs += 31_000;
    const r2 = await worker.reconcileOnce(tenantId);
    expect(r2.outcome).toBe('completed');

    const [doc2] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId));
    const [ob2] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    expect(doc2?.status).toBe('accepted');
    expect(ob2?.status).toBe('accepted');
    expect(worker.getCircuitSnapshot(tenantId, 'co-dian-direct').state).toBe('closed');
    expect(outageEvents.map(e => e.kind)).toEqual(['outage_started', 'outage_ended']);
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
    expect(poll1.outcome).toBe('deferred');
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
    expect((doc2?.providerResponse as Record<string, unknown>)?.circuitShortCircuited).toBe(true);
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

  it('retryDocument rearms sent and contingency documents including legacy accepted outbox rows', async () => {
    const db = getDatabase();
    const fresh = makeFreshContextFactory({
      db,
      serverApp: server.app,
      tenantId,
      userId,
      email: userEmail,
      siteId,
      deviceId: 'dev-662',
      defaultRole: 'admin',
    });
    const caller = appRouter.createCaller(fresh());

    const legacySent = await seedQueuedDoc({
      docStatus: 'sent',
      outboxStatus: 'accepted',
      nextRetryAt: null,
    });
    const legacyCont = await seedQueuedDoc({
      docStatus: 'contingency',
      outboxStatus: 'accepted',
      nextRetryAt: null,
    });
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
      // Legacy stranded sent row transitions accepted -> awaiting_confirmation.
      const rSent = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: legacySent.docId,
      });
      expect(rSent.rearmed).toBe(true);
      const [obSent] = await db
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.id, legacySent.outboxId));
      expect(obSent?.status).toBe('awaiting_confirmation');

      // Legacy stranded contingency row transitions accepted -> contingency.
      const rCont = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: legacyCont.docId,
      });
      expect(rCont.rearmed).toBe(true);
      const [obCont] = await db
        .select()
        .from(fiscalOutbox)
        .where(eq(fiscalOutbox.id, legacyCont.outboxId));
      expect(obCont?.status).toBe('contingency');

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

      // Truly accepted document remains a safe no-op.
      const rAcc = await caller.reports.fiscal.retryDocument({
        fiscalDocumentId: acceptedDoc.docId,
      });
      expect(rAcc.rearmed).toBe(false);
      expect(tickSpy.mock.calls.length + reconcileSpy.mock.calls.length).toBe(4);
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

  it('preserves original contingencyStartedAt and contingencyDeadlineAt across repeated contingency failures', async () => {
    const db = getDatabase();
    let clockMs = Date.parse('2026-12-01T10:00:00.000Z');

    const issueSpy = vi.fn<FiscalAdapter['issue']>().mockImplementation(async () => ({
      cufe: 'cufe-cont-preserve',
      status: 'contingency',
      providerId: 'co-dian-direct',
      providerResponse: {
        transmitted: false,
        contingencyReason: 'DIAN_HTTP_503',
        contingencyStartedAt: new Date(clockMs).toISOString(),
        contingencyDeadlineAt: new Date(clockMs + 48 * 60 * 60 * 1000).toISOString(),
      },
      xmlRef: '<Invoice>contingency</Invoice>',
    }));

    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue: issueSpy }),
      circuitCooldownMs: 30_000,
      now: () => clockMs,
    });
    const { docId } = await seedQueuedDoc();

    // First failure at 10:00 sets original deadline 2026-12-03T10:00:00.000Z.
    await worker.tickOnce(tenantId);
    // Advance 2 hours and retry — second failure MUST NOT slide the deadline to 12:00.
    clockMs += 2 * 60 * 60 * 1000;
    await worker.reconcileOnce(tenantId);

    const [doc] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId));
    const resp = doc?.providerResponse as Record<string, unknown>;
    expect(resp?.contingencyStartedAt).toBe('2026-12-01T10:00:00.000Z');
    expect(resp?.contingencyDeadlineAt).toBe('2026-12-03T10:00:00.000Z');
  });

  it('checks fetchStatus before re-issuing an already-transmitted contingency document to avoid duplicate rejection', async () => {
    const db = getDatabase();
    const issueSpy = vi.fn<FiscalAdapter['issue']>();
    const fetchStatusSpy = vi.fn<FiscalAdapter['fetchStatus']>().mockResolvedValueOnce('accepted');

    const worker = createFiscalWorker({
      db,
      resolveAdapter: () => makeStubAdapter({ issue: issueSpy, fetchStatus: fetchStatusSpy }),
    });

    const { docId, outboxId } = await seedQueuedDoc({
      docStatus: 'contingency',
      outboxStatus: 'contingency',
      cufe: 'real-cufe-already-processed-by-dian',
      providerResponse: {
        transmitted: true,
        contingencyDeadlineAt: '2026-12-03T10:00:00.000Z',
      },
      nextRetryAt: null,
    });

    const r = await worker.reconcileOnce(tenantId);
    expect(r.outcome).toBe('completed');
    expect(fetchStatusSpy).toHaveBeenCalledTimes(1);
    expect(issueSpy).not.toHaveBeenCalled();

    const [doc] = await db.select().from(fiscalDocuments).where(eq(fiscalDocuments.id, docId));
    const [ob] = await db.select().from(fiscalOutbox).where(eq(fiscalOutbox.id, outboxId));
    expect(doc?.status).toBe('accepted');
    expect(ob?.status).toBe('accepted');
  });

  it('migration 0125 revives only the latest accepted outbox row for sent/contingency docs and keeps foreign keys intact', async () => {
    const db = getDatabase();
    const migrationSql = readFileSync(
      resolve(process.cwd(), 'src/db/migrations/0125_reconcile_fiscal_outbox_pending_states.sql'),
      'utf8'
    );

    const sentDoc = await seedQueuedDoc({ docStatus: 'sent', outboxStatus: 'accepted' });
    const contDoc = await seedQueuedDoc({ docStatus: 'contingency', outboxStatus: 'accepted' });
    const accDoc = await seedQueuedDoc({ docStatus: 'accepted', outboxStatus: 'accepted' });

    const statements = migrationSql
      .split('--> statement-breakpoint')
      .map(s => s.trim())
      .filter(Boolean);
    for (const stmt of statements) {
      await db.run(sql.raw(stmt));
    }

    const [obSent] = await db
      .select()
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.id, sentDoc.outboxId));
    const [obCont] = await db
      .select()
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.id, contDoc.outboxId));
    const [obAcc] = await db
      .select()
      .from(fiscalOutbox)
      .where(eq(fiscalOutbox.id, accDoc.outboxId));
    expect(obSent?.status).toBe('awaiting_confirmation');
    expect(obSent?.attempts).toBe(0);
    expect(obCont?.status).toBe('contingency');
    expect(obCont?.attempts).toBe(0);
    expect(obAcc?.status).toBe('accepted');

    // Re-running migration is a safe idempotent no-op and passes PRAGMA foreign_key_check.
    for (const stmt of statements) {
      await db.run(sql.raw(stmt));
    }
    const fkViolations = await db.all(sql`PRAGMA foreign_key_check`);
    expect(fkViolations).toEqual([]);
  });
});
