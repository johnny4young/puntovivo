/**
 * AI router shared helpers ( split).
 *
 * Leaf module: the tax-id normalizer + the provider lookup used by the invoice
 * OCR extract path to map a parsed supplier (NIT / name) to an existing
 * provider row. Imported by `invoiceOcr.ts`; never imports a router module.
 *
 * @module trpc/routers/ai/helpers
 */

import { and, eq } from 'drizzle-orm';
import { canonicalProviderTaxId } from '../../../application/providers/tax-id.js';
import { providers } from '../../../db/schema.js';
import type { DatabaseInstance } from '../../../db/index.js';

export async function findProviderIdForInvoice(
  db: DatabaseInstance,
  tenantId: string,
  supplier: { name: string; nit: string | null }
): Promise<string | null> {
  const rows = await db
    .select({
      id: providers.id,
      name: providers.name,
      taxId: providers.taxId,
      taxIdTypeCode: providers.taxIdTypeCode,
    })
    .from(providers)
    .where(and(eq(providers.tenantId, tenantId), eq(providers.isActive, true)))
    .all();
  const targetNit = canonicalProviderTaxId(supplier.nit, '31');
  if (targetNit) {
    const byNit = rows.find(
      row => canonicalProviderTaxId(row.taxId, row.taxIdTypeCode) === targetNit
    );
    if (byNit) return byNit.id;
  }

  const supplierName = supplier.name.trim().toLowerCase();
  if (!supplierName) return null;
  const byName = rows.find(row => {
    const candidate = row.name.trim().toLowerCase();
    return (
      candidate === supplierName ||
      supplierName.includes(candidate) ||
      candidate.includes(supplierName)
    );
  });
  return byName?.id ?? null;
}
