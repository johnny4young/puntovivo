import { and, eq, inArray } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { providerPayableInvoicePurchases, providerPayableInvoices } from '../../db/schema.js';

/**
 * Returns the first linked supplier payable invoice id (open or paid) for any
 * of the given purchases, checking both the M:N consolidation bridge and the
 * direct single-purchase foreign key.
 */
export function findLinkedPayableInvoiceId(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  purchaseIds: readonly string[]
): string | null {
  const uniqueIds = [...new Set(purchaseIds.filter(Boolean))];
  if (uniqueIds.length === 0) return null;

  const linkedBridge = db
    .select({ invoiceId: providerPayableInvoicePurchases.invoiceId })
    .from(providerPayableInvoicePurchases)
    .where(
      and(
        eq(providerPayableInvoicePurchases.tenantId, tenantId),
        inArray(providerPayableInvoicePurchases.purchaseId, uniqueIds)
      )
    )
    .get();
  if (linkedBridge) return linkedBridge.invoiceId;

  const linkedDirect = db
    .select({ invoiceId: providerPayableInvoices.id })
    .from(providerPayableInvoices)
    .where(
      and(
        eq(providerPayableInvoices.tenantId, tenantId),
        inArray(providerPayableInvoices.purchaseId, uniqueIds)
      )
    )
    .get();
  return linkedDirect?.invoiceId ?? null;
}

export function hasLinkedPayableForPurchases(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  purchaseIds: readonly string[]
): boolean {
  return findLinkedPayableInvoiceId(db, tenantId, purchaseIds) !== null;
}
