/**
 * Fiscal orchestrator — legacy synchronous emit ().
 *
 * `emitFiscalDocument` calls the adapter inline, then persists the document +
 * items + advances the consecutive in ONE write transaction with the
 * FISCAL_SEQUENTIAL_NOT_ADVANCED TOCTOU guard. The write tx is byte-identical.
 *
 * @module services/fiscal/orchestrator/emit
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
import {
  companies,
  cashSessions,
  fiscalDocumentItems,
  fiscalDocumentItemTaxComponents,
  fiscalDocuments,
  fiscalNumberingResolutions,
  sales,
  tenants,
} from '../../../db/schema.js';
import { resolveTenantLocale } from '../../tenant-locale.js';
import { resolveFiscalHashEnvironment, resolveFiscalIssuerTaxId } from '../issuer-context.js';
import type { FiscalAdapterIssueInput, FiscalAdapterLine } from '../adapter.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import type { EmitFiscalDocumentArgs, EmitFiscalDocumentResult } from './types.js';
import { readTenantNumberingEnvironment } from '../numbering/select.js';
import {
  checkResolutionUsable,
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

/**
 * Emit a fiscal document for a sale-lifecycle event (legacy synchronous
 * path — the live sale lifecycle now routes through `enqueueFiscalEmission`
 * since ; this entry point is retained for adapters/tests that need
 * the in-band issue + persist in a single call).
 *
 * Invariants:
 * - Idempotent by `(tenantId, source, sourceId, kind)`: a replay returns
 * the existing row instead of issuing a second document. The check runs
 * twice — once before the adapter call (fast path) and once again INSIDE
 * the write transaction (`duplicate` probe at the top of `writeTx`) so a
 * concurrent emitter that won the race is honoured rather than producing a
 * duplicate insert.
 * - Buyer + line data are SNAPSHOT into `fiscal_documents` /
 * `fiscal_document_items` at emission time. Editing the customer or the
 * product later never mutates an already-emitted document — the legal
 * record reflects the state at the instant of issue, per Resolución DIAN
 * 165/2023 (the CUFE is computed over this frozen payload).
 * - The numbering consecutive advances INSIDE the same write transaction as
 * the document insert (`update(fiscalNumberingResolutions)` with a
 * versioned WHERE on the resolution row). The post-update guard
 * `updateResult.changes !== 1` throws `FISCAL_SEQUENTIAL_NOT_ADVANCED`
 * (CONFLICT) when a concurrent emitter advanced the same resolution first
 * a TOCTOU guard that rolls the whole transaction back rather than
 * burning a gapped/duplicated consecutive.
 *
 * Preconditions:
 * - The tenant has opted into DIAN (`fiscal_dian_enabled`) AND the country
 * pack is enabled for `adapter.countryCode`; otherwise returns `null`.
 * - The sale exists, carries a `cashSessionId` (the site is resolved through
 * it), has an active numbering resolution for its `(site, kind)`, and has
 * at least one line. Any missing prerequisite returns `null` cleanly — the
 * caller treats `null` as "no document for this sale", never an error.
 *
 * Postconditions:
 * - On success: one `fiscal_documents` row + N `fiscal_document_items` rows
 * committed, the resolution consecutive advanced by exactly 1, and the
 * `{ id, cufe, documentNumber, status }` summary returned.
 * - On idempotent replay: the existing summary, no new rows, no consecutive
 * advance.
 * - On any prerequisite miss: `null`, no rows, no consecutive advance.
 */
export async function emitFiscalDocument(
  args: EmitFiscalDocumentArgs
): Promise<EmitFiscalDocumentResult | null> {
  const { tx, tenantId, userId, source, sourceId, saleId, kind, adapter } = args;

  if (!(await isDianEnabled(tx, tenantId))) {
    return null;
  }

  const existing = await tx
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

  // Resolve the active numbering resolution for the sale's site.
  const sale = await tx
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
  if (!sale) return null;

  // `fiscal_numbering_resolutions` is per-site; use the sale's cash
  // session to find the site. Sales without a cash session (legacy
  // paths) skip fiscal emission.
  if (!sale.cashSessionId) return null;

  const saleSite = await tx
    .select({ siteId: cashSessions.siteId })
    .from(cashSessions)
    .where(and(eq(cashSessions.id, sale.cashSessionId), eq(cashSessions.tenantId, tenantId)))
    .get();
  if (!saleSite) return null;

  const resolution = await tx
    .select()
    .from(fiscalNumberingResolutions)
    .where(
      and(
        eq(fiscalNumberingResolutions.tenantId, tenantId),
        eq(fiscalNumberingResolutions.siteId, saleSite.siteId),
        eq(fiscalNumberingResolutions.kind, kind),
        eq(fiscalNumberingResolutions.environment, readTenantNumberingEnvironment(tx, tenantId)),
        eq(fiscalNumberingResolutions.status, 'active')
      )
    )
    .get();
  if (!resolution) return null;

  const locale = await resolveTenantLocale(tx, tenantId);
  const buyer = await resolveBuyer(tx, tenantId, sale.customerId);
  const documentSnapshot = await resolveFiscalDocumentSnapshot(tx, {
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

  // : surface tenant settings + emisor legal name to the
  // adapter so country packs (MX, CL) can read their pack-specific
  // settings without coupling to the DB layer.
  const tenantRow = await tx
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const tenantSettings = (tenantRow?.settings ?? {}) as Record<string, unknown>;
  if (!isCountryFiscalEnabled(tenantSettings, adapter.countryCode)) {
    return null;
  }

  const companyRow = await tx
    .select({ name: companies.name })
    .from(companies)
    .where(eq(companies.tenantId, tenantId))
    .limit(1)
    .get();
  const issuerName = companyRow?.name ?? null;

  const adapterLines: FiscalAdapterLine[] = toAdapterLines(lines);
  const headerTaxTotals = sumTaxTotals(lines);
  // Fail before calling the provider, then repeat inside the persistence
  // transaction below so both the external side effect and stored document
  // are protected by the same frozen-line invariant.
  assertFiscalTaxHeaderParity(documentAmounts.taxAmount, headerTaxTotals);

  const consecutive = resolution.currentNumber + 1;
  const documentNumber = `${resolution.prefix}${consecutive.toString().padStart(10, '0')}`;
  // One reading: the stored instant must match the time the document code hashes.
  const issuedAt = new Date();
  const { issueDate, issueTime } = splitIssueTimestamp(issuedAt, locale.timezone);

  const originalDocument =
    kind === 'NC' || kind === 'ND'
      ? resolveOriginalSaleFiscalDocument(tx, tenantId, saleId)
      : undefined;

  const adapterInput: FiscalAdapterIssueInput = {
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
    tenantSettings,
    currencyCode: originalDocument?.currencyCode ?? locale.currency,
    localeCode: originalDocument?.localeCode ?? locale.locale,
    paymentMethod: sale.paymentMethod,
    paymentMethods: resolvePaymentMethods(tx, tenantId, saleId),
    posRegister: kind === 'DEE' ? resolvePosRegister(tx, tenantId, saleId) : undefined,
    resolution: {
      id: resolution.id,
      resolutionNumber: resolution.resolutionNumber,
      prefix: resolution.prefix,
      technicalKey: resolution.technicalKey,
      consecutive,
      documentNumber,
    },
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

  // Same policy as the intent and enqueue paths, from the same helper: refuse
  // before calling the provider, so an unusable resolution never burns a
  // submission.
  const resolutionUsability = checkResolutionUsable(resolution, new Date().toISOString());
  if (!resolutionUsability.ok) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'FISCAL_NUMBERING_RESOLUTION_UNUSABLE',
      message: 'The fiscal numbering resolution cannot issue another consecutive',
      details: { reason: resolutionUsability.reason, ...resolutionUsability.details },
    });
  }

  const issued = await adapter.issue(adapterInput);

  const fiscalDocumentId = nanoid();
  const now = new Date().toISOString();

  return tx.transaction(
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
          cufe: issued.cufe,
          status: issued.status,
          customerId: originalDocument ? originalDocument.customerId : buyer.customerId,
          buyerTaxId: adapterInput.buyer.taxId,
          buyerTaxIdTypeCode: adapterInput.buyer.taxIdTypeCode,
          buyerName: adapterInput.buyer.name,
          buyerEmail: adapterInput.buyer.email,
          buyerAddress: adapterInput.buyer.address,
          buyerCity: adapterInput.buyer.city,
          buyerDepartment: adapterInput.buyer.department,
          buyerCountry: adapterInput.buyer.country,
          subtotal: documentAmounts.subtotal,
          taxAmount: documentAmounts.taxAmount,
          discountAmount: documentAmounts.discountAmount,
          totalAmount: documentAmounts.total,
          currencyCode: adapterInput.currencyCode,
          localeCode: adapterInput.localeCode,
          originalCufe: adapterInput.originalCufe ?? null,
          reasonCode: args.reasonCode ?? null,
          providerId: issued.providerId,
          providerResponse: issued.providerResponse,
          xmlRef: issued.xmlRef,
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

      const updateResult = writeTx
        .update(fiscalNumberingResolutions)
        .set({ currentNumber: consecutive, updatedAt: now })
        .where(
          and(
            eq(fiscalNumberingResolutions.id, resolution.id),
            eq(fiscalNumberingResolutions.tenantId, tenantId),
            eq(fiscalNumberingResolutions.siteId, saleSite.siteId),
            eq(fiscalNumberingResolutions.kind, kind),
            // The compare-and-swap the docstring above already claimed. Without
            // it every column in this predicate is immutable for the row, so
            // `changes` is always 1 and the guard below could only fire if
            // someone deleted the resolution mid-write.
            eq(fiscalNumberingResolutions.currentNumber, resolution.currentNumber)
          )
        )
        .run();

      if (updateResult.changes !== 1) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'FISCAL_SEQUENTIAL_NOT_ADVANCED',
          message: 'Fiscal numbering resolution was not advanced',
          details: {
            resolutionId: resolution.id,
            tenantId,
            siteId: saleSite.siteId,
            kind,
            expectedConsecutive: consecutive,
          },
        });
      }

      return {
        id: fiscalDocumentId,
        cufe: issued.cufe,
        documentNumber,
        status: issued.status,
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
