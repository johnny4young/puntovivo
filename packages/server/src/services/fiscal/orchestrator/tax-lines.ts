/**
 * per-kind tax classification for fiscal documents.
 *
 * The DIAN-side structure existed before the transactional side could
 * feed it: the CUFE algorithm already interleaves '01' IVA / '04' INC /
 * '03' ICA, and `fiscal_document_items.tax_category_code` already holds
 * the per-line code — but both the emit and enqueue paths hardcoded '01'
 * and passed `incAmount: 0` in duplicated blocks. This leaf is the one
 * place that maps the sale line's frozen `taxKind` to the DIAN category
 * and buckets the header totals, so the two paths can never drift again.
 *
 * ICA is a municipal tax Puntovivo does not model on sale lines; its slot
 * stays zero until it exists in the catalog.
 *
 * @module services/fiscal/orchestrator/tax-lines
 */

import { roundMoney } from '../../../lib/money.js';
import { throwServerError } from '../../../lib/errorCodes.js';
import type { TaxKind } from '../../../db/schema.js';
import type { FiscalAdapterLine } from '../adapter.js';
import type { ResolvedLine } from './types.js';

/** Compatibility bridge for in-memory callers and historical rows. */
export function getResolvedLineTaxComponents(line: ResolvedLine) {
  return line.taxComponents?.length
    ? line.taxComponents
    : [
        {
          componentKey: `legacy:${line.taxKind}:${Number(line.taxRate).toFixed(6)}`,
          vatRateId: null,
          taxKind: line.taxKind,
          taxRate: line.taxRate,
          taxableAmount: roundMoney(line.lineTotal - line.taxAmount),
          taxAmount: line.taxAmount,
          position: 0,
        },
      ];
}

/** DIAN tax category code for a sale line's frozen kind. */
export function taxCategoryCodeFor(kind: TaxKind): string {
  return kind === 'inc' ? '04' : '01';
}

export interface HistoricalSaleLinePricingRow {
  unitPrice: number;
  quantity: number;
  discountPercent: number;
  lineTotal: number;
  taxAmount: number;
  hasPromotions: boolean;
  promotionDiscountAmount?: number | undefined;
}

/**
 * Reconstruct the sale-time `priceIncludesTax` mode purely from persisted
 * `sale_items` and `sale_item_promotions` columns so fiscal retries, void
 * credit notes, and return credit notes remain immutable if tenant pricing
 * settings are toggled later.
 */
export function inferHistoricalPriceIncludesTax(
  lines: readonly HistoricalSaleLinePricingRow[]
): boolean {
  let unpromotedIncError = 0;
  let unpromotedExcError = 0;
  let hasUnpromotedTaxedLine = false;

  let promotedIncError = 0;
  let promotedExcError = 0;
  let hasPromotedTaxedLine = false;

  for (const line of lines) {
    const taxAmount = roundMoney(line.taxAmount);
    if (taxAmount <= 0) continue;

    const gross = roundMoney(line.unitPrice * line.quantity);
    const lineTotal = roundMoney(line.lineTotal);
    const lineBase = roundMoney(lineTotal - taxAmount);
    const splitTolerance = roundMoney(line.unitPrice * 1e-6) + 0.02;
    const prePromoTotal = roundMoney(lineTotal + (line.promotionDiscountAmount ?? 0));

    // Under tax-inclusive pricing, neither final total nor pre-promotion total
    // can exceed catalog gross beyond 6-decimal splitEqual quantity rounding.
    if (lineTotal > gross + splitTolerance || prePromoTotal > gross + splitTolerance) {
      return false;
    }

    // Match splitLineTax's `gross * (discountPercent / 100)` evaluation order.
    const expectedDiscounted = roundMoney(gross - roundMoney(gross * (line.discountPercent / 100)));
    const errInc = Math.abs(lineTotal - expectedDiscounted);
    const errExc = Math.abs(lineBase - expectedDiscounted);

    if (!line.hasPromotions) {
      hasUnpromotedTaxedLine = true;
      unpromotedIncError += errInc;
      unpromotedExcError += errExc;
    } else {
      hasPromotedTaxedLine = true;
      promotedIncError += errInc;
      promotedExcError += errExc;
    }
  }

  if (hasUnpromotedTaxedLine && unpromotedIncError !== unpromotedExcError) {
    return unpromotedIncError < unpromotedExcError;
  }
  if (hasPromotedTaxedLine && promotedIncError !== promotedExcError) {
    return promotedIncError < promotedExcError;
  }
  return true;
}

/**
 * Derive the exact monetary line discount for fiscal documents.
 * Promoted lines store `sale_items.discount` rounded to 2 decimals to satisfy
 * `chk_sale_items_discount_2dec`, so recomputing from that rate drifts on
 * fractional rates (e.g. 3x2 or 7-way splits). Deriving from gross minus the
 * post-discount line amount keeps fresh sales, draft completions, persisted
 * snapshot retries, and returns identical to the cent.
 */
export function resolveFiscalLineDiscountAmount(args: {
  unitPrice: number;
  quantity: number;
  discountPercent: number;
  lineTotal: number;
  taxAmount: number;
  priceIncludesTax: boolean;
  hasPromotions: boolean;
}): number {
  const gross = roundMoney(args.unitPrice * args.quantity);
  if (!args.hasPromotions) {
    return roundMoney((gross * args.discountPercent) / 100);
  }
  const discountedAmount = args.priceIncludesTax
    ? roundMoney(args.lineTotal)
    : roundMoney(args.lineTotal - args.taxAmount);
  return roundMoney(Math.max(0, gross - discountedAmount));
}

/**
 * Narrow a line's sale-time description, or refuse.
 *
 * The two document boundaries below are the only places a `ResolvedLine`
 * becomes part of an emitted document, so this is the one place the refusal
 * belongs: the alternatives are to invent a name from the current catalog or
 * to emit an empty description, and both put something on a legally binding
 * document that the sale never recorded.
 *
 * Callers upstream fail earlier and more usefully -- the enqueue reader
 * refuses, and `prepareSaleFiscalIntent` records a durable blocked intent
 * rather than throwing at the operator. This is the backstop that keeps a new
 * caller from bypassing both without noticing.
 */
function requireSaleTimeName(line: ResolvedLine): string {
  if (line.productName === null) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: 'FISCAL_LINE_SNAPSHOT_UNKNOWN',
      message:
        'This line has no recorded sale-time product description, so it cannot be placed on a fiscal document',
      details: { lineNumber: line.lineNumber, productId: line.productId },
    });
  }
  return line.productName;
}

/**
 * Build the adapter lines the packs consume, one source for both paths.
 *
 * This is the only place a `ResolvedLine` becomes something a serializer sees,
 * which makes it the one place worth guarding: a line whose sale-time name was
 * never recorded must not reach a pack, because the only ways to serialize it
 * are to invent a name or to emit an empty description. Every caller upstream
 * either blocks the intent or refuses the read before getting here; this is the
 * backstop that keeps a new caller from quietly bypassing both.
 */
export function toAdapterLines(lines: readonly ResolvedLine[]): FiscalAdapterLine[] {
  return lines.map(line => {
    return {
      lineNumber: line.lineNumber,
      productName: requireSaleTimeName(line),
      productSku: line.productSku ?? null,
      // The unit catalog's UN/ECE code (KGM, LTR, H87...) so a
      // weighed kilogram line serializes as KGM in the UBL unitCode /
      // CFDI ClaveUnidad; EA remains the fallback for legacy units.
      unitMeasureCode: line.unitStandardCode ?? 'EA',
      quantity: line.quantity,
      unitPrice: line.unitPrice,
      discountAmount: line.discountAmount,
      taxRate: line.taxRate,
      taxAmount: line.taxAmount,
      taxCategoryCode: taxCategoryCodeFor(line.taxKind),
      taxComponents: getResolvedLineTaxComponents(line).map(component => ({
        componentKey: component.componentKey,
        taxKind: component.taxKind,
        taxRate: component.taxRate,
        taxableAmount: component.taxableAmount,
        taxAmount: component.taxAmount,
        taxCategoryCode: taxCategoryCodeFor(component.taxKind),
        position: component.position,
      })),
      lineTotal: line.lineTotal,
    };
  });
}

/**
 * The frozen per-line row both write paths insert into
 * `fiscal_document_items`. One builder so the sync emit and the outbox
 * enqueue can never drift on a per-line field again - the hardcoded-'01'
 * bug existed precisely because this mapping was duplicated.
 */
export function toDocumentItemValues(fiscalDocumentId: string, line: ResolvedLine) {
  return {
    fiscalDocumentId,
    lineNumber: line.lineNumber,
    productId: line.productId,
    productName: requireSaleTimeName(line),
    productSku: line.productSku,
    unitMeasureCode: line.unitStandardCode ?? 'EA',
    quantity: line.quantity,
    unitPrice: line.unitPrice,
    discountAmount: line.discountAmount,
    taxRate: line.taxRate,
    taxAmount: line.taxAmount,
    taxCategoryCode: taxCategoryCodeFor(line.taxKind),
    lineTotal: line.lineTotal,
  };
}

export function toDocumentTaxComponentValues(
  tenantId: string,
  fiscalDocumentItemId: string,
  component: ReturnType<typeof getResolvedLineTaxComponents>[number]
) {
  return {
    tenantId,
    fiscalDocumentItemId,
    componentKey: component.componentKey,
    taxKind: component.taxKind,
    taxCategoryCode: taxCategoryCodeFor(component.taxKind),
    taxRate: component.taxRate,
    taxableAmount: component.taxableAmount,
    taxAmount: component.taxAmount,
    position: component.position,
  };
}

export interface HeaderTaxTotals {
  ivaAmount: number;
  incAmount: number;
}

/**
 * Bucket the header tax totals by kind from the frozen lines, rounding
 * each accumulation per the uniform money-rounding rule. Feeds the CUFE's '01' and '04' slots —
 * before this, `incAmount` was always zero and an INC sale hashed its
 * consumption tax into the IVA slot.
 */
export function sumTaxTotals(lines: readonly ResolvedLine[]): HeaderTaxTotals {
  let ivaAmount = 0;
  let incAmount = 0;
  for (const line of lines) {
    for (const component of getResolvedLineTaxComponents(line)) {
      if (component.taxKind === 'inc') {
        incAmount = roundMoney(incAmount + component.taxAmount);
      } else {
        ivaAmount = roundMoney(ivaAmount + component.taxAmount);
      }
    }
  }
  return { ivaAmount, incAmount };
}

/**
 * The fiscal header remains a compatibility total while IVA and INC are
 * represented separately. Refuse emission when the frozen line buckets do
 * not reconstruct that header exactly at the money boundary.
 */
export function assertFiscalTaxHeaderParity(
  headerTaxAmount: number,
  totals: HeaderTaxTotals
): void {
  const lineTaxAmount = roundMoney(totals.ivaAmount + totals.incAmount);
  const normalizedHeader = roundMoney(headerTaxAmount);
  if (lineTaxAmount === normalizedHeader) return;

  throwServerError({
    trpcCode: 'CONFLICT',
    errorCode: 'FISCAL_TAX_TOTAL_MISMATCH',
    message: 'Fiscal tax buckets do not match the frozen sale tax header',
    details: {
      headerTaxAmount: normalizedHeader,
      ivaAmount: totals.ivaAmount,
      incAmount: totals.incAmount,
      lineTaxAmount,
    },
  });
}
