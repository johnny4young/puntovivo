import { and, eq } from 'drizzle-orm';
import type { DatabaseInstance } from '../../db/index.js';
import { providerPayableInvoicePurchases, providerPayableInvoices } from '../../db/schema.js';

/**
 * Supplier invoice (open or paid) linked to a purchase, through either the M:N
 * consolidation bridge or the direct single-purchase foreign key.
 */
export function findLinkedPayableInvoiceId(
  db: Pick<DatabaseInstance, 'select'>,
  tenantId: string,
  purchaseId: string
): string | null {
  const linkedBridge = db
    .select({ invoiceId: providerPayableInvoicePurchases.invoiceId })
    .from(providerPayableInvoicePurchases)
    .where(
      and(
        eq(providerPayableInvoicePurchases.tenantId, tenantId),
        eq(providerPayableInvoicePurchases.purchaseId, purchaseId)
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
        eq(providerPayableInvoices.purchaseId, purchaseId)
      )
    )
    .get();
  return linkedDirect?.invoiceId ?? null;
}
