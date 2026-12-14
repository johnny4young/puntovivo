import { and, eq, sql } from 'drizzle-orm';
import { fiscalDocuments, fiscalOutbox } from '../../db/schema.js';

/**
 * Number a document took before it went out under a contingency one, which is
 * what an already printed receipt shows; null when the document kept its number.
 * Select it from `fiscal_documents`.
 */
export const ordinaryDocumentNumber = sql<string | null>`NULLIF((
  SELECT json_extract(${fiscalOutbox.payload}, '$.adapterInput.resolution.documentNumber')
  FROM ${fiscalOutbox}
  WHERE ${and(
    eq(fiscalOutbox.fiscalDocumentId, fiscalDocuments.id),
    eq(fiscalOutbox.tenantId, fiscalDocuments.tenantId)
  )}
  ORDER BY ${fiscalOutbox.createdAt}
  LIMIT 1
), ${fiscalDocuments.documentNumber})`;

/** Resolution that authorized the contingency number; only a type 03 document has one. */
export const contingencyResolutionNumber = sql<
  string | null
>`json_extract(${fiscalDocuments.providerResponse}, '$.contingencyResolutionNumber')`;
