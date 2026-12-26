// Product create/update payload builder, extracted from ProductsPage.tsx
// ( slice 32). Pure: maps the form values to the tRPC mutation input,
// normalizing the provider list (legacy single providerId + the multi-provider
// assignments) through normalizeProductProviders.

import { parseNumber } from './productForm.helpers';
import { normalizeProductProviders } from './providerState';
import type { ProductFormValues } from './ProductFormModal';

function buildProviderPayload(values: ProductFormValues) {
  const normalizedProviders = normalizeProductProviders({
    providerId: values.providerId,
    providerAssignments: values.providerAssignments,
  });

  return {
    providerId: normalizedProviders.primaryProviderId,
    providerAssignments: normalizedProviders.providerAssignments,
  };
}

/**
 * Whether a save should carry the stock field. A new product always sends
 * its opening stock. An edit sends it only when the operator changed the
 * field: stock is derived inventory state, so replaying the value captured
 * when the modal opened would undo every sale made since.
 */
export function shouldSendStock(
  values: Pick<ProductFormValues, 'stock' | 'tracksStock' | 'tracksLots' | 'tracksSerials'>,
  editing: { stock: number; catalogType?: string | null | undefined } | null
): boolean {
  if (!editing) return true;
  return (
    values.tracksStock &&
    !values.tracksLots &&
    !values.tracksSerials &&
    editing.catalogType !== 'variant_parent' &&
    values.stock !== editing.stock
  );
}

/**
 * Build the create/update payload from the product form values. The shape
 * matches the `products.create` / `products.update` tRPC inputs (the caller
 * adds `id` + `version` for the update path). Provider fields are normalized
 * so the single `providerId` and the multi-provider assignments stay
 * consistent; fraction step/minimum are nulled out when not sold by fraction.
 */
export async function buildProductPayload(
  values: ProductFormValues,
  options: { includeStock?: boolean } = {}
) {
  const providerPayload = buildProviderPayload(values);
  const unitAssignments = values.unitAssignments.map(assignment => ({
    unitId: assignment.unitId,
    // '' collapses to null on the server so the column stays two-state.
    barcode: (assignment.barcode ?? '').trim() || null,
    equivalence: assignment.equivalence,
    price: assignment.price,
    price2: assignment.price2,
    price3: assignment.price3,
    isBase: assignment.isBase,
  }));
  const pharmacy = values.pharmacyEnabled
    ? (await import('./productPharmacyPayload')).buildProductPharmacyPayload(values.pharmacy)
    : null;

  return {
    name: values.name,
    sku: values.sku,
    description: values.description || null,
    categoryId: values.categoryId || null,
    providerId: providerPayload.providerId,
    vatRateId: values.vatRateId || null,
    ...(values.taxComponentVatRateIds.length > 0
      ? {
          taxComponents: values.taxComponentVatRateIds.map(vatRateId => ({ vatRateId })),
        }
      : {}),
    locationId: values.locationId || null,
    barcode: values.barcode || null,
    imageUrl: values.imageUrl || null,
    cost: values.cost,
    zeroCostConfirmed:
      parseNumber(String(values.cost ?? 0)) === 0 ? Boolean(values.zeroCostConfirmed) : false,
    initialCost: values.initialCost,
    price: values.price,
    price2: values.price2,
    price3: values.price3,
    marginPercent1: values.marginPercent1,
    marginPercent2: values.marginPercent2,
    marginPercent3: values.marginPercent3,
    marginAmount1: values.marginAmount1,
    marginAmount2: values.marginAmount2,
    marginAmount3: values.marginAmount3,
    taxRate: values.taxRate,
    ...(options.includeStock === false || !values.tracksStock ? {} : { stock: values.stock }),
    minStock: values.minStock,
    sellByFraction: values.sellByFraction,
    fractionStep: values.sellByFraction ? values.fractionStep : null,
    fractionMinimum: values.sellByFraction ? values.fractionMinimum : null,
    tracksStock: values.tracksStock,
    tracksLots: values.tracksLots,
    tracksSerials: values.tracksSerials,
    isReturnableContainer: values.isReturnableContainer,
    returnableDepositAmount: values.isReturnableContainer
      ? Math.max(0, Number(values.returnableDepositAmount) || 0)
      : 0,
    isActive: values.isActive,
    ...(unitAssignments.length > 0 ? { unitAssignments } : {}),
    providerAssignments: providerPayload.providerAssignments,
    pharmacy,
  };
}
