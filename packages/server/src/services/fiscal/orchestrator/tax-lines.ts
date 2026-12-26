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

import { roundQuantity } from '@puntovivo/shared/unit-math';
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
export interface FiscalLineUnitValues {
  unitMeasureCode: string;
  quantity: number;
  unitPrice: number;
  /** 2-decimal unit price satisfying `fiscal_document_items.unit_price` CHECK. */
  documentUnitPrice: number;
}

export interface FiscalLineUnitDefect {
  reason: 'line_quantity_underflow' | 'line_unit_price_invalid';
  errorCode: 'FISCAL_LINE_QUANTITY_UNDERFLOW';
  message: string;
  details: Record<string, unknown>;
}

/**
 * Non-throwing evaluator for fiscal unit conversion so `prepareSaleFiscalIntent`
 * can record a durable blocked intent instead of aborting checkout/void/return.
 */
export function evaluateFiscalLineUnitValues(
  line: ResolvedLine
): { ok: true; value: FiscalLineUnitValues } | { ok: false; defect: FiscalLineUnitDefect } {
  const factor = line.unitFiscalFactor;
  if (factor != null && factor !== 1) {
    if (!Number.isFinite(factor) || factor <= 0) {
      return {
        ok: false,
        defect: {
          reason: 'line_quantity_underflow',
          errorCode: 'FISCAL_LINE_QUANTITY_UNDERFLOW',
          message: 'Converted fiscal quantity rounded to zero',
          details: {
            lineNumber: line.lineNumber,
            productId: line.productId,
            quantity: line.quantity,
            unitFiscalFactor: factor,
          },
        },
      };
    }

    const fiscalQuantity = roundQuantity(line.quantity * factor, 6);
    if (!Number.isFinite(fiscalQuantity) || fiscalQuantity <= 0) {
      return {
        ok: false,
        defect: {
          reason: 'line_quantity_underflow',
          errorCode: 'FISCAL_LINE_QUANTITY_UNDERFLOW',
          message: 'Converted fiscal quantity rounded to zero',
          details: {
            lineNumber: line.lineNumber,
            productId: line.productId,
            quantity: line.quantity,
            unitFiscalFactor: factor,
          },
        },
      };
    }

    const rawUnitPrice = line.unitPrice / factor;
    const adapterUnitPrice = roundQuantity(rawUnitPrice, 6);
    const documentUnitPrice = roundMoney(rawUnitPrice);
    if (
      !Number.isFinite(rawUnitPrice) ||
      rawUnitPrice < 0 ||
      !Number.isFinite(adapterUnitPrice) ||
      !Number.isFinite(documentUnitPrice) ||
      (line.unitPrice > 0 && (adapterUnitPrice <= 0 || documentUnitPrice <= 0))
    ) {
      return {
        ok: false,
        defect: {
          reason: 'line_unit_price_invalid',
          errorCode: 'FISCAL_LINE_QUANTITY_UNDERFLOW',
          message: 'Converted fiscal unit price is invalid or rounded to zero',
          details: {
            lineNumber: line.lineNumber,
            productId: line.productId,
            unitPrice: line.unitPrice,
            unitFiscalFactor: factor,
          },
        },
      };
    }

    return {
      ok: true,
      value: {
        unitMeasureCode: line.unitStandardCode ?? 'KGM',
        quantity: fiscalQuantity,
        unitPrice: adapterUnitPrice,
        documentUnitPrice,
      },
    };
  }

  return {
    ok: true,
    value: {
      unitMeasureCode: line.unitStandardCode ?? 'EA',
      quantity: line.quantity,
      unitPrice: line.unitPrice,
      documentUnitPrice: roundMoney(line.unitPrice),
    },
  };
}

/** Return the first fiscal unit-conversion defect across `lines`, or null. */
export function findFiscalLineUnitDefect(
  lines: readonly ResolvedLine[]
): FiscalLineUnitDefect | null {
  for (const line of lines) {
    const result = evaluateFiscalLineUnitValues(line);
    if (!result.ok) return result.defect;
  }
  return null;
}

/**
 * Convert a sale/return line into its fiscal unit measure, quantity, and unit
 * price. When `unitFiscalFactor` is set and not 1 (e.g. 0.5 for a 500 g pound
 * emitted as `KGM`), quantity and unit price scale inversely while totals,
 * discounts, and taxes stay verbatim.
 */
export function toFiscalLineUnitValues(line: ResolvedLine): {
  unitMeasureCode: string;
  quantity: number;
  unitPrice: number;
} {
  const result = evaluateFiscalLineUnitValues(line);
  if (!result.ok) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: result.defect.errorCode,
      message: result.defect.message,
      details: result.defect.details,
    });
  }
  return {
    unitMeasureCode: result.value.unitMeasureCode,
    quantity: result.value.quantity,
    unitPrice: result.value.unitPrice,
  };
}

export function toAdapterLines(lines: readonly ResolvedLine[]): FiscalAdapterLine[] {
  return lines.map(line => {
    const fiscalUnit = toFiscalLineUnitValues(line);
    return {
      lineNumber: line.lineNumber,
      productName: requireSaleTimeName(line),
      productSku: line.productSku ?? null,
      unitMeasureCode: fiscalUnit.unitMeasureCode,
      quantity: fiscalUnit.quantity,
      unitPrice: fiscalUnit.unitPrice,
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
  const evaluated = evaluateFiscalLineUnitValues(line);
  if (!evaluated.ok) {
    throwServerError({
      trpcCode: 'CONFLICT',
      errorCode: evaluated.defect.errorCode,
      message: evaluated.defect.message,
      details: evaluated.defect.details,
    });
  }
  const fiscalUnit = evaluated.value;
  return {
    fiscalDocumentId,
    lineNumber: line.lineNumber,
    productId: line.productId,
    productName: requireSaleTimeName(line),
    productSku: line.productSku,
    unitMeasureCode: fiscalUnit.unitMeasureCode,
    quantity: fiscalUnit.quantity,
    unitPrice: fiscalUnit.documentUnitPrice,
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
