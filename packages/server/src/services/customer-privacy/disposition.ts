/**
 * Customer privacy disposition planning primitives.
 *
 * A customer can be physically deleted only when no operational record keeps
 * a foreign-key reference. Otherwise the mutable profile is anonymized while
 * fiscal and financial evidence remains intact under its original retention
 * obligations.
 */
import { and, eq, inArray, or, sql, type AnyColumn } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  auditLogs,
  customerLedgerEntries,
  customers,
  deliveryOrders,
  fiscalDocuments,
  pharmacyDispensations,
  pharmacyPrescriptionEvidence,
  promotions,
  quotations,
  sales,
  syncConflicts,
  syncOutbox,
} from '../../db/schema.js';
import { redactAuditLogPayloads, writeAuditLog } from '../audit-logs.js';
import { enqueueSyncInTransaction } from '../sync/enqueue.js';

export const ANONYMIZED_CUSTOMER_NAME = '—';
/** Name and address are NOT NULL in `delivery_orders`, so both keep the placeholder. */
export const ANONYMIZED_DELIVERY_RECIPIENT = {
  customerName: ANONYMIZED_CUSTOMER_NAME,
  customerPhone: null,
  address: ANONYMIZED_CUSTOMER_NAME,
  addressNotes: null,
} as const;

/** Deliveries still on their way need the recipient data until they are delivered or cancelled. */
const ACTIVE_DELIVERY_STATUSES = ['accepted', 'preparing', 'dispatched'] as const;

export const CUSTOMER_PRIVACY_DISPOSITIONS = ['delete', 'anonymize'] as const;
export type CustomerPrivacyDisposition = (typeof CUSTOMER_PRIVACY_DISPOSITIONS)[number];

export interface CustomerPrivacyLinkedRecordCounts {
  sales: number;
  quotations: number;
  ledgerEntries: number;
  deliveryOrders: number;
  fiscalDocuments: number;
  pharmacyPrescriptionEvidence: number;
  pharmacyDispensations: number;
}

function countLinkedRows(
  db: DatabaseInstance,
  table:
    | typeof sales
    | typeof quotations
    | typeof customerLedgerEntries
    | typeof deliveryOrders
    | typeof fiscalDocuments
    | typeof pharmacyPrescriptionEvidence
    | typeof pharmacyDispensations,
  tenantId: string,
  customerId: string
) {
  return (
    db
      .select({ count: sql<number>`count(*)` })
      .from(table)
      .where(and(eq(table.tenantId, tenantId), eq(table.customerId, customerId)))
      .get()?.count ?? 0
  );
}

export function getCustomerPrivacyLinkedRecordCounts(
  db: DatabaseInstance,
  tenantId: string,
  customerId: string
): CustomerPrivacyLinkedRecordCounts {
  return {
    sales: countLinkedRows(db, sales, tenantId, customerId),
    quotations: countLinkedRows(db, quotations, tenantId, customerId),
    ledgerEntries: countLinkedRows(db, customerLedgerEntries, tenantId, customerId),
    deliveryOrders: countLinkedRows(db, deliveryOrders, tenantId, customerId),
    fiscalDocuments: countLinkedRows(db, fiscalDocuments, tenantId, customerId),
    pharmacyPrescriptionEvidence: countLinkedRows(
      db,
      pharmacyPrescriptionEvidence,
      tenantId,
      customerId
    ),
    pharmacyDispensations: countLinkedRows(db, pharmacyDispensations, tenantId, customerId),
  };
}

export function getCustomerPrivacyDispositionPreview(
  db: DatabaseInstance,
  tenantId: string,
  customerId: string
) {
  const customer = db
    .select({
      id: customers.id,
      name: customers.name,
      version: customers.version,
      syncVersion: customers.syncVersion,
      privacyStatus: customers.privacyStatus,
    })
    .from(customers)
    .where(and(eq(customers.tenantId, tenantId), eq(customers.id, customerId)))
    .get();

  if (!customer) {
    return null;
  }

  const linkedRecordCounts = getCustomerPrivacyLinkedRecordCounts(db, tenantId, customerId);
  const totalLinkedRecords = Object.values(linkedRecordCounts).reduce(
    (total, count) => total + count,
    0
  );
  const exclusivePromotionsCount = countExclusiveCustomerPromotions(db, tenantId, customerId);
  const disposition: CustomerPrivacyDisposition = totalLinkedRecords === 0 ? 'delete' : 'anonymize';

  return {
    customer,
    disposition,
    linkedRecordCounts,
    totalLinkedRecords,
    exclusivePromotionsCount,
    retentionReason: disposition === 'anonymize' ? ('linked_records' as const) : null,
  };
}

export type CustomerPrivacyDispositionPreview = NonNullable<
  ReturnType<typeof getCustomerPrivacyDispositionPreview>
>;

/** Counts promotions scoped exclusively to this customer (`promotions.customer_id`). */
export function countExclusiveCustomerPromotions(
  db: DatabaseInstance,
  tenantId: string,
  customerId: string
): number {
  return (
    db
      .select({ count: sql<number>`count(*)` })
      .from(promotions)
      .where(and(eq(promotions.tenantId, tenantId), eq(promotions.customerId, customerId)))
      .get()?.count ?? 0
  );
}

const UNSYNCED_OUTBOX_STATUSES = ['queued', 'retrying', 'submitting', 'dead_letter'] as const;

type PromotionSnapshot = Record<string, unknown> | null | undefined;

const linksCustomer = (snapshot: AnyColumn, customerId: string) =>
  sql`json_extract(${snapshot}, '$.customerId') = ${customerId}`;

/**
 * Promotions given to another customer may still carry this one, by id or by
 * name, in their label, audit history and sync copies. Returns the audit rows
 * to redact; the rest is scrubbed here.
 */
function scrubReassignedPromotions(
  tx: DatabaseInstance,
  args: { tenantId: string; customerId: string; actorId: string; now: string }
): string[] {
  const ofPromotions = and(
    eq(auditLogs.tenantId, args.tenantId),
    eq(auditLogs.resourceType, 'promotion')
  );
  const formerIds = tx
    .selectDistinct({ id: promotions.id })
    .from(promotions)
    .innerJoin(auditLogs, eq(auditLogs.resourceId, promotions.id))
    .where(
      and(
        ofPromotions,
        eq(promotions.tenantId, args.tenantId),
        sql`${promotions.customerId} IS NOT ${args.customerId}`,
        or(
          linksCustomer(auditLogs.before, args.customerId),
          linksCustomer(auditLogs.after, args.customerId)
        )
      )
    )
    .all()
    .map(row => row.id);
  if (formerIds.length === 0) return [];

  const customerName = tx
    .select({ name: customers.name })
    .from(customers)
    .where(and(eq(customers.tenantId, args.tenantId), eq(customers.id, args.customerId)))
    .get()?.name;
  const carriesName = (name: unknown): name is string =>
    typeof name === 'string' && Boolean(customerName) && name.includes(customerName!);
  const carriesCustomer = (snapshot: PromotionSnapshot) =>
    snapshot?.customerId === args.customerId || carriesName(snapshot?.name);
  const scrubbed = (snapshot: PromotionSnapshot) =>
    snapshot && carriesCustomer(snapshot)
      ? {
          ...snapshot,
          customerId: snapshot.customerId === args.customerId ? null : snapshot.customerId,
          name: ANONYMIZED_CUSTOMER_NAME,
        }
      : snapshot;

  // Read before the label changes, so the rows written below are not redacted.
  const auditIds = tx
    .select({ id: auditLogs.id, before: auditLogs.before, after: auditLogs.after })
    .from(auditLogs)
    .where(and(ofPromotions, inArray(auditLogs.resourceId, formerIds)))
    .all()
    .filter(
      row =>
        carriesCustomer(row.before as PromotionSnapshot) ||
        carriesCustomer(row.after as PromotionSnapshot)
    )
    .map(row => row.id);

  for (const id of formerIds) {
    const thisPromotion = and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, id));
    let current = tx.select().from(promotions).where(thisPromotion).get()!;
    const renamed = carriesName(current.name);
    if (renamed) {
      const version = current.version + 1;
      tx.update(promotions)
        .set({
          name: current.name.replaceAll(customerName!, ANONYMIZED_CUSTOMER_NAME),
          version,
          updatedBy: args.actorId,
          updatedAt: args.now,
        })
        .where(thisPromotion)
        .run();
      writeAuditLog({
        tx,
        tenantId: args.tenantId,
        actorId: args.actorId,
        action: 'promotion.update',
        resourceType: 'promotion',
        resourceId: id,
        before: { version: current.version },
        after: { version },
        metadata: { reason: 'customer_privacy_disposition' },
      });
      current = tx.select().from(promotions).where(thisPromotion).get()!;
    }

    // A queued operation stays queued, with the state the promotion has today.
    const copies = tx
      .select({ id: syncOutbox.id, payload: syncOutbox.payload })
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, args.tenantId),
          eq(syncOutbox.entityType, 'promotions'),
          eq(syncOutbox.entityId, id)
        )
      )
      .all();
    for (const copy of copies.filter(row => carriesCustomer(row.payload))) {
      tx.update(syncOutbox)
        .set({ payload: { ...current } })
        .where(and(eq(syncOutbox.tenantId, args.tenantId), eq(syncOutbox.id, copy.id)))
        .run();
    }
    if (renamed) {
      enqueueSyncInTransaction(
        { db: tx, tenantId: args.tenantId, envelope: null, deviceId: null },
        { entityType: 'promotions', entityId: id, operation: 'update', data: { ...current } }
      );
    }

    const conflicts = tx
      .select()
      .from(syncConflicts)
      .where(
        and(
          eq(syncConflicts.tenantId, args.tenantId),
          eq(syncConflicts.entityType, 'promotions'),
          eq(syncConflicts.entityId, id)
        )
      )
      .all();
    for (const conflict of conflicts) {
      tx.update(syncConflicts)
        .set({
          localData: scrubbed(conflict.localData) ?? null,
          remoteData: scrubbed(conflict.remoteData) ?? null,
        })
        .where(and(eq(syncConflicts.tenantId, args.tenantId), eq(syncConflicts.id, conflict.id)))
        .run();
    }
  }
  return auditIds;
}

/**
 * Archives, scrubs, and unlinks customer-exclusive promotions before deleting
 * or anonymizing the customer. Archiving prevents a null `customerId` from
 * turning an exclusive rule into an active tenant-wide discount while keeping
 * the row intact for any historical `sale_item_promotions` references.
 */
export function releaseCustomerExclusivePromotions(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    customerId: string;
    actorId: string;
    now: string;
  }
): string[] {
  const rows = tx
    .select({ id: promotions.id, status: promotions.status, version: promotions.version })
    .from(promotions)
    .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.customerId, args.customerId)))
    .all();

  const reassignedAuditIds = scrubReassignedPromotions(tx, args);

  // Earlier promotion snapshots carry the customer's id and often their name.
  const priorPromotionAuditIds = tx
    .select({ id: auditLogs.id })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, args.tenantId),
        eq(auditLogs.resourceType, 'promotion'),
        inArray(
          auditLogs.resourceId,
          rows.map(row => row.id)
        )
      )
    )
    .all()
    .map(row => row.id);

  const releasedIds: string[] = [];
  for (const row of rows) {
    tx.update(promotions)
      .set({
        name: ANONYMIZED_CUSTOMER_NAME,
        status: 'archived',
        customerId: null,
        version: row.version + 1,
        updatedBy: args.actorId,
        updatedAt: args.now,
      })
      .where(
        and(
          eq(promotions.tenantId, args.tenantId),
          eq(promotions.id, row.id),
          eq(promotions.customerId, args.customerId)
        )
      )
      .run();

    const unsyncedRows = tx
      .select({ operation: syncOutbox.operation })
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, args.tenantId),
          eq(syncOutbox.entityType, 'promotions'),
          eq(syncOutbox.entityId, row.id),
          inArray(syncOutbox.status, [...UNSYNCED_OUTBOX_STATUSES])
        )
      )
      .all();

    const hadUnsyncedCreate = unsyncedRows.some(entry => entry.operation === 'create');
    const hasSyncedRow = Boolean(
      tx
        .select({ id: syncOutbox.id })
        .from(syncOutbox)
        .where(
          and(
            eq(syncOutbox.tenantId, args.tenantId),
            eq(syncOutbox.entityType, 'promotions'),
            eq(syncOutbox.entityId, row.id),
            eq(syncOutbox.status, 'synced')
          )
        )
        .get()
    );

    // Synced rows also hold the customer link in their payload, so the whole history goes.
    tx.delete(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, args.tenantId),
          eq(syncOutbox.entityType, 'promotions'),
          eq(syncOutbox.entityId, row.id)
        )
      )
      .run();

    const updated = tx
      .select()
      .from(promotions)
      .where(and(eq(promotions.tenantId, args.tenantId), eq(promotions.id, row.id)))
      .get();

    // Clear pending manual conflicts carrying pre-disposal customerId/status so push is not blocked.
    tx.update(syncConflicts)
      .set({
        status: 'resolved',
        resolution: 'local_wins',
        localData: updated ? { ...updated } : null,
        remoteData: null,
        resolvedAt: args.now,
      })
      .where(
        and(
          eq(syncConflicts.tenantId, args.tenantId),
          eq(syncConflicts.entityType, 'promotions'),
          eq(syncConflicts.entityId, row.id),
          eq(syncConflicts.status, 'pending')
        )
      )
      .run();

    writeAuditLog({
      tx,
      tenantId: args.tenantId,
      actorId: args.actorId,
      action: row.status === 'archived' ? 'promotion.update' : 'promotion.status_changed',
      resourceType: 'promotion',
      resourceId: row.id,
      before: { status: row.status, version: row.version },
      after: { status: 'archived', version: row.version + 1 },
      metadata: { reason: 'customer_privacy_disposition', customerUnlinked: true },
    });

    if (updated) {
      enqueueSyncInTransaction(
        {
          db: tx,
          tenantId: args.tenantId,
          envelope: null,
          deviceId: null,
        },
        {
          entityType: 'promotions',
          entityId: updated.id,
          operation: hadUnsyncedCreate && !hasSyncedRow ? 'create' : 'update',
          data: { ...updated },
        }
      );
    }

    releasedIds.push(row.id);
  }

  redactAuditLogPayloads({
    tx,
    tenantId: args.tenantId,
    ids: [...priorPromotionAuditIds, ...reassignedAuditIds],
    redactedAt: args.now,
  });

  return releasedIds;
}

/** Counts the customer's deliveries that are not delivered or cancelled yet. */
export function countActiveCustomerDeliveryOrders(
  db: DatabaseInstance,
  tenantId: string,
  customerId: string
): number {
  return (
    db
      .select({ count: sql<number>`count(*)` })
      .from(deliveryOrders)
      .where(
        and(
          eq(deliveryOrders.tenantId, tenantId),
          eq(deliveryOrders.customerId, customerId),
          inArray(deliveryOrders.status, [...ACTIVE_DELIVERY_STATUSES])
        )
      )
      .get()?.count ?? 0
  );
}

/**
 * Removes the recipient snapshot (name, phone, address and address notes) that
 * each delivery copied from the customer. Status, amounts, items, sale link and
 * timestamps stay as operational evidence; `version` is untouched because no
 * fulfillment transition happened and the event history keys on it.
 */
export function anonymizeCustomerDeliveryOrders(
  db: DatabaseInstance,
  tenantId: string,
  customerId: string,
  now: string
): number {
  const result = db
    .update(deliveryOrders)
    .set({ ...ANONYMIZED_DELIVERY_RECIPIENT, updatedAt: now })
    .where(and(eq(deliveryOrders.tenantId, tenantId), eq(deliveryOrders.customerId, customerId)))
    .run() as { changes?: number };
  return result.changes ?? 0;
}
