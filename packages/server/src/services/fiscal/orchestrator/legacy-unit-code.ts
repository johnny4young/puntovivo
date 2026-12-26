/**
 * Resolve original emitted `unit_measure_code` values for pre-snapshot legacy
 * `sale_items` rows whose `unit_standard_code` is NULL.
 *
 * `fiscal_document_items` has no `sale_item_id` FK and `runFreshSale` numbers
 * lines by input order while `snapshots.ts` orders by `sale_items.id`. Matching
 * by `(productId, quantity, unitPrice, lineTotal)` within rounding tolerance
 * and accepting the code only when every match agrees preserves credit-note
 * parity even when lines were reordered or the same product was sold in two
 * different units.
 *
 * @module services/fiscal/orchestrator/legacy-unit-code
 */

import { and, asc, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../../db/index.js';
import { fiscalDocumentItems, fiscalDocuments } from '../../../db/schema.js';

export interface LegacySaleLineMatchInput {
  id: string;
  productId: string;
  quantity: number;
  unitPrice: number;
  total: number;
}

const QTY_TOLERANCE = 1e-6;
const MONEY_TOLERANCE = 0.01 + 1e-6;

export function resolveLegacyFiscalUnitMeasureCodes(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string,
  lines: ReadonlyArray<LegacySaleLineMatchInput>
): Map<string, string> {
  const result = new Map<string, string>();
  if (lines.length === 0) return result;

  const originalDoc = tx
    .select({ id: fiscalDocuments.id })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.source, 'sale'),
        eq(fiscalDocuments.sourceId, saleId)
      )
    )
    .orderBy(asc(fiscalDocuments.emittedAt), asc(fiscalDocuments.id))
    .get();

  if (!originalDoc) return result;

  const docItems = tx
    .select({
      productId: fiscalDocumentItems.productId,
      quantity: fiscalDocumentItems.quantity,
      unitPrice: fiscalDocumentItems.unitPrice,
      lineTotal: fiscalDocumentItems.lineTotal,
      unitMeasureCode: fiscalDocumentItems.unitMeasureCode,
    })
    .from(fiscalDocumentItems)
    .where(eq(fiscalDocumentItems.fiscalDocumentId, originalDoc.id))
    .all();

  if (docItems.length === 0) return result;

  for (const line of lines) {
    const matches = docItems.filter(
      item =>
        item.productId === line.productId &&
        Math.abs(item.quantity - line.quantity) <= QTY_TOLERANCE &&
        Math.abs(item.unitPrice - line.unitPrice) <= MONEY_TOLERANCE &&
        Math.abs(item.lineTotal - line.total) <= MONEY_TOLERANCE
    );
    if (matches.length === 0) continue;

    const firstCode = matches[0]!.unitMeasureCode?.trim();
    if (!firstCode) continue;
    if (matches.every(match => match.unitMeasureCode?.trim() === firstCode)) {
      result.set(line.id, firstCode);
    }
  }

  return result;
}
