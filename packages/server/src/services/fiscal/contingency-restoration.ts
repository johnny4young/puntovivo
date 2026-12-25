/**
 * What happens to the contingency documents once DIAN answers again.
 *
 * @module services/fiscal/contingency-restoration
 */

import { and, eq, isNull, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { fiscalDocuments, fiscalOutbox } from '../../db/schema.js';
import { computeDianContingencyDeadline } from './packs/co/dian-adapter.js';
import type { DianContingencyCause } from './packs/co/settings.js';

/**
 * Start of an outage that has not ended, read from the documents it signed.
 * Null when there is none: an ended outage marks all of its documents.
 */
export function findOpenOutageStart(
  db: DatabaseInstance,
  tenantId: string,
  providerId: string,
  cause: DianContingencyCause
): string | null {
  const response = (key: string) =>
    sql<string | null>`json_extract(${fiscalDocuments.providerResponse}, ${`$.${key}`})`;
  const row = db
    .select({ startedAt: sql<string | null>`min(${response('contingencyStartedAt')})` })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.status, 'contingency'),
        eq(fiscalDocuments.providerId, providerId),
        eq(response('contingencyCause'), cause),
        isNull(response('serviceRestoredAt')),
        isNull(response('outageEndedAt'))
      )
    )
    .get();
  return row?.startedAt && Number.isFinite(Date.parse(row.startedAt)) ? row.startedAt : null;
}

/**
 * Start the 48 hours for the documents a DIAN outage produced and make every
 * waiting document due now. Returns the ids whose deadline started.
 */
export function restoreContingencyDocuments(
  tx: DatabaseInstance,
  tenantId: string,
  nowIso: string,
  options: { liftedByAdmin?: boolean } = {}
): string[] {
  const signed = tx
    .select({
      id: fiscalDocuments.id,
      emittedAt: fiscalDocuments.emittedAt,
      providerResponse: fiscalDocuments.providerResponse,
    })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.status, 'contingency'),
        sql`json_extract(${fiscalDocuments.providerResponse}, '$.contingencyType') IS NOT NULL`
      )
    )
    .all();
  const restoredIds: string[] = [];
  for (const doc of signed) {
    const response = doc.providerResponse as Record<string, unknown>;
    if (response.serviceRestoredAt || response.outageEndedAt) continue;
    if (response.contingencyCause !== 'dian_outage') {
      // Lifting a declared DIAN outage says nothing about the issuer's own connection.
      if (options.liftedByAdmin) continue;
      tx.update(fiscalDocuments)
        .set({ providerResponse: { ...response, outageEndedAt: nowIso }, updatedAt: nowIso })
        .where(and(eq(fiscalDocuments.tenantId, tenantId), eq(fiscalDocuments.id, doc.id)))
        .run();
      continue;
    }
    const startedAt =
      typeof response.contingencyStartedAt === 'string'
        ? response.contingencyStartedAt
        : doc.emittedAt;
    const deadline = computeDianContingencyDeadline(startedAt, nowIso);
    tx.update(fiscalDocuments)
      .set({
        providerResponse: {
          ...response,
          serviceRestoredAt: nowIso,
          contingencyDeadlineAt: deadline.deadlineAtIso,
          contingencyDeadlineBasis: deadline.deadlineBasis,
        },
        updatedAt: nowIso,
      })
      .where(and(eq(fiscalDocuments.tenantId, tenantId), eq(fiscalDocuments.id, doc.id)))
      .run();
    restoredIds.push(doc.id);
  }

  // A document that failed by itself keeps its own schedule, unless a person lifts the outage.
  const heldByOutage = sql`json_extract(${fiscalOutbox.lastError}, '$.details.providerCode') IN ('CIRCUIT_OPEN', 'CONTINGENCY_PENDING')`;
  tx.update(fiscalOutbox)
    .set({ nextRetryAt: null, updatedAt: nowIso })
    .where(
      and(
        eq(fiscalOutbox.tenantId, tenantId),
        eq(fiscalOutbox.status, 'contingency'),
        options.liftedByAdmin ? undefined : heldByOutage
      )
    )
    .run();
  if (!options.liftedByAdmin) return restoredIds;

  for (const { id } of signed) {
    const attempts = tx
      .select({ id: fiscalOutbox.id, status: fiscalOutbox.status })
      .from(fiscalOutbox)
      .where(and(eq(fiscalOutbox.tenantId, tenantId), eq(fiscalOutbox.fiscalDocumentId, id)))
      // The same attempt that a manual retry picks: a corrected clock can leave an older one
      // with the latest date.
      .orderBy(sql`${fiscalOutbox}.rowid DESC`)
      .all();
    // Two live rows would send the same document twice.
    if (!attempts[0] || attempts.some(row => row.status !== 'dead_letter')) continue;
    tx.update(fiscalOutbox)
      .set({ status: 'contingency', attempts: 0, nextRetryAt: null, updatedAt: nowIso })
      .where(eq(fiscalOutbox.id, attempts[0].id))
      .run();
  }
  return restoredIds;
}
