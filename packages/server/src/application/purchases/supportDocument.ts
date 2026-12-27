/**
 * Electronic Support Document (DSE), Adjustment Note (NADS), and received
 * supplier XML use-cases for purchases.
 *
 * @module application/purchases/supportDocument
 */
import { and, desc, eq, inArray, isNull, ne } from 'drizzle-orm';
import { TRPCError } from '@trpc/server';

import type { DatabaseInstance } from '../../db/index.js';
import {
  cities,
  countries,
  departments,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalIdentificationTypes,
  fiscalOutbox,
  products,
  providers,
  purchaseItems,
  purchases,
  purchaseSupplierXmls,
  tenants,
  units,
  unitXProduct,
  type FiscalDocumentStatus,
} from '../../db/schema.js';
import { throwServerError } from '../../lib/errorCodes.js';
import { roundMoney } from '../../lib/money.js';
import { writeAuditLog } from '../../services/audit-logs.js';
import { getDefaultFiscalWorker } from '../../services/fiscal/fiscal-worker.js';
import {
  buildPurchaseFiscalIntentInTx,
  insertFiscalIntentInTransaction,
  loadPurchaseFiscalPreconditions,
  type PurchaseFiscalPreconditions,
  type PurchaseSellerSnapshot,
} from '../../services/fiscal/orchestrator.js';
import { resolveOriginalPurchaseFiscalDocument } from '../../services/fiscal/orchestrator/helpers.js';
import type { ResolvedLine } from '../../services/fiscal/orchestrator/types.js';
import { CONSUMIDOR_FINAL } from '../../services/fiscal/cufe.js';
import { validateNit } from '../../services/fiscal/packs/co/nit.js';
import { readCoFiscalSettings } from '../../services/fiscal/packs/co/settings.js';
import { parseColombiaSupplierXml } from '../../services/fiscal/packs/co/supplier-xml-parser.js';
import { resolveTenantLocale } from '../../services/tenant-locale.js';
import { canonicalProviderTaxId } from '../providers/tax-id.js';
import type { CriticalPurchaseContext, PurchaseContext } from './types.js';

const DIAN_NIT_CODE = '31';
const DANE_CITY_PATTERN = /^\d{5}$/;
const DANE_DEPARTMENT_PATTERN = /^\d{2}$/;
const UNMATERIALIZED_CANCEL_STATUSES = ['queued', 'retrying', 'blocked', 'dead_letter'] as const;

export interface PurchaseFiscalSummary {
  dseStatus: FiscalDocumentStatus | null;
  dseDocumentId: string | null;
  dseDocumentNumber: string | null;
  dseCuds: string | null;
  hasXml: boolean;
  supplierCufe: string | null;
  hasSupplierXml: boolean;
  adjustmentNoteCount: number;
  hasPendingIntent: boolean;
  providerIsElectronicInvoicer: boolean | null;
}

function emptyFiscalSummary(
  supplierCufe: string | null,
  providerIsElectronicInvoicer: boolean | null
): PurchaseFiscalSummary {
  return {
    dseStatus: null,
    dseDocumentId: null,
    dseDocumentNumber: null,
    dseCuds: null,
    hasXml: false,
    supplierCufe,
    hasSupplierXml: false,
    adjustmentNoteCount: 0,
    hasPendingIntent: false,
    providerIsElectronicInvoicer,
  };
}

/** Batch-load fiscal summary for a page of purchases without transferring raw XML blobs. */
export function getPurchaseFiscalSummaryMap(
  db: DatabaseInstance,
  tenantId: string,
  purchaseRows: ReadonlyArray<{
    id: string;
    supplierCufe: string | null;
    providerIsElectronicInvoicer: boolean | null;
  }>
): Map<string, PurchaseFiscalSummary> {
  const map = new Map<string, PurchaseFiscalSummary>();
  for (const row of purchaseRows) {
    map.set(row.id, emptyFiscalSummary(row.supplierCufe, row.providerIsElectronicInvoicer));
  }
  const purchaseIds = purchaseRows.map(r => r.id);
  if (purchaseIds.length === 0) return map;

  const docRows = db
    .select({
      id: fiscalDocuments.id,
      purchaseId: fiscalDocuments.purchaseId,
      kind: fiscalDocuments.kind,
      status: fiscalDocuments.status,
      documentNumber: fiscalDocuments.documentNumber,
      cufe: fiscalDocuments.cufe,
      xmlRef: fiscalDocuments.xmlRef,
    })
    .from(fiscalDocuments)
    .where(
      and(eq(fiscalDocuments.tenantId, tenantId), inArray(fiscalDocuments.purchaseId, purchaseIds))
    )
    .all();

  for (const doc of docRows) {
    if (!doc.purchaseId) continue;
    const summary = map.get(doc.purchaseId);
    if (!summary) continue;
    if (doc.kind === 'DSE') {
      summary.dseStatus = doc.status;
      summary.dseDocumentId = doc.id;
      summary.dseDocumentNumber = doc.documentNumber;
      summary.dseCuds = doc.cufe.startsWith('pending-') ? null : doc.cufe;
      summary.hasXml = Boolean(doc.xmlRef);
    } else if (doc.kind === 'NADS') {
      summary.adjustmentNoteCount += 1;
    }
  }

  const intentRows = db
    .select({
      purchaseId: fiscalEmissionIntents.purchaseId,
      status: fiscalEmissionIntents.status,
    })
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, tenantId),
        inArray(fiscalEmissionIntents.purchaseId, purchaseIds),
        ne(fiscalEmissionIntents.status, 'materialized')
      )
    )
    .all();
  for (const intent of intentRows) {
    if (!intent.purchaseId) continue;
    const summary = map.get(intent.purchaseId);
    if (summary) summary.hasPendingIntent = true;
  }

  const xmlRows = db
    .select({ purchaseId: purchaseSupplierXmls.purchaseId })
    .from(purchaseSupplierXmls)
    .where(
      and(
        eq(purchaseSupplierXmls.tenantId, tenantId),
        inArray(purchaseSupplierXmls.purchaseId, purchaseIds)
      )
    )
    .all();
  for (const row of xmlRows) {
    const summary = map.get(row.purchaseId);
    if (summary) summary.hasSupplierXml = true;
  }

  return map;
}

function loadProviderSellerSnapshot(
  db: DatabaseInstance,
  tenantId: string,
  providerId: string,
  options: { validateForDse: boolean }
): PurchaseSellerSnapshot {
  const row = db
    .select({
      id: providers.id,
      name: providers.name,
      taxId: providers.taxId,
      isElectronicInvoicer: providers.isElectronicInvoicer,
      taxIdTypeCode: providers.taxIdTypeCode,
      taxIdCheckDigit: providers.taxIdCheckDigit,
      isNonResident: providers.isNonResident,
      postalCode: providers.postalCode,
      countryCode: providers.countryCode,
      personType: providers.personType,
      email: providers.email,
      address: providers.address,
      cityName: cities.name,
      cityCode: cities.code,
      departmentName: departments.name,
      departmentCode: departments.code,
      countryName: countries.name,
      catalogCountryCode: countries.code,
    })
    .from(providers)
    .leftJoin(cities, eq(providers.cityId, cities.id))
    .leftJoin(departments, eq(cities.departmentId, departments.id))
    .leftJoin(countries, eq(departments.countryId, countries.id))
    .where(and(eq(providers.id, providerId), eq(providers.tenantId, tenantId)))
    .get();

  if (!row) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Provider not found' });
  }

  const rawTaxId = (row.taxId ?? '').trim();
  const taxIdTypeCode = (row.taxIdTypeCode ?? '').trim();
  const isNonResident = Boolean(row.isNonResident);

  if (options.validateForDse) {
    if (row.isElectronicInvoicer === true) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PURCHASE_PROVIDER_IS_ELECTRONIC_INVOICER',
        message: 'Electronic invoicer providers require an electronic invoice XML, not a DSE',
        details: { providerId: row.id },
      });
    }

    if (!rawTaxId || !taxIdTypeCode) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
        message: 'Provider tax ID and identification type are required for DSE',
        details: { providerId: row.id },
      });
    }

    const idTypeExists = db
      .select({ code: fiscalIdentificationTypes.code })
      .from(fiscalIdentificationTypes)
      .where(
        and(
          eq(fiscalIdentificationTypes.countryCode, 'CO'),
          eq(fiscalIdentificationTypes.code, taxIdTypeCode)
        )
      )
      .get();
    if (!idTypeExists) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
        message: `Unsupported DIAN identification type code: ${taxIdTypeCode}`,
        details: { providerId: row.id, taxIdTypeCode },
      });
    }

    const digitsOnly = rawTaxId.replace(/\D/g, '');
    if (digitsOnly === CONSUMIDOR_FINAL.taxId) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
        message: 'Consumidor final cannot be used as a DSE supplier',
        details: { providerId: row.id },
      });
    }

    if (!isNonResident) {
      if (taxIdTypeCode !== DIAN_NIT_CODE) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
          message: 'Colombian resident DSE suppliers require NIT (type code 31)',
          details: { providerId: row.id, taxIdTypeCode },
        });
      }
      const nitCheck = validateNit(
        row.taxIdCheckDigit ? `${rawTaxId}-${row.taxIdCheckDigit}` : rawTaxId
      );
      if (!nitCheck.valid) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
          message: 'Provider NIT failed DIAN verification',
          details: { providerId: row.id, taxId: rawTaxId },
        });
      }

      const cityCode = (row.cityCode ?? '').trim();
      const deptCode = (row.departmentCode ?? '').trim();
      const address = (row.address ?? '').trim();
      const postalCode = (row.postalCode ?? '').trim();
      if (
        !address ||
        !postalCode ||
        !DANE_CITY_PATTERN.test(cityCode) ||
        !DANE_DEPARTMENT_PATTERN.test(deptCode) ||
        !cityCode.startsWith(deptCode)
      ) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PURCHASE_PROVIDER_ADDRESS_INCOMPLETE',
          message:
            'Resident DSE supplier requires street address, postal code, and valid DANE city/department codes with matching 2-digit prefix',
          details: {
            providerId: row.id,
            hasAddress: Boolean(address),
            hasPostalCode: Boolean(postalCode),
            cityCode,
            departmentCode: deptCode,
          },
        });
      }
    } else {
      const foreignCountry = (row.countryCode ?? row.catalogCountryCode ?? '').trim().toUpperCase();
      const foreignCity = (row.cityName ?? '').trim();
      if (!foreignCountry || (!foreignCity && !(row.address ?? '').trim())) {
        throwServerError({
          trpcCode: 'BAD_REQUEST',
          errorCode: 'PURCHASE_PROVIDER_ADDRESS_INCOMPLETE',
          message: 'Non-resident DSE supplier requires city/address and country code',
          details: { providerId: row.id, foreignCountry, foreignCity },
        });
      }
    }
  }

  const normalizedTaxId =
    taxIdTypeCode === DIAN_NIT_CODE
      ? rawTaxId.replace(/\s*-\s*\d$/, '').replace(/\D/g, '')
      : rawTaxId;
  const resolvedCountryCode =
    (row.countryCode ?? row.catalogCountryCode ?? (isNonResident ? null : 'CO'))?.toUpperCase() ??
    'CO';

  return {
    taxId: normalizedTaxId || rawTaxId || '0',
    taxIdTypeCode: taxIdTypeCode || DIAN_NIT_CODE,
    name: row.name,
    email: row.email ?? null,
    address: row.address ?? null,
    city: row.cityName ?? null,
    department: row.departmentName ?? null,
    country: resolvedCountryCode,
    personType: row.personType ?? undefined,
    isNonResident,
    postalCode: row.postalCode ?? null,
    municipalityCode: row.cityCode ?? null,
    departmentCode: row.departmentCode ?? null,
    countryCode: resolvedCountryCode,
  };
}

function buildResolvedLinesFromPurchaseItems(
  items: ReadonlyArray<{
    productId: string;
    productName: string;
    productSku: string | null;
    unitStandardCode: string | null;
    quantity: number;
    costPerUnit: number;
    total: number;
  }>
): ResolvedLine[] {
  return items.map((item, idx) => ({
    lineNumber: idx + 1,
    productId: item.productId,
    productName: item.productName,
    productSku: item.productSku,
    unitMeasureCode: item.unitStandardCode?.trim() || 'EA',
    unitStandardCode: item.unitStandardCode?.trim() || 'EA',
    quantity: item.quantity,
    unitPrice: roundMoney(item.costPerUnit),
    discountAmount: 0,
    taxKind: 'iva' as const,
    taxRate: 0,
    taxAmount: 0,
    taxCategoryCode: '01',
    taxComponents: [
      {
        componentKey: 'purchase:01:0.000000',
        vatRateId: null,
        taxKind: 'iva',
        taxRate: 0,
        taxableAmount: roundMoney(item.total),
        taxAmount: 0,
        taxCategoryCode: '01',
        position: 0,
      },
    ],
    lineTotal: roundMoney(item.total),
  }));
}

/**
 * Queue an Electronic Support Document (DSE) for a completed purchase.
 * Idempotent: re-calling returns the existing intent/document without burning a consecutive.
 */
export async function emitSupportDocument(
  ctx: CriticalPurchaseContext,
  input: { purchaseId: string }
) {
  const locale = await resolveTenantLocale(ctx.db, ctx.tenantId);
  if (locale.countryCode !== 'CO') {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PURCHASE_DSE_UNSUPPORTED_COUNTRY',
      message: 'Electronic Support Documents are only supported for Colombia (CO) tenants',
      details: { countryCode: locale.countryCode },
    });
  }

  const purchase = ctx.db
    .select({
      id: purchases.id,
      providerId: purchases.providerId,
      siteId: purchases.siteId,
      status: purchases.status,
      subtotal: purchases.subtotal,
      total: purchases.total,
      supplierCufe: purchases.supplierCufe,
    })
    .from(purchases)
    .where(and(eq(purchases.id, input.purchaseId), eq(purchases.tenantId, ctx.tenantId)))
    .get();
  if (!purchase) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
  }
  if (purchase.status !== 'completed') {
    throw new TRPCError({
      code: 'BAD_REQUEST',
      message: 'Only completed purchases can emit a Support Document (DSE)',
    });
  }

  const existingSupplierXmlPre = ctx.db
    .select({ id: purchaseSupplierXmls.id })
    .from(purchaseSupplierXmls)
    .where(
      and(
        eq(purchaseSupplierXmls.tenantId, ctx.tenantId),
        eq(purchaseSupplierXmls.purchaseId, input.purchaseId)
      )
    )
    .get();
  if (purchase.supplierCufe || existingSupplierXmlPre) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'PURCHASE_PROVIDER_IS_ELECTRONIC_INVOICER',
      message:
        'Purchase already has a received supplier electronic invoice (CUFE/XML) and cannot emit a Support Document (DSE)',
      details: { purchaseId: input.purchaseId, supplierCufe: purchase.supplierCufe },
    });
  }

  const seller = loadProviderSellerSnapshot(ctx.db, ctx.tenantId, purchase.providerId, {
    validateForDse: true,
  });

  const preconditions = await loadPurchaseFiscalPreconditions(ctx.db, ctx.tenantId);
  if (!preconditions) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'FISCAL_PACK_NOT_AVAILABLE',
      message: 'Enable DIAN Colombia electronic invoicing before issuing a Support Document',
      details: { countryCode: locale.countryCode },
    });
  }

  const now = new Date().toISOString();

  const txResult = ctx.db.transaction(
    tx => {
      const current = tx
        .select({
          id: purchases.id,
          providerId: purchases.providerId,
          siteId: purchases.siteId,
          status: purchases.status,
          subtotal: purchases.subtotal,
          total: purchases.total,
          supplierCufe: purchases.supplierCufe,
        })
        .from(purchases)
        .where(and(eq(purchases.id, input.purchaseId), eq(purchases.tenantId, ctx.tenantId)))
        .get();
      if (!current) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
      }
      if (current.status !== 'completed') {
        throw new TRPCError({
          code: 'BAD_REQUEST',
          message: 'Only completed purchases can emit a Support Document (DSE)',
        });
      }

      const existingSupplierXml = tx
        .select({ id: purchaseSupplierXmls.id })
        .from(purchaseSupplierXmls)
        .where(
          and(
            eq(purchaseSupplierXmls.tenantId, ctx.tenantId),
            eq(purchaseSupplierXmls.purchaseId, input.purchaseId)
          )
        )
        .get();
      if (current.supplierCufe || existingSupplierXml) {
        throwServerError({
          trpcCode: 'CONFLICT',
          errorCode: 'PURCHASE_PROVIDER_IS_ELECTRONIC_INVOICER',
          message:
            'Purchase already has a received supplier electronic invoice (CUFE/XML) and cannot emit a Support Document (DSE)',
          details: { purchaseId: input.purchaseId, supplierCufe: current.supplierCufe },
        });
      }

      const existingIntent = tx
        .select({
          id: fiscalEmissionIntents.id,
          status: fiscalEmissionIntents.status,
          fiscalDocumentId: fiscalEmissionIntents.fiscalDocumentId,
        })
        .from(fiscalEmissionIntents)
        .where(
          and(
            eq(fiscalEmissionIntents.tenantId, ctx.tenantId),
            eq(fiscalEmissionIntents.source, 'purchase'),
            eq(fiscalEmissionIntents.sourceId, input.purchaseId),
            eq(fiscalEmissionIntents.kind, 'DSE')
          )
        )
        .get();
      if (existingIntent) {
        const res = {
          purchaseId: input.purchaseId,
          intentId: existingIntent.id,
          intentStatus: existingIntent.status,
          fiscalDocumentId: existingIntent.fiscalDocumentId,
          alreadyQueued: true,
        };
        ctx.completeInTransaction(tx as unknown as typeof ctx.db, res);
        return { res, wakeWorker: existingIntent.status === 'queued' };
      }

      const existingDoc = tx
        .select({ id: fiscalDocuments.id, status: fiscalDocuments.status })
        .from(fiscalDocuments)
        .where(
          and(
            eq(fiscalDocuments.tenantId, ctx.tenantId),
            eq(fiscalDocuments.source, 'purchase'),
            eq(fiscalDocuments.sourceId, input.purchaseId),
            eq(fiscalDocuments.kind, 'DSE')
          )
        )
        .get();
      if (existingDoc) {
        const res = {
          purchaseId: input.purchaseId,
          intentId: null as string | null,
          intentStatus: 'materialized' as const,
          fiscalDocumentId: existingDoc.id,
          alreadyQueued: true,
        };
        ctx.completeInTransaction(tx as unknown as typeof ctx.db, res);
        return { res, wakeWorker: false };
      }

      const rawItems = tx
        .select({
          productId: purchaseItems.productId,
          productName: products.name,
          productSku: products.sku,
          unitStandardCode: units.standardCode,
          quantity: purchaseItems.quantity,
          costPerUnit: purchaseItems.costPerUnit,
          total: purchaseItems.total,
        })
        .from(purchaseItems)
        .innerJoin(
          products,
          and(eq(purchaseItems.productId, products.id), eq(products.tenantId, ctx.tenantId))
        )
        .innerJoin(units, and(eq(purchaseItems.unitId, units.id), eq(units.tenantId, ctx.tenantId)))
        .where(eq(purchaseItems.purchaseId, input.purchaseId))
        .all();

      const lines = buildResolvedLinesFromPurchaseItems(rawItems);
      const subtotal = roundMoney(lines.reduce((sum, l) => sum + l.lineTotal, 0));

      const prepared = buildPurchaseFiscalIntentInTx(tx, {
        preconditions,
        tenantId: ctx.tenantId,
        userId: ctx.user.id,
        purchaseId: input.purchaseId,
        siteId: current.siteId,
        source: 'purchase',
        sourceId: input.purchaseId,
        kind: 'DSE',
        seller,
        amounts: {
          subtotal,
          taxAmount: 0,
          discountAmount: 0,
          tipAmount: 0,
          serviceChargeAmount: 0,
          total: subtotal,
        },
        lines,
        requestedAt: now,
      });

      const intentId = insertFiscalIntentInTransaction(tx, prepared);
      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'fiscal.dse.requested',
        resourceType: 'purchase',
        resourceId: input.purchaseId,
        after: { intentId, status: prepared.status },
        metadata: { siteId: current.siteId },
        operationId: ctx.envelope.operationId,
      });

      const res = {
        purchaseId: input.purchaseId,
        intentId,
        intentStatus: prepared.status,
        fiscalDocumentId: null as string | null,
        alreadyQueued: false,
      };
      ctx.completeInTransaction(tx as unknown as typeof ctx.db, res);
      return { res, wakeWorker: prepared.status === 'queued' };
    },
    { behavior: 'immediate' }
  );

  if (txResult.wakeWorker) {
    getDefaultFiscalWorker()
      ?.tickOnce(ctx.tenantId)
      .catch(() => {
        /* swallow */
      });
  }

  return txResult.res;
}

/** Pure read of the DSE, NADS notes, and active intents for a purchase. */
export function querySupportDocumentStatus(ctx: PurchaseContext, input: { purchaseId: string }) {
  const purchase = ctx.db
    .select({
      id: purchases.id,
      supplierCufe: purchases.supplierCufe,
    })
    .from(purchases)
    .where(and(eq(purchases.id, input.purchaseId), eq(purchases.tenantId, ctx.tenantId)))
    .get();
  if (!purchase) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
  }

  const docs = ctx.db
    .select({
      id: fiscalDocuments.id,
      purchaseId: fiscalDocuments.purchaseId,
      source: fiscalDocuments.source,
      sourceId: fiscalDocuments.sourceId,
      kind: fiscalDocuments.kind,
      documentNumber: fiscalDocuments.documentNumber,
      cufe: fiscalDocuments.cufe,
      status: fiscalDocuments.status,
      originalCufe: fiscalDocuments.originalCufe,
      subtotal: fiscalDocuments.subtotal,
      taxAmount: fiscalDocuments.taxAmount,
      totalAmount: fiscalDocuments.totalAmount,
      currencyCode: fiscalDocuments.currencyCode,
      emittedAt: fiscalDocuments.emittedAt,
      xmlRef: fiscalDocuments.xmlRef,
      retries: fiscalDocuments.retries,
    })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, ctx.tenantId),
        eq(fiscalDocuments.purchaseId, input.purchaseId)
      )
    )
    .orderBy(desc(fiscalDocuments.emittedAt))
    .all();

  const dseRaw = docs.find(doc => doc.kind === 'DSE') ?? null;
  const adjustmentNotes = docs
    .filter(doc => doc.kind === 'NADS')
    .map(({ xmlRef, ...doc }) => ({ ...doc, hasXml: Boolean(xmlRef) }));

  const intents = ctx.db
    .select({
      id: fiscalEmissionIntents.id,
      kind: fiscalEmissionIntents.kind,
      source: fiscalEmissionIntents.source,
      sourceId: fiscalEmissionIntents.sourceId,
      status: fiscalEmissionIntents.status,
      attempts: fiscalEmissionIntents.attempts,
      lastError: fiscalEmissionIntents.lastError,
      createdAt: fiscalEmissionIntents.createdAt,
      updatedAt: fiscalEmissionIntents.updatedAt,
    })
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, ctx.tenantId),
        eq(fiscalEmissionIntents.purchaseId, input.purchaseId),
        ne(fiscalEmissionIntents.status, 'materialized')
      )
    )
    .orderBy(desc(fiscalEmissionIntents.createdAt))
    .all();

  const supplierXmlMeta = ctx.db
    .select({ id: purchaseSupplierXmls.id })
    .from(purchaseSupplierXmls)
    .where(
      and(
        eq(purchaseSupplierXmls.tenantId, ctx.tenantId),
        eq(purchaseSupplierXmls.purchaseId, input.purchaseId)
      )
    )
    .get();

  return {
    purchaseId: input.purchaseId,
    dseDocument: dseRaw
      ? {
          id: dseRaw.id,
          purchaseId: dseRaw.purchaseId,
          kind: dseRaw.kind,
          documentNumber: dseRaw.documentNumber,
          cufe: dseRaw.cufe,
          status: dseRaw.status,
          subtotal: dseRaw.subtotal,
          taxAmount: dseRaw.taxAmount,
          totalAmount: dseRaw.totalAmount,
          currencyCode: dseRaw.currencyCode,
          emittedAt: dseRaw.emittedAt,
          retries: dseRaw.retries,
          hasXml: Boolean(dseRaw.xmlRef),
        }
      : null,
    adjustmentNotes,
    activeIntents: intents.map(({ lastError, ...intent }) => ({
      ...intent,
      reason:
        lastError && typeof lastError === 'object' && typeof lastError.reason === 'string'
          ? lastError.reason
          : null,
    })),
    supplierCufe: purchase.supplierCufe ?? null,
    hasSupplierXml: Boolean(supplierXmlMeta),
  };
}

/** Mark awaiting_confirmation outbox rows for a purchase DSE/NADS due now and wake fiscal worker. */
export function refreshSupportDocumentStatus(ctx: PurchaseContext, input: { purchaseId: string }) {
  const now = new Date().toISOString();
  const refreshedCount = ctx.db.transaction(
    tx => {
      const purchase = tx
        .select({ id: purchases.id })
        .from(purchases)
        .where(and(eq(purchases.id, input.purchaseId), eq(purchases.tenantId, ctx.tenantId)))
        .get();
      if (!purchase) {
        throw new TRPCError({ code: 'NOT_FOUND', message: 'Purchase not found' });
      }

      const docs = tx
        .select({ id: fiscalDocuments.id })
        .from(fiscalDocuments)
        .where(
          and(
            eq(fiscalDocuments.tenantId, ctx.tenantId),
            eq(fiscalDocuments.purchaseId, input.purchaseId)
          )
        )
        .all();
      const docIds = docs.map(d => d.id);
      if (docIds.length === 0) return 0;

      const updated = tx
        .update(fiscalOutbox)
        .set({ nextRetryAt: now, updatedAt: now })
        .where(
          and(
            eq(fiscalOutbox.tenantId, ctx.tenantId),
            inArray(fiscalOutbox.fiscalDocumentId, docIds),
            inArray(fiscalOutbox.status, ['awaiting_confirmation', 'retrying', 'queued'])
          )
        )
        .run();

      writeAuditLog({
        tx,
        tenantId: ctx.tenantId,
        actorId: ctx.user.id,
        action: 'fiscal.dse.status_refresh_requested',
        resourceType: 'purchase',
        resourceId: input.purchaseId,
        metadata: { refreshedOutboxRows: updated.changes },
      });
      return updated.changes;
    },
    { behavior: 'immediate' }
  );

  getDefaultFiscalWorker()
    ?.tickOnce(ctx.tenantId)
    .catch(() => {
      /* swallow */
    });

  return { purchaseId: input.purchaseId, refreshedOutboxRows: refreshedCount };
}

/**
 * Synchronous in-tx DSE/NADS lifecycle handler called from `returnPurchase` and `voidPurchase`.
 *
 * - Void / one-shot full return: deletes an unmaterialized DSE intent with audit log;
 *   if DSE is materializing or already materialized, enqueues NADS concept '2'.
 * - Partial return: keeps any DSE intent in any state and enqueues dependent NADS concept '1'.
 */
export function handlePurchaseDseOnReturnOrVoidInTx(
  tx: DatabaseInstance,
  args: {
    preconditions: PurchaseFiscalPreconditions | null;
    tenantId: string;
    userId: string;
    purchaseId: string;
    siteId: string;
    providerId: string;
    mode: 'void' | 'full_return' | 'partial_return';
    sourceId: string;
    reason?: string | undefined;
    requestedAt: string;
    items: ReadonlyArray<{
      productId: string;
      productName: string;
      productSku: string | null;
      unitStandardCode: string | null;
      quantity: number;
      costPerUnit: number;
      total: number;
    }>;
  }
): { wakeWorker: boolean } {
  const { tenantId, userId, purchaseId, mode } = args;
  const dseDoc = resolveOriginalPurchaseFiscalDocument(tx, tenantId, purchaseId);
  const dseIntent = tx
    .select()
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, tenantId),
        eq(fiscalEmissionIntents.source, 'purchase'),
        eq(fiscalEmissionIntents.sourceId, purchaseId),
        eq(fiscalEmissionIntents.kind, 'DSE')
      )
    )
    .get();

  // No DSE was ever requested for this purchase: nothing fiscal to do.
  if (!dseDoc && !dseIntent) {
    return { wakeWorker: false };
  }

  // Void or one-shot full return: delete unmaterialized DSE intent atomically.
  if (
    (mode === 'void' || mode === 'full_return') &&
    !dseDoc &&
    dseIntent &&
    dseIntent.fiscalDocumentId === null &&
    (UNMATERIALIZED_CANCEL_STATUSES as readonly string[]).includes(dseIntent.status)
  ) {
    tx.delete(fiscalEmissionIntents)
      .where(
        and(
          eq(fiscalEmissionIntents.id, dseIntent.id),
          eq(fiscalEmissionIntents.tenantId, tenantId),
          isNull(fiscalEmissionIntents.fiscalDocumentId)
        )
      )
      .run();
    writeAuditLog({
      tx,
      tenantId,
      actorId: userId,
      action: 'fiscal.dse.intent_cancelled',
      resourceType: 'fiscal_emission_intent',
      resourceId: dseIntent.id,
      before: { status: dseIntent.status, purchaseId },
      after: null,
      metadata: { purchaseId, mode },
    });
    return { wakeWorker: false };
  }

  if (!args.preconditions) {
    return { wakeWorker: false };
  }

  const seller: PurchaseSellerSnapshot = dseDoc
    ? {
        taxId: dseDoc.buyerTaxId,
        taxIdTypeCode: dseDoc.buyerTaxIdTypeCode,
        name: dseDoc.buyerName,
        email: dseDoc.buyerEmail,
        address: dseDoc.buyerAddress,
        city: dseDoc.buyerCity,
        department: dseDoc.buyerDepartment,
        country: dseDoc.buyerCountry,
        ...dseDoc.buyerProfile,
      }
    : loadProviderSellerSnapshot(tx, tenantId, args.providerId, { validateForDse: false });

  const lines = buildResolvedLinesFromPurchaseItems(args.items);
  const subtotal = roundMoney(lines.reduce((sum, l) => sum + l.lineTotal, 0));
  const correctionConceptCode = mode === 'partial_return' ? '1' : '2';

  const prepared = buildPurchaseFiscalIntentInTx(tx, {
    preconditions: args.preconditions,
    tenantId,
    userId,
    purchaseId,
    siteId: args.siteId,
    source: mode === 'void' ? 'void' : 'purchase_return',
    sourceId: args.sourceId,
    kind: 'NADS',
    seller,
    amounts: {
      subtotal,
      taxAmount: 0,
      discountAmount: 0,
      tipAmount: 0,
      serviceChargeAmount: 0,
      total: subtotal,
    },
    lines,
    requestedAt: args.requestedAt,
    originalCufe: dseDoc && !dseDoc.cufe.startsWith('pending-') ? dseDoc.cufe : undefined,
    correctionConceptCode,
    correctionDescription: args.reason,
    reasonCode: args.reason,
  });

  insertFiscalIntentInTransaction(tx, prepared);
  return { wakeWorker: prepared.status === 'queued' };
}

/** Strictly read-only supplier XML parse + tenant catalog matching. */
export function parseSupplierXmlForTenant(db: DatabaseInstance, tenantId: string, rawXml: string) {
  const parsed = parseColombiaSupplierXml(rawXml);

  const tenantRow = db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const coSettings = readCoFiscalSettings((tenantRow?.settings ?? {}) as Record<string, unknown>);
  const tenantNit = coSettings.nit
    ? coSettings.nit.replace(/\s*-\s*\d$/, '').replace(/\D/g, '')
    : '';
  const customerNitMismatch =
    Boolean(tenantNit) && Boolean(parsed.acquirer.nit) && tenantNit !== parsed.acquirer.nit;

  const activeProviders = db
    .select({
      id: providers.id,
      name: providers.name,
      taxId: providers.taxId,
      taxIdTypeCode: providers.taxIdTypeCode,
      isElectronicInvoicer: providers.isElectronicInvoicer,
    })
    .from(providers)
    .where(and(eq(providers.tenantId, tenantId), eq(providers.isActive, true)))
    .all();

  const targetTaxId = canonicalProviderTaxId(
    parsed.supplier.taxId,
    parsed.supplier.taxIdTypeCode ?? '31'
  );
  const targetName = parsed.supplier.name.trim().toLowerCase();
  const matchedProvider =
    (targetTaxId
      ? activeProviders.find(p => canonicalProviderTaxId(p.taxId, p.taxIdTypeCode) === targetTaxId)
      : undefined) ??
    activeProviders.find(p => p.name.trim().toLowerCase() === targetName) ??
    null;

  const duplicatePurchase = db
    .select({ id: purchases.id, purchaseNumber: purchases.purchaseNumber })
    .from(purchases)
    .where(
      and(
        eq(purchases.tenantId, tenantId),
        eq(purchases.supplierCufe, parsed.cufe),
        ne(purchases.status, 'voided')
      )
    )
    .get();

  const tenantProducts = db
    .select({
      id: products.id,
      name: products.name,
      sku: products.sku,
      barcode: products.barcode,
      tracksLots: products.tracksLots,
      tracksSerials: products.tracksSerials,
    })
    .from(products)
    .where(
      and(
        eq(products.tenantId, tenantId),
        eq(products.isActive, true),
        eq(products.tracksStock, true)
      )
    )
    .all();

  const productUnitRows = db
    .select({
      productId: unitXProduct.productId,
      unitId: units.id,
      unitName: units.name,
      unitAbbreviation: units.abbreviation,
      unitStandardCode: units.standardCode,
      equivalence: unitXProduct.equivalence,
      isBase: unitXProduct.isBase,
    })
    .from(unitXProduct)
    .innerJoin(
      products,
      and(
        eq(unitXProduct.productId, products.id),
        eq(products.tenantId, tenantId),
        eq(products.isActive, true),
        eq(products.tracksStock, true)
      )
    )
    .innerJoin(
      units,
      and(eq(unitXProduct.unitId, units.id), eq(units.tenantId, tenantId), eq(units.isActive, true))
    )
    .all();

  const unitsByProductId = new Map<string, (typeof productUnitRows)[number][]>();
  for (const row of productUnitRows) {
    const list = unitsByProductId.get(row.productId);
    if (list) list.push(row);
    else unitsByProductId.set(row.productId, [row]);
  }

  const bySku = new Map<string, (typeof tenantProducts)[number]>();
  const byName = new Map<string, (typeof tenantProducts)[number]>();
  for (const p of tenantProducts) {
    if (p.sku) bySku.set(p.sku.trim().toLowerCase(), p);
    if (p.barcode) bySku.set(p.barcode.trim().toLowerCase(), p);
    byName.set(p.name.trim().toLowerCase(), p);
  }

  return {
    cufe: parsed.cufe,
    invoiceNumber: parsed.invoiceNumber,
    issueDate: parsed.issueDate,
    currency: parsed.currency,
    currencyMismatch: parsed.currencyMismatch,
    customerNitMismatch,
    isDuplicateCufe: Boolean(duplicatePurchase),
    duplicatePurchaseNumber: duplicatePurchase?.purchaseNumber ?? null,
    supplier: parsed.supplier,
    acquirer: parsed.acquirer,
    matchedProvider: matchedProvider
      ? {
          id: matchedProvider.id,
          name: matchedProvider.name,
          taxId: matchedProvider.taxId,
          isElectronicInvoicer: matchedProvider.isElectronicInvoicer,
        }
      : null,
    subtotal: parsed.subtotal,
    taxAmount: parsed.taxAmount,
    total: parsed.total,
    lines: parsed.lines.map(line => {
      const matchedProduct =
        (line.sku ? bySku.get(line.sku.trim().toLowerCase()) : undefined) ??
        byName.get(line.description.trim().toLowerCase()) ??
        null;
      const assignedUnits = matchedProduct ? (unitsByProductId.get(matchedProduct.id) ?? []) : [];
      const normalizedUnitCode = line.unitCode ? line.unitCode.trim().toUpperCase() : null;
      const matchedUnit =
        (normalizedUnitCode
          ? assignedUnits.find(
              u =>
                u.unitStandardCode?.trim().toUpperCase() === normalizedUnitCode ||
                u.unitAbbreviation.trim().toUpperCase() === normalizedUnitCode
            )
          : undefined) ??
        assignedUnits.find(u => u.isBase) ??
        assignedUnits[0] ??
        null;
      return {
        ...line,
        matchedProduct: matchedProduct
          ? {
              id: matchedProduct.id,
              name: matchedProduct.name,
              sku: matchedProduct.sku,
              tracksLots: matchedProduct.tracksLots,
              tracksSerials: matchedProduct.tracksSerials,
            }
          : null,
        matchedUnit: matchedUnit
          ? {
              id: matchedUnit.unitId,
              name: matchedUnit.unitName,
              abbreviation: matchedUnit.unitAbbreviation,
              equivalence: matchedUnit.equivalence,
            }
          : null,
      };
    }),
  };
}

/** Lazy tenant-scoped read of the raw supplier XML attached to a purchase. */
export function getSupplierXml(ctx: PurchaseContext, input: { purchaseId: string }) {
  const row = ctx.db
    .select({
      purchaseId: purchaseSupplierXmls.purchaseId,
      cufe: purchaseSupplierXmls.cufe,
      payload: purchaseSupplierXmls.payload,
      sizeBytes: purchaseSupplierXmls.sizeBytes,
      createdAt: purchaseSupplierXmls.createdAt,
    })
    .from(purchaseSupplierXmls)
    .where(
      and(
        eq(purchaseSupplierXmls.tenantId, ctx.tenantId),
        eq(purchaseSupplierXmls.purchaseId, input.purchaseId)
      )
    )
    .get();
  if (!row) {
    throw new TRPCError({ code: 'NOT_FOUND', message: 'Supplier XML not found for this purchase' });
  }
  return {
    purchaseId: row.purchaseId,
    cufe: row.cufe,
    xml: Buffer.from(row.payload).toString('utf8'),
    sizeBytes: row.sizeBytes,
    createdAt: row.createdAt,
  };
}
