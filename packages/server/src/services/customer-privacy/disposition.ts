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
  saleItemPromotions,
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

const normalizeLabel = (value: string) =>
  value
    .normalize('NFKD')
    .replace(/\p{M}/gu, '')
    .replace(/\s+/gu, ' ')
    .trim()
    .toLocaleLowerCase('en-US');

/** Finds and removes every name the customer has had, whatever its case or accents. */
function createCustomerNameEraser(
  tx: DatabaseInstance,
  args: { tenantId: string; customerId: string }
) {
  const profile = tx
    .select({ name: customers.name })
    .from(customers)
    .where(and(eq(customers.tenantId, args.tenantId), eq(customers.id, args.customerId)))
    .get();
  const audits = tx
    .select({ metadata: auditLogs.metadata })
    .from(auditLogs)
    .where(
      and(
        eq(auditLogs.tenantId, args.tenantId),
        eq(auditLogs.resourceType, 'customer'),
        eq(auditLogs.resourceId, args.customerId)
      )
    )
    .all();
  const synced = tx
    .select({ payload: syncOutbox.payload })
    .from(syncOutbox)
    .where(
      and(
        eq(syncOutbox.tenantId, args.tenantId),
        eq(syncOutbox.entityType, 'customers'),
        eq(syncOutbox.entityId, args.customerId)
      )
    )
    .all();
  const sold = tx
    .selectDistinct({ name: sales.customerNameSnapshot })
    .from(sales)
    .where(and(eq(sales.tenantId, args.tenantId), eq(sales.customerId, args.customerId)))
    .all();
  const delivered = tx
    .selectDistinct({ name: deliveryOrders.customerName })
    .from(deliveryOrders)
    .where(
      and(
        eq(deliveryOrders.tenantId, args.tenantId),
        eq(deliveryOrders.customerId, args.customerId)
      )
    )
    .all();
  const names = [
    profile?.name,
    ...[...sold, ...delivered].map(row => row.name),
    ...audits.map(row => (row.metadata as PromotionSnapshot)?.customerName),
    ...synced.map(row => row.payload?.name),
  ].filter((name): name is string => typeof name === 'string' && normalizeLabel(name) !== '');
  // Longest first, so a short former name does not leave half of a longer one.
  const known = [...new Set(names)].sort((a, b) => b.length - a.length);
  const carriesName = (label: unknown): label is string =>
    typeof label === 'string' &&
    known.some(name => normalizeLabel(label).includes(normalizeLabel(name)));
  const erase = (label: string) => {
    const cleaned = known.reduce(
      (text, name) => text.replaceAll(name, ANONYMIZED_CUSTOMER_NAME),
      label
    );
    return carriesName(cleaned) ? ANONYMIZED_CUSTOMER_NAME : cleaned;
  };
  return { carriesName, erase };
}

type CustomerNameEraser = ReturnType<typeof createCustomerNameEraser>;

/** Receipts print the label frozen on each sale line; the discount evidence stays. */
function scrubSoldPromotionLabels(
  tx: DatabaseInstance,
  tenantId: string,
  promotionIds: string[],
  names: CustomerNameEraser
): void {
  const lines = tx
    .select({ id: saleItemPromotions.id, name: saleItemPromotions.nameSnapshot })
    .from(saleItemPromotions)
    .where(
      and(
        eq(saleItemPromotions.tenantId, tenantId),
        inArray(saleItemPromotions.promotionId, promotionIds)
      )
    )
    .all();
  for (const line of lines.filter(row => names.carriesName(row.name))) {
    const thisLine = and(
      eq(saleItemPromotions.tenantId, tenantId),
      eq(saleItemPromotions.id, line.id)
    );
    tx.update(saleItemPromotions)
      .set({ nameSnapshot: names.erase(line.name) })
      .where(thisLine)
      .run();
    const data = { ...tx.select().from(saleItemPromotions).where(thisLine).get()! };

    const copies = and(
      eq(syncOutbox.tenantId, tenantId),
      eq(syncOutbox.entityType, 'sale_item_promotions'),
      eq(syncOutbox.entityId, line.id)
    );
    const unsent = tx
      .select({ id: syncOutbox.id })
      .from(syncOutbox)
      .where(and(copies, inArray(syncOutbox.status, [...UNSYNCED_OUTBOX_STATUSES])))
      .get();
    tx.update(syncOutbox).set({ payload: data }).where(copies).run();
    // A row still waiting leaves with the clean label; a sent one needs a correction.
    if (!unsent) {
      enqueueSyncInTransaction(
        { db: tx, tenantId, envelope: null, deviceId: null },
        { entityType: 'sale_item_promotions', entityId: line.id, operation: 'update', data }
      );
    }
    tx.update(syncConflicts)
      .set({ localData: data, remoteData: null })
      .where(
        and(
          eq(syncConflicts.tenantId, tenantId),
          eq(syncConflicts.entityType, 'sale_item_promotions'),
          eq(syncConflicts.entityId, line.id)
        )
      )
      .run();
  }
}

/**
 * Promotions given to another customer may still carry this one, by id or by
 * name, in their label, audit history and sync copies. Returns the audit rows
 * to redact; the rest is scrubbed here.
 */
function scrubReassignedPromotions(
  tx: DatabaseInstance,
  args: { tenantId: string; customerId: string; actorId: string; now: string },
  names: CustomerNameEraser
): string[] {
  const ofPromotions = and(
    eq(auditLogs.tenantId, args.tenantId),
    eq(auditLogs.resourceType, 'promotion')
  );
  // Any store can be the last one to remember the link: audits expire or are redacted.
  const linkedIds = [
    ...tx
      .select({ id: auditLogs.resourceId })
      .from(auditLogs)
      .where(
        and(
          ofPromotions,
          or(
            linksCustomer(auditLogs.before, args.customerId),
            linksCustomer(auditLogs.after, args.customerId)
          )
        )
      )
      .all(),
    ...tx
      .select({ id: syncOutbox.entityId })
      .from(syncOutbox)
      .where(
        and(
          eq(syncOutbox.tenantId, args.tenantId),
          eq(syncOutbox.entityType, 'promotions'),
          linksCustomer(syncOutbox.payload, args.customerId)
        )
      )
      .all(),
    ...tx
      .select({ id: syncConflicts.entityId })
      .from(syncConflicts)
      .where(
        and(
          eq(syncConflicts.tenantId, args.tenantId),
          eq(syncConflicts.entityType, 'promotions'),
          or(
            linksCustomer(syncConflicts.localData, args.customerId),
            linksCustomer(syncConflicts.remoteData, args.customerId)
          )
        )
      )
      .all(),
  ].flatMap(row => row.id ?? []);
  const formerIds = tx
    .select({ id: promotions.id })
    .from(promotions)
    .where(
      and(
        eq(promotions.tenantId, args.tenantId),
        inArray(promotions.id, [...new Set(linkedIds)]),
        sql`${promotions.customerId} IS NOT ${args.customerId}`
      )
    )
    .all()
    .map(row => row.id);
  if (formerIds.length === 0) return [];

  const carriesCustomer = (snapshot: PromotionSnapshot) =>
    snapshot?.customerId === args.customerId || names.carriesName(snapshot?.name);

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
    const renamed = names.carriesName(current.name);
    if (renamed) {
      const version = current.version + 1;
      tx.update(promotions)
        .set({
          name: names.erase(current.name),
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
    for (const conflict of conflicts.filter(
      row => carriesCustomer(row.localData) || carriesCustomer(row.remoteData)
    )) {
      tx.update(syncConflicts)
        .set({
          ...(carriesCustomer(conflict.localData) ? { localData: { ...current } } : {}),
          // Archived, so no one can apply it as a discount open to every customer.
          ...(carriesCustomer(conflict.remoteData)
            ? {
                remoteData: {
                  ...conflict.remoteData,
                  customerId: null,
                  name: ANONYMIZED_CUSTOMER_NAME,
                  status: 'archived',
                },
              }
            : {}),
        })
        .where(and(eq(syncConflicts.tenantId, args.tenantId), eq(syncConflicts.id, conflict.id)))
        .run();
    }
  }
  scrubSoldPromotionLabels(tx, args.tenantId, formerIds, names);
  return auditIds;
}

/**
 * Archives, scrubs, and unlinks customer-exclusive promotions before deleting
 * or anonymizing the customer. Archiving prevents a null `customerId` from
 * turning an exclusive rule into an active tenant-wide discount while keeping
 * the row intact for any historical `sale_item_promotions` references. Call it
 * before the customer's own audit and sync history is erased: former names come
 * from there.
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

  const names = createCustomerNameEraser(tx, args);
  scrubSoldPromotionLabels(
    tx,
    args.tenantId,
    rows.map(row => row.id),
    names
  );
  const reassignedAuditIds = scrubReassignedPromotions(tx, args, names);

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
