/**
 * Value-matched fallback for pre-snapshot `sale_items` whose `unit_standard_code` is NULL.
 * Recovers the original emitted `unit_measure_code` only when every matching fiscal line agrees.
 */

import { and, asc, eq, inArray, ne, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../../db/index.js';
import { fiscalDocumentItems, fiscalDocuments } from '../../../db/schema.js';
import { SALE_ORIGIN_DOCUMENT_KINDS } from './helpers.js';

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
        eq(fiscalDocuments.sourceId, saleId),
        inArray(fiscalDocuments.kind, SALE_ORIGIN_DOCUMENT_KINDS),
        ne(fiscalDocuments.status, 'rejected')
      )
    )
    .orderBy(
      sql`CASE WHEN ${fiscalDocuments.status} = 'accepted' THEN 0 ELSE 1 END`,
      asc(fiscalDocuments.emittedAt),
      asc(fiscalDocuments.id)
    )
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
