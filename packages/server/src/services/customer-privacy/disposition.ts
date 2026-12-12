/**
 * Customer privacy disposition planning primitives.
 *
 * A customer can be physically deleted only when no operational record keeps
 * a foreign-key reference. Otherwise the mutable profile is anonymized while
 * fiscal and financial evidence remains intact under its original retention
 * obligations.
 */
import { and, eq, inArray, sql } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import {
  customerLedgerEntries,
  customers,
  deliveryOrders,
  fiscalDocuments,
  pharmacyDispensations,
  pharmacyPrescriptionEvidence,
  quotations,
  sales,
} from '../../db/schema.js';

export const ANONYMIZED_CUSTOMER_NAME = '—';
/** `delivery_orders.address` is NOT NULL, so anonymized deliveries keep the same placeholder. */
export const ANONYMIZED_DELIVERY_ADDRESS = ANONYMIZED_CUSTOMER_NAME;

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
  const disposition: CustomerPrivacyDisposition = totalLinkedRecords === 0 ? 'delete' : 'anonymize';

  return {
    customer,
    disposition,
    linkedRecordCounts,
    totalLinkedRecords,
    retentionReason: disposition === 'anonymize' ? ('linked_records' as const) : null,
  };
}

export type CustomerPrivacyDispositionPreview = NonNullable<
  ReturnType<typeof getCustomerPrivacyDispositionPreview>
>;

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
    .set({
      customerName: ANONYMIZED_CUSTOMER_NAME,
      customerPhone: null,
      address: ANONYMIZED_DELIVERY_ADDRESS,
      addressNotes: null,
      updatedAt: now,
    })
    .where(and(eq(deliveryOrders.tenantId, tenantId), eq(deliveryOrders.customerId, customerId)))
    .run() as { changes?: number };
  return result.changes ?? 0;
}
