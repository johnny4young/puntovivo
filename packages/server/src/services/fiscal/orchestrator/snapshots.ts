/**
 * Fiscal orchestrator — buyer + line snapshots ( split).
 *
 * Materializes the buyer (customer or CONSUMIDOR_FINAL) + the sale lines at
 * emission time; the document freezes these (DIAN 165/2023 CUFE rule).
 * Tenant-scoped. Called BEFORE the write transaction in emit/enqueue.
 *
 * @module services/fiscal/orchestrator/snapshots
 */
import { and, eq, inArray, or, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  cashSessions,
  customerLedgerEntries,
  customers,
  fiscalIdentificationTypes,
  identificationTypes,
  personTypes,
  products,
  regimeTypes,
  saleReturnItems,
  saleReturnItemTaxComponents,
  saleReturns,
  saleItems,
  saleItemPromotions,
  saleItemTaxComponents,
  salePayments,
  sales,
  sites,
  units,
  users,
} from '../../../db/schema.js';
import { roundMoney } from '../../../lib/money.js';
import { CONSUMIDOR_FINAL } from '../cufe.js';
import type { FiscalBuyerProfile, FiscalPosRegister } from '../adapter.js';
import type { ResolvedBuyer, ResolvedLine } from './types.js';
import type { FiscalDocumentSource } from '../../../db/schema.js';
import { abbrToDianCode } from './helpers.js';
import { inferHistoricalPriceIncludesTax, resolveFiscalLineDiscountAmount } from './tax-lines.js';
import { throwServerError } from '../../../lib/errorCodes.js';

/** The customer form stores the catalog code and older rows the id, so a lookup accepts both. */
function readCatalogCode(
  tx: DatabaseInstance,
  tenantId: string,
  table: typeof identificationTypes | typeof personTypes | typeof regimeTypes,
  reference: string | null
): string | null {
  if (!reference) return null;
  return (
    tx
      .select({ code: table.code })
      .from(table)
      .where(
        and(eq(table.tenantId, tenantId), or(eq(table.id, reference), eq(table.code, reference)))
      )
      .get()?.code ?? null
  );
}

/** Codes of the seeded catalogs. A tenant can add its own, whose meaning is unknown here. */
const PERSON_TYPE_BY_CODE: Record<string, FiscalBuyerProfile['personType']> = {
  natural: 'natural',
  juridica: 'legal',
};
const VAT_RESPONSIBLE_BY_CODE: Record<string, boolean> = {
  '48': true,
  '49': false,
  common: true,
  responsable_iva: true,
  simplified: false,
  no_responsable_iva: false,
};

/** Person type and VAT regime of a customer, undefined when the record does not say. */
export function resolveBuyerProfile(
  tx: DatabaseInstance,
  tenantId: string,
  customer: Pick<typeof customers.$inferSelect, 'personTypeId' | 'regimeTypeId'>
): FiscalBuyerProfile {
  const personCode = readCatalogCode(tx, tenantId, personTypes, customer.personTypeId);
  const regimeCode = readCatalogCode(tx, tenantId, regimeTypes, customer.regimeTypeId);
  return {
    personType: personCode ? PERSON_TYPE_BY_CODE[personCode] : undefined,
    vatResponsible: regimeCode ? VAT_RESPONSIBLE_BY_CODE[regimeCode] : undefined,
  };
}

export async function resolveBuyer(
  tx: DatabaseInstance,
  tenantId: string,
  customerId: string | null
): Promise<ResolvedBuyer> {
  if (!customerId) {
    return {
      customerId: null,
      taxId: CONSUMIDOR_FINAL.taxId,
      taxIdTypeCode: CONSUMIDOR_FINAL.taxIdTypeCode,
      name: CONSUMIDOR_FINAL.name,
      email: null,
      address: null,
      city: null,
      department: null,
      country: null,
    };
  }

  const row = await tx
    .select({
      id: customers.id,
      name: customers.name,
      email: customers.email,
      address: customers.address,
      city: customers.city,
      state: customers.state,
      country: customers.country,
      taxId: customers.taxId,
      identificationTypeId: customers.identificationTypeId,
      personTypeId: customers.personTypeId,
      regimeTypeId: customers.regimeTypeId,
    })
    .from(customers)
    .where(and(eq(customers.id, customerId), eq(customers.tenantId, tenantId)))
    .get();

  if (!row) {
    // Customer was deleted between sale creation and emission; fall
    // back to consumidor final so the emission does not block the
    // sale lifecycle.
    return {
      customerId: null,
      taxId: CONSUMIDOR_FINAL.taxId,
      taxIdTypeCode: CONSUMIDOR_FINAL.taxIdTypeCode,
      name: CONSUMIDOR_FINAL.name,
      email: null,
      address: null,
      city: null,
      department: null,
      country: null,
    };
  }

  let taxIdTypeCode = abbrToDianCode(
    readCatalogCode(tx, tenantId, identificationTypes, row.identificationTypeId)
  );

  // Sanity: confirm the resolved code exists in the global catalog so
  // the composite FK on `fiscal_documents.(buyer_country_code,
  // buyer_tax_id_type_code)` does not fail.  — the orchestrator
  // emits DIAN documents (Colombia) today; multi-country support
  // arrives with  /  when the adapter routes carry the
  // tenant locale through. Until then, hard-code 'CO' for the lookup.
  const buyerCountryCode = 'CO';
  const catalog = await tx
    .select({ code: fiscalIdentificationTypes.code })
    .from(fiscalIdentificationTypes)
    .where(
      and(
        eq(fiscalIdentificationTypes.countryCode, buyerCountryCode),
        eq(fiscalIdentificationTypes.code, taxIdTypeCode)
      )
    )
    .get();
  if (!catalog) {
    taxIdTypeCode = '13';
  }

  // The generic consumidor final ID is always type 13, whatever type the customer carries.
  const taxId = row.taxId?.trim() ? row.taxId : null;
  const isConsumidorFinal = !taxId || taxId.replace(/\D/g, '') === CONSUMIDOR_FINAL.taxId;
  return {
    customerId: row.id,
    taxId: taxId ?? CONSUMIDOR_FINAL.taxId,
    taxIdTypeCode: isConsumidorFinal ? CONSUMIDOR_FINAL.taxIdTypeCode : taxIdTypeCode,
    name: row.name,
    email: row.email,
    address: row.address,
    city: row.city,
    department: row.state,
    country: row.country,
    ...resolveBuyerProfile(tx, tenantId, row),
  };
}

/** Distinct tenders that settled part of a sale. */
export function distinctPaymentMethods(
  tenders: ReadonlyArray<{ method: string; amount: number }>
): string[] {
  return [...new Set(tenders.filter(tender => tender.amount > 0).map(tender => tender.method))];
}

export function resolvePaymentMethods(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string
): string[] {
  return distinctPaymentMethods(
    tx
      .select({ method: salePayments.method, amount: salePayments.amount })
      .from(salePayments)
      .where(and(eq(salePayments.saleId, saleId), eq(salePayments.tenantId, tenantId)))
      .orderBy(salePayments.createdAt, salePayments.id)
      .all()
  );
}

/** Due date the sale's receivable took, or undefined when the customer had no credit term. */
export function resolveCreditDueDate(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string
): string | undefined {
  const row = tx
    .select({ dueDate: customerLedgerEntries.dueDate })
    .from(sales)
    .innerJoin(
      customerLedgerEntries,
      and(
        eq(customerLedgerEntries.tenantId, tenantId),
        eq(customerLedgerEntries.customerId, sales.customerId),
        eq(customerLedgerEntries.referenceSaleId, sales.id),
        // The unary plus keeps SQLite on the customer index, with or without statistics.
        sql`+${customerLedgerEntries.kind} = 'sale'`
      )
    )
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, tenantId)))
    .get();
  return row?.dueDate ?? undefined;
}

/** Drawer, cashier and site that rang the sale, or undefined for a sale without a drawer. */
export function resolvePosRegister(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string
): FiscalPosRegister | undefined {
  return tx
    .select({
      registerName: cashSessions.registerName,
      cashierName: users.name,
      siteName: sites.name,
    })
    .from(sales)
    .innerJoin(
      cashSessions,
      and(eq(cashSessions.id, sales.cashSessionId), eq(cashSessions.tenantId, tenantId))
    )
    .leftJoin(users, and(eq(users.id, cashSessions.cashierId), eq(users.tenantId, tenantId)))
    .leftJoin(sites, and(eq(sites.id, cashSessions.siteId), eq(sites.tenantId, tenantId)))
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, tenantId)))
    .get();
}

export async function resolveLines(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string
): Promise<ResolvedLine[]> {
  const rows = await tx
    .select({
      id: saleItems.id,
      productId: saleItems.productId,
      productNameSnapshot: saleItems.productNameSnapshot,
      productSkuSnapshot: saleItems.productSkuSnapshot,
      quantity: saleItems.quantity,
      unitPrice: saleItems.unitPrice,
      discount: saleItems.discount,
      taxRate: saleItems.taxRate,
      taxKind: saleItems.taxKind,
      taxAmount: saleItems.taxAmount,
      total: saleItems.total,
      // UN/ECE unit code for the UBL unitCode / CFDI ClaveUnidad.
      // The sale-time snapshot wins; the live unit catalog is only the
      // fallback for pre-snapshot rows. LEFT join: a missing or legacy
      // unit must not drop the line from a legal document - it just
      // falls back to the EA default.
      frozenUnitStandardCode: saleItems.unitStandardCode,
      liveUnitStandardCode: units.standardCode,
    })
    .from(saleItems)
    .innerJoin(products, eq(saleItems.productId, products.id))
    // The tenant predicate lives in the ON clause, NOT the WHERE: in the
    // WHERE it would degrade the LEFT join to INNER and drop lines with
    // a null/legacy unit from a legal document. In the ON clause a
    // corrupt cross-tenant unitId simply degrades to the EA fallback.
    .leftJoin(units, and(eq(saleItems.unitId, units.id), eq(units.tenantId, tenantId)))
    .where(and(eq(saleItems.saleId, saleId), eq(products.tenantId, tenantId)))
    // Line numbers on a legal document must not depend on scan order;
    // sale_items has no createdAt, so the id is the stable tiebreaker.
    .orderBy(saleItems.id)
    .all();

  const componentRows =
    rows.length === 0
      ? []
      : await tx
          .select({
            saleItemId: saleItemTaxComponents.saleItemId,
            componentKey: saleItemTaxComponents.componentKey,
            vatRateId: saleItemTaxComponents.vatRateId,
            taxKind: saleItemTaxComponents.taxKind,
            taxRate: saleItemTaxComponents.taxRate,
            taxableAmount: saleItemTaxComponents.taxableAmount,
            taxAmount: saleItemTaxComponents.taxAmount,
            position: saleItemTaxComponents.position,
          })
          .from(saleItemTaxComponents)
          .where(
            and(
              eq(saleItemTaxComponents.tenantId, tenantId),
              inArray(
                saleItemTaxComponents.saleItemId,
                rows.map(row => row.id)
              )
            )
          )
          .orderBy(saleItemTaxComponents.saleItemId, saleItemTaxComponents.position)
          .all();
  const componentsByLine = new Map<string, typeof componentRows>();
  for (const component of componentRows) {
    const group = componentsByLine.get(component.saleItemId) ?? [];
    group.push(component);
    componentsByLine.set(component.saleItemId, group);
  }

  const promotionRows =
    rows.length === 0
      ? []
      : tx
          .select({
            saleItemId: saleItemPromotions.saleItemId,
            discountAmount: saleItemPromotions.discountAmount,
          })
          .from(saleItemPromotions)
          .where(
            and(
              eq(saleItemPromotions.tenantId, tenantId),
              inArray(
                saleItemPromotions.saleItemId,
                rows.map(row => row.id)
              )
            )
          )
          .all();
  const promoDiscountByLine = new Map<string, number>();
  for (const promoRow of promotionRows) {
    promoDiscountByLine.set(
      promoRow.saleItemId,
      roundMoney((promoDiscountByLine.get(promoRow.saleItemId) ?? 0) + promoRow.discountAmount)
    );
  }
  const salePricingRow = tx
    .select({ priceIncludesTax: sales.priceIncludesTax })
    .from(sales)
    .where(and(eq(sales.id, saleId), eq(sales.tenantId, tenantId)))
    .get();
  const priceIncludesTax =
    salePricingRow?.priceIncludesTax ??
    inferHistoricalPriceIncludesTax(
      rows.map(row => ({
        unitPrice: row.unitPrice,
        quantity: row.quantity,
        discountPercent: row.discount ?? 0,
        lineTotal: row.total,
        taxAmount: row.taxAmount ?? 0,
        hasPromotions: promoDiscountByLine.has(row.id),
        promotionDiscountAmount: promoDiscountByLine.get(row.id),
      }))
    );

  return rows.map((row, index) => {
    // Same gross-first rounding order as splitLineTax, so the frozen
    // document discount reconciles with the line total AND satisfies the
    // 2-decimal CHECK on fiscal_document_items - a raw float here would
    // abort the whole enqueue transaction for any non-cent-clean percent.
    const discountAmount = resolveFiscalLineDiscountAmount({
      unitPrice: row.unitPrice,
      quantity: row.quantity,
      discountPercent: row.discount ?? 0,
      lineTotal: row.total,
      taxAmount: row.taxAmount ?? 0,
      priceIncludesTax,
      hasPromotions: promoDiscountByLine.has(row.id),
    });
    return {
      lineNumber: index + 1,
      productId: row.productId,
      // Verbatim, nulls included. The live catalog used to fill these in,
      // which froze today's name onto a document attesting to what was sold
      // -- and the second fallback could put the literal string
      // 'Unknown product' on an invoice. A line with no recorded name is
      // blocked by prepareSaleFiscalIntent and refused by toAdapterLines;
      // neither of those can happen if this hands them a fabricated string.
      productName: row.productNameSnapshot,
      productSku: row.productSkuSnapshot,
      quantity: row.quantity,
      unitPrice: row.unitPrice,
      discountAmount,
      taxRate: row.taxRate ?? 0,
      taxKind: row.taxKind,
      taxAmount: row.taxAmount ?? 0,
      taxComponents: componentsByLine.get(row.id) ?? [
        {
          saleItemId: row.id,
          componentKey: `legacy:${row.taxKind}:${Number(row.taxRate ?? 0).toFixed(6)}`,
          vatRateId: null,
          taxKind: row.taxKind,
          taxRate: row.taxRate ?? 0,
          taxableAmount: roundMoney(row.total - (row.taxAmount ?? 0)),
          taxAmount: row.taxAmount ?? 0,
          position: 0,
        },
      ],
      lineTotal: row.total,
      unitStandardCode: row.frozenUnitStandardCode ?? row.liveUnitStandardCode ?? null,
    };
  });
}

async function resolveReturnLines(
  tx: DatabaseInstance,
  tenantId: string,
  saleReturnId: string
): Promise<ResolvedLine[]> {
  const rows = await tx
    .select()
    .from(saleReturnItems)
    .where(
      and(eq(saleReturnItems.tenantId, tenantId), eq(saleReturnItems.saleReturnId, saleReturnId))
    )
    .orderBy(saleReturnItems.id)
    .all();
  if (rows.length === 0) return [];
  const components = await tx
    .select()
    .from(saleReturnItemTaxComponents)
    .where(
      and(
        eq(saleReturnItemTaxComponents.tenantId, tenantId),
        inArray(
          saleReturnItemTaxComponents.saleReturnItemId,
          rows.map(row => row.id)
        )
      )
    )
    .orderBy(saleReturnItemTaxComponents.saleReturnItemId, saleReturnItemTaxComponents.position)
    .all();
  const byLine = new Map<string, typeof components>();
  for (const component of components) {
    const group = byLine.get(component.saleReturnItemId) ?? [];
    group.push(component);
    byLine.set(component.saleReturnItemId, group);
  }
  const lines: ResolvedLine[] = rows.map((row, index) => {
    // A return migrated from the pre-normalization era can carry an unknown
    // sale-time snapshot. A credit note is a legally binding attestation about
    // what was sold, so the only honest options are the recorded description
    // or none at all. Substituting the catalog's CURRENT name would attest to
    // something the sale never recorded, so this fails closed instead.
    if (row.productNameSnapshot === null) {
      throwServerError({
        trpcCode: 'CONFLICT',
        errorCode: 'FISCAL_RETURN_SNAPSHOT_UNKNOWN',
        message:
          'This return has no recorded sale-time product description, so a credit note cannot be issued for it',
        details: { saleReturnItemId: row.id, productId: row.productId },
      });
    }
    return {
      lineNumber: index + 1,
      productId: row.productId,
      productName: row.productNameSnapshot,
      productSku: row.productSkuSnapshot,
      quantity: row.quantity,
      unitPrice: row.unitPrice,
      discountAmount: row.discountAmount,
      taxRate: row.taxRate,
      taxKind: row.taxKind,
      taxAmount: row.taxAmount,
      taxComponents: (byLine.get(row.id) ?? []).map(component => ({
        saleItemId: row.saleItemId,
        componentKey: component.componentKey,
        vatRateId: component.vatRateId,
        taxKind: component.taxKind,
        taxRate: component.taxRate,
        taxableAmount: component.taxableAmount,
        taxAmount: component.taxAmount,
        position: component.position,
      })),
      lineTotal: row.total,
      unitStandardCode: row.unitStandardCode,
    };
  });
  return lines;
}

export interface FiscalMonetarySnapshot {
  subtotal: number;
  taxAmount: number;
  discountAmount: number;
  tipAmount?: number | undefined;
  serviceChargeAmount?: number | undefined;
  total: number;
}

/**
 * Resolve the frozen amounts and lines for one fiscal source. Normalized
 * returns consume their own snapshot. Migration 0052 backfills every legacy
 * full-ticket return, so a return header without lines is incomplete evidence
 * and must never fall back to the original full sale (which could over-credit
 * a partial return).
 */
export async function resolveFiscalDocumentSnapshot(
  tx: DatabaseInstance,
  input: {
    tenantId: string;
    source: FiscalDocumentSource;
    sourceId: string;
    saleId: string;
    sale: FiscalMonetarySnapshot;
  }
): Promise<{ amounts: FiscalMonetarySnapshot; lines: ResolvedLine[] }> {
  if (input.source !== 'return') {
    return {
      amounts: input.sale,
      lines: await resolveLines(tx, input.tenantId, input.saleId),
    };
  }
  const header = await tx
    .select({
      subtotal: saleReturns.subtotal,
      tipAmount: saleReturns.tipAmount,
      serviceChargeAmount: saleReturns.serviceChargeAmount,
      taxAmount: saleReturns.taxAmount,
      discountAmount: saleReturns.discountAmount,
      refundAmount: saleReturns.refundAmount,
      roundingAdjustment: saleReturns.roundingAdjustment,
    })
    .from(saleReturns)
    .where(
      and(
        eq(saleReturns.tenantId, input.tenantId),
        eq(saleReturns.id, input.sourceId),
        eq(saleReturns.saleId, input.saleId)
      )
    )
    .get();
  if (!header) return { amounts: input.sale, lines: [] };
  const returnTotal = roundMoney(header.refundAmount - header.roundingAdjustment);
  const lines = await resolveReturnLines(tx, input.tenantId, input.sourceId);
  const optionalCharges = {
    ...(header.tipAmount > 0 ? { tipAmount: header.tipAmount } : {}),
    ...(header.serviceChargeAmount > 0 ? { serviceChargeAmount: header.serviceChargeAmount } : {}),
  };
  if (lines.length === 0) {
    // Avoid double-counting tip/serviceCharge when `sale_returns.subtotal` already included them.
    const productSubtotal = roundMoney(
      Math.max(0, header.subtotal - header.tipAmount - header.serviceChargeAmount)
    );
    return {
      amounts: {
        subtotal: productSubtotal,
        taxAmount: header.taxAmount,
        discountAmount: header.discountAmount,
        ...optionalCharges,
        total: returnTotal,
      },
      lines: [],
    };
  }
  return {
    amounts: {
      // Product line subtotal excludes header-level tip & service charges, which
      // travel in their dedicated `tipAmount`/`serviceChargeAmount` header slots
      // (`cac:AllowanceCharge` with `ChargeIndicator=true` + `ChargeTotalAmount`).
      subtotal: lines.reduce((sum, line) => roundMoney(sum + line.lineTotal - line.taxAmount), 0),
      taxAmount: header.taxAmount,
      discountAmount: header.discountAmount,
      ...optionalCharges,
      total: returnTotal,
    },
    lines,
  };
}
