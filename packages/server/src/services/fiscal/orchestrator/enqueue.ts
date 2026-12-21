/**
 * Fiscal orchestrator —  outbox emit.
 *
 * `enqueueFiscalEmission` pre-creates the document + items, allocates the Chile
 * CAF folio (), advances the consecutive (FISCAL_SEQUENTIAL_NOT_ADVANCED
 * TOCTOU guard) and enqueues the fiscal_outbox row in ONE write transaction; the
 * adapter runs out-of-band via the worker. Relieving a spent numbering range
 * happens inside that same transaction.
 *
 * @module services/fiscal/orchestrator/enqueue
 */
import { and, eq } from 'drizzle-orm';
import { roundMoney } from '../../../lib/money.js';
import {
  assertFiscalTaxHeaderParity,
  sumTaxTotals,
  toAdapterLines,
  toDocumentItemValues,
  toDocumentTaxComponentValues,
  getResolvedLineTaxComponents,
} from './tax-lines.js';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  companies,
  cashSessions,
  fiscalDocumentItems,
  fiscalDocumentItemTaxComponents,
  fiscalDocuments,
  fiscalOutbox,
  sales,
  tenants,
  type FiscalDocumentKind,
  type FiscalDocumentSource,
} from '../../../db/schema.js';
import type { PuntovivoLogger } from '../../../logging/logger.js';
import { resolveTenantLocale } from '../../tenant-locale.js';
import {
  resolveFiscalHashEnvironment,
  resolveFiscalIssuerTaxId,
  freezeFiscalSettings,
} from '../issuer-context.js';
import type { FiscalAdapterIssueInput, FiscalAdapterLine } from '../adapter.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import { CONSUMIDOR_FINAL, type FiscalEnvironment } from '../cufe.js';
import { allocateNextFolio } from '../packs/cl/caf-allocator.js';
import { mapInternalKindToTipoDte } from '../packs/cl/mappings.js';
import { resolveDianDiscrepancyResponse, findColombiaTotalsDefect } from '../packs/co/ubl21-xml.js';
import { readCoFiscalSettings } from '../packs/co/settings.js';
import { evaluateFiscalClockSkew } from '../packs/co/clock-skew.js';
import { getFiscalAdapter, isSupportedFiscalCountry } from '../registry.js';
import type { EmitFiscalDocumentResult } from './types.js';
import {
  isCountryFiscalEnabled,
  isDianEnabled,
  issuedCufe,
  resolveOriginalSaleFiscalDocument,
  splitIssueTimestamp,
} from './helpers.js';
import {
  resolveBuyer,
  resolveFiscalDocumentSnapshot,
  resolvePaymentMethods,
  resolvePosRegister,
} from './snapshots.js';
import {
  advanceFiscalConsecutive,
  nextFiscalNumber,
  numberingEnvironmentFromSettings,
  peekNumberingRange,
  selectNumberingRange,
} from '../numbering/select.js';

/**
 * Pre-create the `fiscal_documents` row + enqueue a
 * `fiscal_outbox` row in ONE local transaction: the adapter is NOT called
 * inline here — the fiscal worker (`services/fiscal/fiscal-worker.ts`) drains
 * the outbox, calls the adapter out-of-band, and mirrors the verdict back to
 * `fiscal_documents.status`.
 *
 * Invariants:
 * - Idempotent by `(tenantId, source, sourceId, kind)`: replay of the same
 * envelope returns the existing summary. The check runs twice — once on
 * the outer connection (fast path) and once again INSIDE the write
 * transaction (`duplicate` probe) so a concurrent enqueue that won the
 * race is honoured rather than double-inserting.
 * - Buyer + line data are SNAPSHOT into `fiscal_documents` /
 * `fiscal_document_items` (and embedded in the outbox `adapterInput`
 * payload) at enqueue time. The worker issues against this frozen payload
 * without re-querying the customer/products, so a later edit to the
 * customer or a product never alters the in-flight legal document.
 * - The numbering consecutive advances INSIDE the same write transaction as
 * the pre-create. The post-update guard `updateResult.changes !== 1`
 * throws `FISCAL_SEQUENTIAL_NOT_ADVANCED` (CONFLICT) on a concurrent
 * advance — a TOCTOU guard that rolls the whole transaction back (no row
 * inserted, no outbox enqueued, no folio burned). Trade-off: a
 * dead-lettered emission burns a consecutive DIAN never sees — accepted
 * per ADR-0003 §Fiscal outbox;  may revisit with reserve-on-enqueue.
 * - The CUFE column is seeded with a `pending-<nanoid>` placeholder that
 * satisfies the `fiscal_documents.cufe` UNIQUE constraint at insert; the
 * worker overwrites it with the adapter-returned CUFE on `accepted`.
 * - Chile only (): the next CAF folio is allocated inside the same
 * write transaction (`allocateNextFolio`), so the folio cursor advance,
 * the document insert, and the outbox enqueue commit atomically — a
 * `CAF_NOT_AVAILABLE` / `CAF_EXHAUSTED` throw rolls all three back.
 *
 * Preconditions:
 * - Returns `null` when DIAN is
 * disabled, the country pack is disabled, the sale has no cash session /
 * no active resolution / no items, OR the country pack's `validateConfig`
 * rejects (config error → skip enqueue; the operator must fix settings).
 * Callers (sale lifecycle services) tolerate `null` without throwing.
 *
 * Postconditions:
 * - On success: a `fiscal_documents` row at `status='pending'`, its items,
 * the advanced consecutive, and a `queued` `fiscal_outbox` row — all in
 * one commit. Returns `{ id, cufe: placeholderCufe, documentNumber,
 * status: 'pending' }`.
 * - Errors thrown here MUST NOT propagate past the back-compat shim
 * `safelyEmitFiscalDocument` so the sale lifecycle stays unaffected.
 */
export async function enqueueFiscalEmission(args: {
  db: DatabaseInstance;
  tenantId: string;
  userId: string;
  log: Pick<PuntovivoLogger, 'warn' | 'info' | 'debug' | 'error'>;
  source: FiscalDocumentSource;
  sourceId: string;
  saleId: string;
  kind: FiscalDocumentKind;
  // explicit `| undefined` on optional fields so the
  // sale lifecycle can forward `args.originalCufe` (typed
  // `string | undefined`) without violating `exactOptionalPropertyTypes`.
  originalCufe?: string | undefined;
  originalKind?: FiscalDocumentKind | undefined;
  originalDocumentNumber?: string | undefined;
  correctionConceptCode?: string | undefined;
  correctionDescription?: string | undefined;
  reasonCode?: string | undefined;
  environment?: FiscalEnvironment | undefined;
}): Promise<EmitFiscalDocumentResult | null> {
  const { db, tenantId, userId, source, sourceId, saleId, kind } = args;

  if (!(await isDianEnabled(db, tenantId))) {
    return null;
  }

  const existing = await db
    .select({
      id: fiscalDocuments.id,
      cufe: fiscalDocuments.cufe,
      documentNumber: fiscalDocuments.documentNumber,
      status: fiscalDocuments.status,
    })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.source, source),
        eq(fiscalDocuments.sourceId, sourceId),
        eq(fiscalDocuments.kind, kind)
      )
    )
    .get();
  if (existing) {
    return existing;
  }

  const sale = await db
    .select({
      id: sales.id,
      tenantId: sales.tenantId,
      customerId: sales.customerId,
      cashSessionId: sales.cashSessionId,
      paymentMethod: sales.paymentMethod,
      subtotal: sales.subtotal,
      taxAmount: sales.taxAmount,
      discountAmount: sales.discountAmount,
      tipAmount: sales.tipAmount,
      serviceChargeAmount: sales.serviceChargeAmount,
      total: sales.total,
      roundingAdjustment: sales.roundingAdjustment,
    })
    .from(sales)
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, tenantId)))
    .get();
  if (!sale || !sale.cashSessionId) return null;

  const saleSite = await db
    .select({ siteId: cashSessions.siteId })
    .from(cashSessions)
    .where(and(eq(cashSessions.id, sale.cashSessionId), eq(cashSessions.tenantId, tenantId)))
    .get();
  if (!saleSite) return null;

  const locale = await resolveTenantLocale(db, tenantId);
  // no fiscal pack for this country: skip emission cleanly. This
  // keeps the sale lifecycle non-fatal (best-effort, like the other null
  // returns here) and never emits a Colombia-shaped fallback document for a
  // country we do not actually support.
  if (!isSupportedFiscalCountry(locale.countryCode)) {
    return null;
  }
  const adapter = getFiscalAdapter(locale.countryCode);
  const buyer = await resolveBuyer(db, tenantId, sale.customerId);
  const documentSnapshot = await resolveFiscalDocumentSnapshot(db, {
    tenantId,
    source,
    sourceId,
    saleId,
    sale: {
      subtotal: sale.subtotal,
      taxAmount: sale.taxAmount,
      discountAmount: sale.discountAmount,
      tipAmount: sale.tipAmount,
      serviceChargeAmount: sale.serviceChargeAmount,
      // The document carries the 2-decimal gross; payable rounding is settlement only.
      total: roundMoney(sale.total - sale.roundingAdjustment),
    },
  });
  const { lines } = documentSnapshot;
  const documentAmounts = documentSnapshot.amounts;
  if (lines.length === 0) return null;

  const tenantRow = await db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const tenantSettings = (tenantRow?.settings ?? {}) as Record<string, unknown>;
  if (!isCountryFiscalEnabled(tenantSettings, adapter.countryCode)) {
    return null;
  }

  const numberingLookup = {
    tenantId,
    siteId: saleSite.siteId,
    kind,
    environment: numberingEnvironmentFromSettings(tenantSettings),
  };
  const peeked = peekNumberingRange(db, { ...numberingLookup, at: new Date().toISOString() });
  if (!peeked.ok && peeked.reason === 'numbering_resolution_missing') return null;

  // Adapter pre-flight: when the country pack reports
  // structurally invalid configuration (missing RFC for MX, missing
  // RUT for CL, etc.), do NOT pre-create a fiscal_documents row.
  // This is config-error territory, not a provider outage — the
  // operator must fix settings before any emission is attempted.
  // The legacy `safelyEmitFiscalDocument` swallowed the adapter
  // throw;  surfaces the same null behavior more cleanly by
  // calling `validateConfig` first.
  try {
    const validation = await adapter.validateConfig({
      tenantId,
      countryCode: adapter.countryCode,
      settings: tenantSettings,
    });
    if (!validation.ok) {
      // No intent backs this path, so the log is the only trace of the
      // skipped obligation.
      args.log.warn(
        { tenantId, countryCode: adapter.countryCode, issues: validation.issues },
        'fiscal pack validateConfig rejected; skipping enqueue'
      );
      return null;
    }
  } catch (validationErr) {
    args.log.warn(
      { err: validationErr, tenantId, countryCode: adapter.countryCode },
      'fiscal pack validateConfig threw; skipping enqueue'
    );
    return null;
  }

  const companyRow = await db
    .select({ name: companies.name })
    .from(companies)
    .where(eq(companies.tenantId, tenantId))
    .limit(1)
    .get();
  const issuerName = companyRow?.name ?? null;

  const adapterLines: FiscalAdapterLine[] = toAdapterLines(lines);
  const headerTaxTotals = sumTaxTotals(lines);

  // One reading: the stored instant must match the time the document code hashes.
  const issuedAt = new Date();
  const { issueDate, issueTime } = splitIssueTimestamp(issuedAt, locale.timezone);

  const originalDocument =
    kind === 'NC' || kind === 'ND'
      ? resolveOriginalSaleFiscalDocument(db, tenantId, saleId)
      : undefined;

  const adapterTemplate: Omit<FiscalAdapterIssueInput, 'resolution'> = {
    tenantId,
    source,
    sourceId,
    kind,
    issueDate,
    issueTime,
    environment:
      args.environment ?? resolveFiscalHashEnvironment(adapter.countryCode, tenantSettings),
    issuerNit: resolveFiscalIssuerTaxId(adapter.countryCode, tenantSettings, tenantId),
    issuerName: issuerName ?? undefined,
    // Persisted in the outbox payload: only the fiscal branch, never secrets.
    tenantSettings: freezeFiscalSettings(tenantSettings, adapter.countryCode),
    currencyCode: originalDocument?.currencyCode ?? locale.currency,
    localeCode: originalDocument?.localeCode ?? locale.locale,
    paymentMethod: sale.paymentMethod,
    paymentMethods: resolvePaymentMethods(db, tenantId, saleId),
    posRegister: kind === 'DEE' ? resolvePosRegister(db, tenantId, saleId) : undefined,
    buyer: originalDocument
      ? {
          taxId: originalDocument.buyerTaxId,
          taxIdTypeCode: originalDocument.buyerTaxIdTypeCode,
          name: originalDocument.buyerName,
          email: originalDocument.buyerEmail,
          address: originalDocument.buyerAddress,
          city: originalDocument.buyerCity,
          department: originalDocument.buyerDepartment,
          country: originalDocument.buyerCountry,
          ...originalDocument.buyerProfile,
        }
      : {
          taxId: buyer.taxId,
          taxIdTypeCode: buyer.taxIdTypeCode,
          name: buyer.name,
          email: buyer.email,
          address: buyer.address,
          city: buyer.city,
          department: buyer.department,
          country: buyer.country,
          personType: buyer.personType,
          vatResponsible: buyer.vatResponsible,
        },
    subtotal: documentAmounts.subtotal,
    // bucketed from the frozen lines so an INC sale hashes its
    // consumption tax into the CUFE's '04' slot instead of the IVA one.
    ivaAmount: headerTaxTotals.ivaAmount,
    incAmount: headerTaxTotals.incAmount,
    icaAmount: 0,
    discountAmount: documentAmounts.discountAmount,
    tipAmount: documentAmounts.tipAmount ?? 0,
    serviceChargeAmount: documentAmounts.serviceChargeAmount ?? 0,
    totalAmount: documentAmounts.total,
    lines: adapterLines,
    originalCufe: args.originalCufe ?? issuedCufe(originalDocument),
    originalKind: args.originalKind ?? originalDocument?.kind,
    originalDocumentNumber: args.originalDocumentNumber ?? originalDocument?.documentNumber,
    originalIssueDate: originalDocument?.issueDate,
    originalIsIssuerContingency: originalDocument?.isIssuerContingency,
    correctionConceptCode: args.correctionConceptCode,
    correctionDescription: args.correctionDescription,
    reasonCode: args.reasonCode,
  };

  if (adapter.countryCode === 'CO' && (kind === 'NC' || kind === 'ND')) {
    const discrepancy = resolveDianDiscrepancyResponse(adapterTemplate);
    if (!discrepancy.ok || !adapterTemplate.originalCufe) {
      args.log.warn(
        { tenantId, kind, reason: discrepancy.ok ? 'original_not_issued' : discrepancy.reason },
        'fiscal note is not valid for DIAN; skipping enqueue before numbering'
      );
      return null;
    }
  }

  if (adapter.countryCode === 'CO') {
    // A stale tax header keeps its own error instead of reading as a bad total.
    assertFiscalTaxHeaderParity(documentAmounts.taxAmount, headerTaxTotals);
    const defect = findColombiaTotalsDefect(adapterTemplate);
    if (defect) {
      args.log.warn(
        { tenantId, kind, reason: defect.message },
        'fiscal totals do not reconcile; skipping enqueue before numbering'
      );
      return null;
    }
  }

  const fiscalDocumentId = nanoid();
  // Placeholder CUFE — random unique token that satisfies the
  // fiscal_documents.cufe UNIQUE constraint at insert time. The
  // worker overwrites with the adapter's real CUFE on `accepted`.
  // Format `pending-<nanoid>` is intentional so an operator
  // inspecting raw rows can tell at a glance whether a document
  // has been finalized.
  const placeholderCufe = `pending-${nanoid(40)}`;
  const now = new Date().toISOString();

  // Same policy as the intent path: a consecutive past the range or outside
  // its validity window burns a number that cannot be reused.
  if (!peeked.ok) throwUnusable(peeked.reason, peeked.details);

  // Reserve the single SQLite writer before the first fiscal mutation. This
  // path reads the resolution and then writes it, which is exactly the
  // read-to-write upgrade a deferred transaction can lose -- surfacing
  // SQLITE_BUSY immediately, bypassing busy_timeout. Every other critical
  // writer in the codebase does this; the fiscal ones did not.
  return db.transaction(
    writeTx => {
      const duplicate = writeTx
        .select({
          id: fiscalDocuments.id,
          cufe: fiscalDocuments.cufe,
          documentNumber: fiscalDocuments.documentNumber,
          status: fiscalDocuments.status,
        })
        .from(fiscalDocuments)
        .where(
          and(
            eq(fiscalDocuments.tenantId, tenantId),
            eq(fiscalDocuments.source, source),
            eq(fiscalDocuments.sourceId, sourceId),
            eq(fiscalDocuments.kind, kind)
          )
        )
        .get();
      if (duplicate) {
        return duplicate;
      }

      assertFiscalTaxHeaderParity(documentAmounts.taxAmount, headerTaxTotals);

      if (adapter.countryCode === 'CO') {
        const coSettings = readCoFiscalSettings(tenantSettings);
        const clockEval = evaluateFiscalClockSkew({
          lastClockSkewMs: coSettings.lastClockSkewMs,
          lastClockSkewMeasuredAt: coSettings.lastClockSkewMeasuredAt,
          thresholdSeconds: coSettings.clockSkewThresholdSeconds,
          nowMs: issuedAt.getTime(),
        });
        if (clockEval.state === 'blocked') {
          throwServerError({
            trpcCode: 'PRECONDITION_FAILED',
            errorCode: 'FISCAL_CLOCK_SKEW_EXCEEDED',
            message:
              'Local clock skew exceeds DIAN threshold; synchronize system clock before emitting',
            details: {
              clockSkewMs: coSettings.lastClockSkewMs,
              thresholdSeconds: coSettings.clockSkewThresholdSeconds,
              measuredAt: coSettings.lastClockSkewMeasuredAt,
              reason: clockEval.reason,
            },
          });
        } else if (clockEval.state === 'warn') {
          args.log.warn(
            {
              tenantId,
              saleId,
              clockSkewMs: coSettings.lastClockSkewMs,
              thresholdSeconds: coSettings.clockSkewThresholdSeconds,
            },
            'CO local clock skew above warning threshold; proceeding with fiscal enqueue'
          );
        }
      }

      const selection = selectNumberingRange(writeTx, {
        ...numberingLookup,
        at: now,
        actorId: userId,
      });
      if (!selection.ok) throwUnusable(selection.reason, selection.details);
      const resolution = selection.range;
      const next = nextFiscalNumber(writeTx, tenantId, resolution, adapter.countryCode);
      if (!next) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'FISCAL_DOCUMENT_NUMBER_TAKEN',
          message: 'Other fiscal documents already carry every remaining number of the range',
          details: {
            resolutionId: resolution.id,
          },
        });
      }
      const { consecutive, documentNumber } = next;
      const adapterInput: FiscalAdapterIssueInput = {
        ...adapterTemplate,
        resolution: {
          id: resolution.id,
          resolutionNumber: resolution.resolutionNumber,
          prefix: resolution.prefix,
          technicalKey: resolution.technicalKey,
          consecutive,
          documentNumber,
        },
      };

      // Chile: pre-allocate the next CAF folio inside this
      // write transaction so the cursor advance + the fiscal_documents
      // insert + the outbox enqueue commit atomically. The orchestrator
      // resolves tipoDte from (source, buyerHasRut) and embeds the
      // allocation in the outbox payload — the worker passes it to
      // adapter.issue() without re-querying the DB. If the allocator
      // throws (CAF_NOT_AVAILABLE / CAF_EXHAUSTED), the surrounding tx
      // rolls back: no folio burned, no fiscal_documents row created,
      // no outbox row enqueued.
      if (adapter.countryCode === 'CL') {
        const { taxId } = adapterTemplate.buyer;
        const buyerHasRut = !!taxId && taxId !== CONSUMIDOR_FINAL.taxId;
        const tipoDte = mapInternalKindToTipoDte(source, buyerHasRut);
        const allocation = allocateNextFolio(writeTx, { tenantId, tipoDte });
        adapterInput.chileAllocation = {
          cafId: allocation.cafId,
          folio: allocation.folio,
          tipoDte: allocation.tipoDte,
          rutEmisor: allocation.rutEmisor,
          rawCafXml: allocation.rawCafXml,
          rangeRemaining: allocation.rangeRemaining,
        };
      }

      writeTx
        .insert(fiscalDocuments)
        .values({
          id: fiscalDocumentId,
          tenantId,
          source,
          sourceId,
          kind,
          resolutionId: resolution.id,
          consecutive,
          documentNumber,
          cufe: placeholderCufe,
          status: 'pending',
          customerId: originalDocument ? originalDocument.customerId : buyer.customerId,
          buyerTaxId: adapterTemplate.buyer.taxId,
          buyerTaxIdTypeCode: adapterTemplate.buyer.taxIdTypeCode,
          buyerName: adapterTemplate.buyer.name,
          buyerEmail: adapterTemplate.buyer.email,
          buyerAddress: adapterTemplate.buyer.address,
          buyerCity: adapterTemplate.buyer.city,
          buyerDepartment: adapterTemplate.buyer.department,
          buyerCountry: adapterTemplate.buyer.country,
          subtotal: documentAmounts.subtotal,
          taxAmount: documentAmounts.taxAmount,
          discountAmount: documentAmounts.discountAmount,
          totalAmount: documentAmounts.total,
          currencyCode: adapterTemplate.currencyCode,
          localeCode: adapterTemplate.localeCode,
          originalCufe: adapterTemplate.originalCufe ?? null,
          reasonCode: args.reasonCode ?? null,
          providerId: adapter.providerId,
          providerResponse: null,
          xmlRef: null,
          retries: 0,
          emittedByUserId: userId,
          emittedAt: issuedAt.toISOString(),
          updatedAt: now,
        })
        .run();

      for (const line of lines) {
        const fiscalDocumentItemId = nanoid();
        writeTx
          .insert(fiscalDocumentItems)
          .values({ id: fiscalDocumentItemId, ...toDocumentItemValues(fiscalDocumentId, line) })
          .run();
        for (const component of getResolvedLineTaxComponents(line)) {
          writeTx
            .insert(fiscalDocumentItemTaxComponents)
            .values({
              id: nanoid(),
              ...toDocumentTaxComponentValues(tenantId, fiscalDocumentItemId, component),
              createdAt: now,
            })
            .run();
        }
      }

      advanceFiscalConsecutive(writeTx, {
        resolution,
        consecutive,
        tenantId,
        siteId: saleSite.siteId,
        kind,
        now,
      });

      // Enqueue the outbox row last so a constraint-violation roll-back
      // on fiscal_documents (rare — the duplicate probe runs first)
      // doesn't leave an orphan outbox row.
      const outboxId = nanoid();
      writeTx
        .insert(fiscalOutbox)
        .values({
          id: outboxId,
          tenantId,
          status: 'queued',
          kind: 'emit',
          fiscalDocumentId,
          providerId: adapter.providerId,
          cufe: null,
          payload: {
            countryCode: adapter.countryCode,
            providerId: adapter.providerId,
            fiscalDocumentId,
            adapterInput,
          },
          payloadVersion: 1,
          attempts: 0,
          nextRetryAt: null,
          lastError: null,
          priority: 0,
          claimToken: null,
          lockedAt: null,
          createdAt: now,
          updatedAt: now,
        })
        .run();

      return {
        id: fiscalDocumentId,
        cufe: placeholderCufe,
        documentNumber,
        status: 'pending',
      };
    },
    // Reserve the single SQLite writer before the first fiscal mutation.
    // This path reads the numbering resolution and then writes it, which is
    // exactly the read-to-write upgrade a deferred transaction can lose --
    // surfacing SQLITE_BUSY immediately, bypassing busy_timeout. Every other
    // critical writer in the codebase reserves it up front; the fiscal ones
    // did not.
    { behavior: 'immediate' }
  );
}

function throwUnusable(reason: string, details: Record<string, unknown>): never {
  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'FISCAL_NUMBERING_RESOLUTION_UNUSABLE',
    message: 'The fiscal numbering resolution cannot issue another consecutive',
    details: { reason, ...details },
  });
}
