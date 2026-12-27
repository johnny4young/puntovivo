/**
 * Fiscal reports sub-router (`reports.fiscal.*`).
 *
 * Read-only admin surface for the Fiscal Documents page. Lists emitted
 * `fiscal_documents` and looks a single row up by CUFE. Returns the
 * frozen buyer + header + line snapshots directly — NEVER joins
 * `customers` or `products`.
 *
 * ---
 * **ARCHITECTURAL INVARIANT (enforced by `architectural-lint.test.ts`)**:
 *
 * This file and anything under `trpc/routers/reports/` MUST NOT
 * import from `customers` or `products`. The whole point of the
 * buyer / product snapshot columns on `fiscal_documents` +
 * `fiscal_document_items` is that the fiscal surface is immune to
 * post-emission mutations of the source rows. A join would silently
 * re-introduce that coupling; the lint test fails the build if any
 * routers/reports file names those two identifiers in its import
 * list.
 * ---
 *
 * Response shapes are minimal and stable — the admin UI renders them
 * directly without mapping. Adding a column means widening this shape
 * AND the table/UI; do not use `select()` (unbounded spread) here.
 *
 * @module trpc/routers/reports/fiscal
 */

import { and, asc, count, desc, eq, gte, inArray, isNull, lte, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import { router } from '../../init.js';
import { adminProcedure, managerOrAdminProcedure } from '../../middleware/roles.js';
import { assertPairedDeviceRecordSite } from '../../middleware/tenantSite.js';
import {
  fiscalDocumentItems,
  fiscalDocumentItemTaxComponents,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalNumberingResolutions,
  fiscalOutbox,
  cashSessions,
  purchases,
  sales,
  tenants,
} from '../../../db/schema.js';
import {
  getFiscalDocumentByCufeInput,
  getFiscalXmlInput,
  listFiscalEmissionIntentsInput,
  listFiscalDocumentsInput,
  retryFiscalEmissionIntentInput,
  retryFiscalDocumentInput,
} from '../../schemas/fiscal.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import { roundMoney } from '../../../lib/money.js';
import { describeFiscalProvider } from '../../../services/fiscal/registry.js';
import type { FiscalAdapterMaturity } from '../../../services/fiscal/adapter.js';
import { getDefaultFiscalWorker } from '../../../services/fiscal/fiscal-worker.js';
import {
  contingencyResolutionNumber,
  ordinaryDocumentNumber,
} from '../../../services/fiscal/ordinary-number.js';
import {
  rearmClockSkewBlockedIntents,
  refreshBlockedIntentIssuerContract,
} from '../../../services/fiscal/orchestrator.js';
import { resolveTenantLocale } from '../../../services/tenant-locale.js';

/**
 * resolve a stored `providerId` to its pack maturity so the
 * document views label demo/draft documents honestly. An unknown / null
 * provider id defaults to `mock` (most conservative — never reads as
 * production).
 */
function maturityForProvider(providerId: string | null | undefined): FiscalAdapterMaturity {
  if (!providerId) return 'mock';
  return describeFiscalProvider(providerId)?.maturity ?? 'mock';
}
import {
  buildFiscalXmlFilename,
  FISCAL_XML_MIME_ISO_8859_1,
  FISCAL_XML_MIME_UTF8,
  type ServerExportEnvelope,
} from '../../../services/exports/envelope.js';
import { computeDianContingencyDeadline } from '../../../services/fiscal/packs/co/dian-adapter.js';
import { writeAuditLog } from '../../../services/audit-logs.js';

export interface FiscalContingencySummary {
  /** `legacy_08` marks rows labelled before causes were recorded. */
  typeCode: '03' | '04' | '08' | 'legacy_08';
  cause: 'issuer_outage' | 'dian_outage' | 'unknown';
  startedAt: string;
  serviceRestoredAt: string | null;
  deadlineAt: string | null;
  isExpired: boolean;
}

/** Contingency data of a signed document; null when it is only waiting for a retry. */
export function parseContingencySummary(
  status: string,
  emittedAt: string,
  providerResponse: unknown
): FiscalContingencySummary | null {
  const signed = (providerResponse ?? {}) as Record<string, unknown>;
  const readText = (value: unknown) => (typeof value === 'string' && value ? value : null);
  const rawType = signed.contingencyType;
  if (rawType !== '03' && rawType !== '04' && rawType !== '08') return null;

  const cause =
    signed.contingencyCause === 'issuer_outage' || signed.contingencyCause === 'dian_outage'
      ? signed.contingencyCause
      : 'unknown';
  const startedAt = readText(signed.contingencyStartedAt) ?? emittedAt;
  const serviceRestoredAt = readText(signed.serviceRestoredAt);
  const { deadlineAtIso: deadlineAt } = computeDianContingencyDeadline(
    startedAt,
    serviceRestoredAt
  );
  return {
    typeCode: rawType === '08' && cause === 'unknown' ? 'legacy_08' : rawType,
    cause,
    startedAt,
    serviceRestoredAt,
    deadlineAt,
    // The legal clock only runs once the service is back.
    isExpired:
      status === 'contingency' &&
      serviceRestoredAt !== null &&
      deadlineAt !== null &&
      Date.parse(deadlineAt) < Date.now(),
  };
}

const UNRESOLVED_FISCAL_INTENT_STATUSES = [
  'queued',
  'materializing',
  'blocked',
  'retrying',
  'dead_letter',
] as const;

function safeFiscalIntentReason(lastError: unknown): string | null {
  if (typeof lastError !== 'object' || lastError === null || Array.isArray(lastError)) return null;
  const value = lastError as Record<string, unknown>;
  if (typeof value.reason === 'string') return value.reason.slice(0, 120);
  if (typeof value.code === 'string') return value.code.slice(0, 120);
  return null;
}

/** Shape returned by `reports.fiscal.list` — one row per fiscal document. */
const LIST_SELECT_COLUMNS = {
  id: fiscalDocuments.id,
  source: fiscalDocuments.source,
  sourceId: fiscalDocuments.sourceId,
  purchaseId: fiscalDocuments.purchaseId,
  kind: fiscalDocuments.kind,
  documentNumber: fiscalDocuments.documentNumber,
  ordinaryDocumentNumber,
  consecutive: fiscalDocuments.consecutive,
  cufe: fiscalDocuments.cufe,
  status: fiscalDocuments.status,
  buyerTaxId: fiscalDocuments.buyerTaxId,
  buyerTaxIdTypeCode: fiscalDocuments.buyerTaxIdTypeCode,
  buyerName: fiscalDocuments.buyerName,
  subtotal: fiscalDocuments.subtotal,
  taxAmount: fiscalDocuments.taxAmount,
  totalAmount: fiscalDocuments.totalAmount,
  currencyCode: fiscalDocuments.currencyCode,
  emittedAt: fiscalDocuments.emittedAt,
  providerId: fiscalDocuments.providerId,
  providerResponse: fiscalDocuments.providerResponse,
  retries: fiscalDocuments.retries,
  resolutionNumber: sql<string>`CASE WHEN ${ordinaryDocumentNumber} IS NULL
    THEN ${fiscalNumberingResolutions.resolutionNumber}
    ELSE COALESCE(${contingencyResolutionNumber}, ${fiscalNumberingResolutions.resolutionNumber}) END`,
  // : presence-only flag (boolean) so the list UI knows
  // whether to surface the "Ver XML" affordance per row. The XML
  // body is fetched lazily via `reports.fiscal.getXml` to avoid
  // shipping ~10kb per row through the list query.
  xmlRef: sql<boolean>`${fiscalDocuments.xmlRef} IS NOT NULL`,
} as const;

export const fiscalReportsRouter = router({
  /**
   * List durable fiscal obligations that have not materialized a document.
   * This queue is separate from `list`: there is intentionally no synthetic
   * document number or CUFE before numbering commits.
   */
  listIntents: managerOrAdminProcedure
    .input(listFiscalEmissionIntentsInput)
    .query(async ({ ctx, input }) => {
      const statuses = input.status ? [input.status] : [...UNRESOLVED_FISCAL_INTENT_STATUSES];
      const conditions = [
        eq(fiscalEmissionIntents.tenantId, ctx.tenantId),
        inArray(fiscalEmissionIntents.status, statuses),
        ...(ctx.pairedSiteId
          ? [or(eq(cashSessions.siteId, ctx.pairedSiteId), eq(purchases.siteId, ctx.pairedSiteId))!]
          : []),
      ];
      const baseFrom = ctx.db
        .select({
          id: fiscalEmissionIntents.id,
          source: fiscalEmissionIntents.source,
          sourceId: fiscalEmissionIntents.sourceId,
          saleId: fiscalEmissionIntents.saleId,
          saleNumber: sales.saleNumber,
          purchaseId: fiscalEmissionIntents.purchaseId,
          purchaseNumber: purchases.purchaseNumber,
          kind: fiscalEmissionIntents.kind,
          status: fiscalEmissionIntents.status,
          attempts: fiscalEmissionIntents.attempts,
          lastError: fiscalEmissionIntents.lastError,
          createdAt: fiscalEmissionIntents.createdAt,
          updatedAt: fiscalEmissionIntents.updatedAt,
        })
        .from(fiscalEmissionIntents)
        .leftJoin(
          sales,
          and(
            eq(sales.id, fiscalEmissionIntents.saleId),
            eq(sales.tenantId, fiscalEmissionIntents.tenantId)
          )
        )
        .leftJoin(
          purchases,
          and(
            eq(purchases.id, fiscalEmissionIntents.purchaseId),
            eq(purchases.tenantId, fiscalEmissionIntents.tenantId)
          )
        );
      const rows = (
        ctx.pairedSiteId
          ? baseFrom.leftJoin(
              cashSessions,
              and(eq(sales.cashSessionId, cashSessions.id), eq(cashSessions.tenantId, ctx.tenantId))
            )
          : baseFrom
      )
        .where(and(...conditions))
        .orderBy(desc(fiscalEmissionIntents.createdAt), desc(fiscalEmissionIntents.id))
        .limit(input.limit)
        .offset(input.offset)
        .all();
      const totalQuery = ctx.db.select({ total: count() }).from(fiscalEmissionIntents);
      const totalRow = (
        ctx.pairedSiteId
          ? totalQuery
              .leftJoin(
                sales,
                and(
                  eq(sales.id, fiscalEmissionIntents.saleId),
                  eq(sales.tenantId, fiscalEmissionIntents.tenantId)
                )
              )
              .leftJoin(
                cashSessions,
                and(
                  eq(sales.cashSessionId, cashSessions.id),
                  eq(cashSessions.tenantId, ctx.tenantId)
                )
              )
              .leftJoin(
                purchases,
                and(
                  eq(purchases.id, fiscalEmissionIntents.purchaseId),
                  eq(purchases.tenantId, fiscalEmissionIntents.tenantId)
                )
              )
          : totalQuery
      )
        .where(and(...conditions))
        .get();
      return {
        items: rows.map(({ lastError, ...row }) => ({
          ...row,
          reason: safeFiscalIntentReason(lastError),
        })),
        total: totalRow?.total ?? 0,
        limit: input.limit,
        offset: input.offset,
      };
    }),

  /**
   * Paged list of fiscal documents for the admin Fiscal Documents page
   * and the Operations Center Fiscal Health panel.
   * Tenant-scoped via `ctx.tenantId`. Optional filters: kind, status,
   * source, date range.
   *
   * Read-only — manager + admin gated. The retry mutation
   * (`retryDocument` below) stays admin-only because it advances
   * fiscal document state.
   */
  list: managerOrAdminProcedure.input(listFiscalDocumentsInput).query(async ({ ctx, input }) => {
    const conditions = [eq(fiscalDocuments.tenantId, ctx.tenantId)];
    if (input.kind) conditions.push(eq(fiscalDocuments.kind, input.kind));
    if (input.status) conditions.push(eq(fiscalDocuments.status, input.status));
    if (input.source) conditions.push(eq(fiscalDocuments.source, input.source));
    if (input.fromDate) conditions.push(gte(fiscalDocuments.emittedAt, input.fromDate));
    if (input.toDate) conditions.push(lte(fiscalDocuments.emittedAt, input.toDate));
    if (ctx.pairedSiteId) {
      conditions.push(eq(fiscalNumberingResolutions.siteId, ctx.pairedSiteId));
    }

    const rows = await ctx.db
      .select({
        ...LIST_SELECT_COLUMNS,
        providerResponse: fiscalDocuments.providerResponse,
      })
      .from(fiscalDocuments)
      .innerJoin(
        fiscalNumberingResolutions,
        and(
          eq(fiscalNumberingResolutions.id, fiscalDocuments.resolutionId),
          eq(fiscalNumberingResolutions.tenantId, ctx.tenantId)
        )
      )
      .where(and(...conditions))
      .orderBy(desc(fiscalDocuments.emittedAt))
      .limit(input.limit)
      .offset(input.offset)
      .all();
    // derive pack maturity per row from the stored providerId
    // so the list never presents a mock/draft document as production.
    const items = rows.map(({ providerResponse, ...row }) => ({
      ...row,
      maturity: maturityForProvider(row.providerId),
      contingency: parseContingencySummary(row.status, row.emittedAt, providerResponse),
    }));
    const totalRow = await ctx.db
      .select({ total: count() })
      .from(fiscalDocuments)
      .innerJoin(
        fiscalNumberingResolutions,
        and(
          eq(fiscalNumberingResolutions.id, fiscalDocuments.resolutionId),
          eq(fiscalNumberingResolutions.tenantId, ctx.tenantId)
        )
      )
      .where(and(...conditions))
      .get();

    return {
      items,
      total: totalRow?.total ?? 0,
      limit: input.limit,
      offset: input.offset,
    };
  }),

  /**
   * Lazy fetch of the stored XML body for a single fiscal
   * document. Returns the canonical `ServerExportEnvelope` (data +
   * filename + mimeType) so the renderer can wrap it in a Blob and
   * trigger the download without re-implementing the URL+anchor
   * dance. Audit row `fiscal.xml.downloaded` is written before the
   * response so the trail is intact even if the network drops the
   * payload mid-transit.
   *
   * Tenant-scoped via `ctx.tenantId`. Cross-tenant access collapses
   * to `FISCAL_DOCUMENT_NOT_FOUND` so the row's existence never
   * leaks. `xmlRef IS NULL` (no signed XML or explicit local draft attached)
   * also collapses to the same error — the operator simply gets
   * the same "no XML available" feedback regardless of whether the
   * document is missing or just unsigned.
   *
   * Manager + admin gated. The action is read-only on durable
   * data but emits an audit row, so the role floor matches the
   * other audited fiscal procedures.
   */
  getXml: managerOrAdminProcedure
    .input(getFiscalXmlInput)
    .query(async ({ ctx, input }): Promise<ServerExportEnvelope> => {
      const row = await ctx.db
        .select({
          id: fiscalDocuments.id,
          documentNumber: fiscalDocuments.documentNumber,
          cufe: fiscalDocuments.cufe,
          xmlRef: fiscalDocuments.xmlRef,
          localeCode: fiscalDocuments.localeCode,
          siteId: fiscalNumberingResolutions.siteId,
        })
        .from(fiscalDocuments)
        .leftJoin(
          fiscalNumberingResolutions,
          and(
            eq(fiscalNumberingResolutions.id, fiscalDocuments.resolutionId),
            eq(fiscalNumberingResolutions.tenantId, ctx.tenantId)
          )
        )
        .where(
          and(eq(fiscalDocuments.tenantId, ctx.tenantId), eq(fiscalDocuments.id, input.documentId))
        )
        .get();

      if (!row || !row.xmlRef) {
        throwServerError({
          trpcCode: 'NOT_FOUND',
          errorCode: 'FISCAL_DOCUMENT_NOT_FOUND',
          message: 'Fiscal document XML not available',
        });
      }
      assertPairedDeviceRecordSite(ctx, row.siteId);

      // `localeCode` is `es-CO`, `es-MX`, `es-CL`, etc. Extract the
      // 2-letter country tag (mirrors the helper used in
      // `sale-read.ts:296`).
      const countryMatch = row.localeCode?.match(/-([A-Za-z]{2})(?:-|$)/);
      const countryCode = countryMatch?.[1]?.toLowerCase() ?? 'xx';

      const filename = buildFiscalXmlFilename({
        countryCode,
        documentNumber: row.documentNumber,
        documentId: row.id,
      });

      // Chile's DTE10 pins ISO-8859-1 in its XML preamble; every other
      // pack we ship today (CO, MX) emits UTF-8. Honor the encoding so
      // the Blob the renderer builds matches the declared charset.
      const mimeType = countryCode === 'cl' ? FISCAL_XML_MIME_ISO_8859_1 : FISCAL_XML_MIME_UTF8;

      const xmlByteSize = Buffer.byteLength(row.xmlRef, countryCode === 'cl' ? 'latin1' : 'utf8');

      // The hash chain requires the head read + writes to share one tx.
      ctx.db.transaction(tx =>
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user!.id,
          action: 'fiscal.xml.downloaded',
          resourceType: 'fiscal_document',
          resourceId: row.id,
          metadata: {
            cufe: row.cufe,
            documentNumber: row.documentNumber,
            countryCode,
            byteSize: xmlByteSize,
          },
        })
      );

      return {
        data: row.xmlRef,
        filename,
        mimeType,
      };
    }),

  /**
   * Look up a single fiscal document by CUFE (useful for deep-links
   * from receipts, audit logs, or the contingency queue). Returns the
   * header + all lines. Tenant-scoped.
   */
  getByCufe: adminProcedure.input(getFiscalDocumentByCufeInput).query(async ({ ctx, input }) => {
    const header = await ctx.db
      .select({
        ...LIST_SELECT_COLUMNS,
        siteId: fiscalNumberingResolutions.siteId,
      })
      .from(fiscalDocuments)
      .innerJoin(
        fiscalNumberingResolutions,
        and(
          eq(fiscalNumberingResolutions.id, fiscalDocuments.resolutionId),
          eq(fiscalNumberingResolutions.tenantId, ctx.tenantId)
        )
      )
      .where(and(eq(fiscalDocuments.tenantId, ctx.tenantId), eq(fiscalDocuments.cufe, input.cufe)))
      .get();
    if (!header) {
      throwServerError({
        trpcCode: 'NOT_FOUND',
        errorCode: 'FISCAL_DOCUMENT_NOT_FOUND',
        message: 'Fiscal document not found',
      });
    }
    const { siteId: headerSiteId, providerResponse, ...headerPublic } = header;
    assertPairedDeviceRecordSite(ctx, headerSiteId);

    const lines = await ctx.db
      .select({
        id: fiscalDocumentItems.id,
        lineNumber: fiscalDocumentItems.lineNumber,
        productName: fiscalDocumentItems.productName,
        productSku: fiscalDocumentItems.productSku,
        unitMeasureCode: fiscalDocumentItems.unitMeasureCode,
        quantity: fiscalDocumentItems.quantity,
        unitPrice: fiscalDocumentItems.unitPrice,
        discountAmount: fiscalDocumentItems.discountAmount,
        taxRate: fiscalDocumentItems.taxRate,
        taxAmount: fiscalDocumentItems.taxAmount,
        taxCategoryCode: fiscalDocumentItems.taxCategoryCode,
        lineTotal: fiscalDocumentItems.lineTotal,
      })
      .from(fiscalDocumentItems)
      .where(eq(fiscalDocumentItems.fiscalDocumentId, header.id))
      .orderBy(asc(fiscalDocumentItems.lineNumber))
      .all();
    const componentRows =
      lines.length === 0
        ? []
        : await ctx.db
            .select({
              fiscalDocumentItemId: fiscalDocumentItemTaxComponents.fiscalDocumentItemId,
              componentKey: fiscalDocumentItemTaxComponents.componentKey,
              taxKind: fiscalDocumentItemTaxComponents.taxKind,
              taxCategoryCode: fiscalDocumentItemTaxComponents.taxCategoryCode,
              taxRate: fiscalDocumentItemTaxComponents.taxRate,
              taxableAmount: fiscalDocumentItemTaxComponents.taxableAmount,
              taxAmount: fiscalDocumentItemTaxComponents.taxAmount,
              position: fiscalDocumentItemTaxComponents.position,
            })
            .from(fiscalDocumentItemTaxComponents)
            .where(
              and(
                eq(fiscalDocumentItemTaxComponents.tenantId, ctx.tenantId),
                inArray(
                  fiscalDocumentItemTaxComponents.fiscalDocumentItemId,
                  lines.map(line => line.id)
                )
              )
            )
            .orderBy(
              fiscalDocumentItemTaxComponents.fiscalDocumentItemId,
              fiscalDocumentItemTaxComponents.position
            )
            .all();
    const componentsByLine = new Map<string, typeof componentRows>();
    for (const component of componentRows) {
      const group = componentsByLine.get(component.fiscalDocumentItemId) ?? [];
      group.push(component);
      componentsByLine.set(component.fiscalDocumentItemId, group);
    }

    return {
      header: {
        ...headerPublic,
        maturity: maturityForProvider(headerPublic.providerId),
        contingency: parseContingencySummary(
          headerPublic.status,
          headerPublic.emittedAt,
          providerResponse
        ),
      },
      lines: lines.map(line => ({
        ...line,
        taxComponents: componentsByLine.get(line.id) ?? [
          {
            fiscalDocumentItemId: line.id,
            componentKey: `legacy:${line.taxCategoryCode}:${Number(line.taxRate).toFixed(6)}`,
            taxKind: line.taxCategoryCode === '04' ? ('inc' as const) : ('iva' as const),
            taxCategoryCode: line.taxCategoryCode,
            taxRate: line.taxRate,
            taxableAmount: roundMoney(line.lineTotal - line.taxAmount),
            taxAmount: line.taxAmount,
            position: 0,
          },
        ],
      })),
    };
  }),

  /**
   * Operator-driven manual recovery for a stuck fiscal
   * document. Three behaviors depending on the outbox row state:
   *
   * - retrying / contingency: re-arm by clearing `next_retry_at`
   * so the next worker tick claims it immediately. Returns
   * `{ rearmed: true }`.
   * - dead_letter / rejected: enqueue a fresh outbox row carrying
   * the same payload, reset `fiscal_documents.status` to
   * `pending` so the close-shift gate sees it again. Returns
   * `{ rearmed: false, requeuedAs }`.
   * - queued / submitting / accepted: no-op. Returns
   * `{ rearmed: false }`.
   *
   * After the DB write, the procedure fires a `tickOnce` on the
   * default fiscal worker so the operator does not wait for the
   * next periodic tick.
   *
   * Admin-only. Tenant-scoped via `ctx.tenantId`.
   */
  retryDocument: adminProcedure.input(retryFiscalDocumentInput).mutation(async ({ ctx, input }) => {
    const doc = await ctx.db
      .select({
        id: fiscalDocuments.id,
        status: fiscalDocuments.status,
      })
      .from(fiscalDocuments)
      .where(
        and(
          eq(fiscalDocuments.id, input.fiscalDocumentId),
          eq(fiscalDocuments.tenantId, ctx.tenantId)
        )
      )
      .get();
    const row = await ctx.db
      .select()
      .from(fiscalOutbox)
      .where(
        and(
          eq(fiscalOutbox.tenantId, ctx.tenantId),
          eq(fiscalOutbox.fiscalDocumentId, input.fiscalDocumentId)
        )
      )
      // Insertion order: each attempt copies the one before it, and a corrected clock
      // can leave an older attempt with the latest timestamps.
      .orderBy(sql`${fiscalOutbox}.rowid DESC`)
      .get();
    if (!doc || !row) {
      throwServerError({
        trpcCode: 'NOT_FOUND',
        errorCode: 'FISCAL_DOCUMENT_NOT_FOUND',
        message: 'Fiscal document has no outbox row',
      });
    }
    if (ctx.pairedSiteId) {
      const docSite = await ctx.db
        .select({ siteId: fiscalNumberingResolutions.siteId })
        .from(fiscalDocuments)
        .innerJoin(
          fiscalNumberingResolutions,
          and(
            eq(fiscalNumberingResolutions.id, fiscalDocuments.resolutionId),
            eq(fiscalNumberingResolutions.tenantId, ctx.tenantId)
          )
        )
        .where(
          and(
            eq(fiscalDocuments.tenantId, ctx.tenantId),
            eq(fiscalDocuments.id, input.fiscalDocumentId)
          )
        )
        .get();
      assertPairedDeviceRecordSite(ctx, docSite?.siteId);
    }

    if (doc.status === 'accepted') {
      return { rearmed: false as const };
    }

    const worker = getDefaultFiscalWorker();

    if (
      row.status === 'retrying' ||
      row.status === 'contingency' ||
      row.status === 'awaiting_confirmation'
    ) {
      const updated = ctx.db
        .update(fiscalOutbox)
        .set({ nextRetryAt: null, priority: 1, updatedAt: new Date().toISOString() })
        .where(
          and(
            eq(fiscalOutbox.id, row.id),
            eq(fiscalOutbox.tenantId, ctx.tenantId),
            isNull(fiscalOutbox.claimToken),
            inArray(fiscalOutbox.status, ['retrying', 'contingency', 'awaiting_confirmation'])
          )
        )
        .run();
      if (updated.changes === 0) return { rearmed: false as const };
      if (worker) {
        worker.allowProbeNow(ctx.tenantId);
        const wake =
          row.status === 'contingency' || row.status === 'awaiting_confirmation'
            ? worker.reconcileOnce(ctx.tenantId)
            : worker.tickOnce(ctx.tenantId);
        wake.catch(() => {
          /* swallow — tick errors are logged inside the worker */
        });
      }
      return { rearmed: true as const, outboxRowId: row.id };
    }

    if (row.status === 'dead_letter' || row.status === 'rejected') {
      const newOutboxId = nanoid();
      const requeued = ctx.db.transaction(
        tx => {
          // Re-check under the write lock: block if any active or accepted attempt
          // already exists so same-ms retries or clock skew cannot double-submit.
          const activeOrAccepted = tx
            .select({ id: fiscalOutbox.id })
            .from(fiscalOutbox)
            .where(
              and(
                eq(fiscalOutbox.tenantId, ctx.tenantId),
                eq(fiscalOutbox.fiscalDocumentId, input.fiscalDocumentId),
                inArray(fiscalOutbox.status, [
                  'queued',
                  'submitting',
                  'awaiting_confirmation',
                  'retrying',
                  'contingency',
                  'accepted',
                ])
              )
            )
            .get();
          if (activeOrAccepted) return false;
          const retryable = tx
            .select({ id: fiscalOutbox.id })
            .from(fiscalOutbox)
            .where(
              and(
                eq(fiscalOutbox.tenantId, ctx.tenantId),
                eq(fiscalOutbox.fiscalDocumentId, input.fiscalDocumentId),
                inArray(fiscalOutbox.status, ['dead_letter', 'rejected'])
              )
            )
            .get();
          if (!retryable) return false;
          const currentDoc = tx
            .select({ status: fiscalDocuments.status })
            .from(fiscalDocuments)
            .where(
              and(
                eq(fiscalDocuments.id, input.fiscalDocumentId),
                eq(fiscalDocuments.tenantId, ctx.tenantId)
              )
            )
            .get();
          if (!currentDoc || currentDoc.status === 'accepted') return false;
          // A sent or signed document keeps its status, so a retry never issues it twice.
          const nextOutboxStatus =
            currentDoc.status === 'sent'
              ? 'awaiting_confirmation'
              : currentDoc.status === 'contingency'
                ? 'contingency'
                : 'queued';
          const txNowIso = new Date().toISOString();
          tx.insert(fiscalOutbox)
            .values({
              id: newOutboxId,
              tenantId: ctx.tenantId,
              status: nextOutboxStatus,
              kind: row.kind,
              fiscalDocumentId: row.fiscalDocumentId,
              providerId: row.providerId,
              cufe: currentDoc.status === 'sent' ? row.cufe : null,
              payload: row.payload,
              payloadVersion: row.payloadVersion,
              attempts: 0,
              nextRetryAt: null,
              // Only a verdict proves that the authority does not hold the document.
              lastError: row.lastError?.errorCode === 'PROVIDER_REJECTED' ? null : row.lastError,
              // The kernel claims the highest priority first; regular sales enqueue at 0.
              priority: 1,
              claimToken: null,
              lockedAt: null,
              createdAt: txNowIso,
              updatedAt: txNowIso,
            })
            .run();
          if (currentDoc.status !== 'sent' && currentDoc.status !== 'contingency') {
            tx.update(fiscalDocuments)
              .set({ status: 'pending', updatedAt: txNowIso })
              .where(
                and(
                  eq(fiscalDocuments.id, input.fiscalDocumentId),
                  eq(fiscalDocuments.tenantId, ctx.tenantId)
                )
              )
              .run();
          }
          return true;
        },
        { behavior: 'immediate' }
      );
      if (!requeued) return { rearmed: false as const };
      if (worker) {
        worker.allowProbeNow(ctx.tenantId);
        worker.tickOnce(ctx.tenantId).catch(() => {
          /* swallow */
        });
      }
      return { rearmed: false as const, requeuedAs: newOutboxId };
    }

    // Queued / submitting / accepted: no-op.
    return { rearmed: false as const };
  }),

  /**
   * Explicitly re-arm a pre-document fiscal intent using its frozen payload.
   * No provider or numbering resolution is substituted. Only an intent
   * blocked by its pack configuration re-reads the issuer contract from the
   * current settings, so fixing the configuration can unblock it; fiscal
   * secrets are always read live at emission. Materialization validates the
   * frozen resolution again and returns to `blocked` if it is still
   * unavailable or changed.
   */
  retryIntent: adminProcedure
    .input(retryFiscalEmissionIntentInput)
    .mutation(async ({ ctx, input }) => {
      const now = new Date();
      const nowIso = now.toISOString();
      const { timezone } = await resolveTenantLocale(ctx.db, ctx.tenantId);
      const result = ctx.db.transaction(tx => {
        const row = tx
          .select({
            id: fiscalEmissionIntents.id,
            status: fiscalEmissionIntents.status,
            attempts: fiscalEmissionIntents.attempts,
            payload: fiscalEmissionIntents.payload,
            lastError: fiscalEmissionIntents.lastError,
            saleSiteId: cashSessions.siteId,
            purchaseSiteId: purchases.siteId,
          })
          .from(fiscalEmissionIntents)
          .leftJoin(
            sales,
            and(eq(sales.id, fiscalEmissionIntents.saleId), eq(sales.tenantId, ctx.tenantId))
          )
          .leftJoin(
            cashSessions,
            and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, ctx.tenantId))
          )
          .leftJoin(
            purchases,
            and(
              eq(purchases.id, fiscalEmissionIntents.purchaseId),
              eq(purchases.tenantId, ctx.tenantId)
            )
          )
          .where(
            and(
              eq(fiscalEmissionIntents.id, input.intentId),
              eq(fiscalEmissionIntents.tenantId, ctx.tenantId)
            )
          )
          .get();
        if (!row) {
          throwServerError({
            trpcCode: 'NOT_FOUND',
            errorCode: 'FISCAL_DOCUMENT_NOT_FOUND',
            message: 'Fiscal emission intent not found',
          });
        }
        assertPairedDeviceRecordSite(ctx, row.saleSiteId ?? row.purchaseSiteId);
        if (row.status === 'materialized' || row.status === 'materializing') {
          return { rearmed: false as const, status: row.status };
        }
        const liveSettings = (tx
          .select({ settings: tenants.settings })
          .from(tenants)
          .where(eq(tenants.id, ctx.tenantId))
          .get()?.settings ?? {}) as Record<string, unknown>;
        const lastErrorReason = (row.lastError as { reason?: unknown } | null)?.reason;
        if (row.status === 'blocked' && lastErrorReason === 'clock_skew_exceeded') {
          const rearmed = rearmClockSkewBlockedIntents(tx, {
            tenantId: ctx.tenantId,
            actorId: ctx.user!.id,
            countryCode: (row.payload as { countryCode?: string }).countryCode ?? 'CO',
            intentIds: [row.id],
            trigger: 'retry',
            now,
            timezone,
          });
          // A payload the re-arm cannot read keeps the generic re-queue below.
          if (rearmed === 1) return { rearmed: true as const, status: 'queued' as const };
        }
        const refreshedPayload = refreshBlockedIntentIssuerContract(
          row.payload,
          row.lastError,
          liveSettings
        );
        const updated = tx
          .update(fiscalEmissionIntents)
          .set({
            ...(refreshedPayload
              ? { payload: refreshedPayload as unknown as Record<string, unknown> }
              : {}),
            status: 'queued',
            attempts: row.status === 'dead_letter' ? 0 : row.attempts,
            nextRetryAt: null,
            claimToken: null,
            lockedAt: null,
            updatedAt: nowIso,
          })
          .where(
            and(
              eq(fiscalEmissionIntents.id, row.id),
              eq(fiscalEmissionIntents.tenantId, ctx.tenantId),
              eq(fiscalEmissionIntents.status, row.status)
            )
          )
          .run();
        if (updated.changes !== 1) return { rearmed: false as const, status: row.status };
        writeAuditLog({
          tx,
          tenantId: ctx.tenantId,
          actorId: ctx.user!.id,
          action: 'fiscal.intent.rearmed',
          resourceType: 'fiscal_emission_intent',
          resourceId: row.id,
          before: { status: row.status, attempts: row.attempts },
          after: {
            status: 'queued',
            attempts: row.status === 'dead_letter' ? 0 : row.attempts,
            issuerContractRefreshed: refreshedPayload !== null,
          },
        });
        return { rearmed: true as const, status: 'queued' as const };
      });

      const worker = getDefaultFiscalWorker();
      if (result.rearmed && worker) {
        worker.tickOnce(ctx.tenantId).catch(() => {
          /* worker owns diagnostics and the durable row remains recoverable */
        });
      }
      return result;
    }),
});

export type FiscalReportsRouter = typeof fiscalReportsRouter;
