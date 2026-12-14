/**
 * What happens to the contingency documents once DIAN answers again.
 *
 * @module services/fiscal/contingency-restoration
 */

import { and, desc, eq, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { fiscalDocuments, fiscalOutbox } from '../../db/schema.js';
import { computeDianContingencyDeadline } from './packs/co/dian-adapter.js';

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
    if (response.contingencyCause !== 'dian_outage' || response.serviceRestoredAt) continue;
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
      .orderBy(desc(fiscalOutbox.createdAt), desc(fiscalOutbox.id))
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
