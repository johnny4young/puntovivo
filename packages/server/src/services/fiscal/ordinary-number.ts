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

/**
 * Orders the attempts of a document, signed one first, then the last one inserted,
 * which is what a retry copies: a corrected clock leaves their dates out of order.
 */
export const signedAttemptFirst = [
  sql`${fiscalOutbox.cufe} IS ${fiscalDocuments.cufe} DESC`,
  sql`${fiscalOutbox}.rowid DESC`,
];

/**
 * Due date the signed attempt of a sale document declares, null when it froze none:
 * `declaredDueDate` in SQL. Select it from `fiscal_documents`.
 */
export const creditDueDate = sql<string | null>`(
  SELECT MAX(
    json_extract(${fiscalOutbox.payload}, '$.adapterInput.creditDueDate'),
    json_extract(${fiscalOutbox.payload}, '$.adapterInput.issueDate')
  )
  FROM ${fiscalOutbox}
  WHERE ${and(
    eq(fiscalOutbox.fiscalDocumentId, fiscalDocuments.id),
    eq(fiscalOutbox.tenantId, fiscalDocuments.tenantId)
  )}
  ORDER BY ${sql.join(signedAttemptFirst, sql`, `)}
  LIMIT 1
)`;

/** DIAN contingency type (`03`, `04` or `08`) the document was signed under; null for an ordinary one. */
export const contingencyType = sql<
  string | null
>`json_extract(${fiscalDocuments.providerResponse}, '$.contingencyType')`;

/** Resolution that authorized the contingency number; only a type 03 document has one. */
export const contingencyResolutionNumber = sql<
  string | null
>`json_extract(${fiscalDocuments.providerResponse}, '$.contingencyResolutionNumber')`;
