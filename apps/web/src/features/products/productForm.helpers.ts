import type { Product } from '@/types';
import { MIN_OPERATIONAL_QUANTITY } from '@puntovivo/shared/unit-math';
import { hasInvalidGs1CheckDigit } from '@puntovivo/shared/gs1';
import { normalizeProductProviderSelections } from './providerState';
import type { ProductFormValues } from './productForm.types';

export function createDefaultValues(pharmacyEnabled = false): ProductFormValues {
  return {
    name: '',
    sku: '',
    description: '',
    categoryId: '',
    providerId: '',
    vatRateId: '',
    taxComponentVatRateIds: [],
    locationId: '',
    barcode: '',
    imageUrl: '',
    cost: 0,
    zeroCostConfirmed: false,
    initialCost: 0,
    price: 0,
    price2: 0,
    price3: 0,
    marginPercent1: 0,
    marginPercent2: 0,
    marginPercent3: 0,
    marginAmount1: 0,
    marginAmount2: 0,
    marginAmount3: 0,
    taxRate: 0,
    stock: 0,
    minStock: 0,
    sellByFraction: false,
    fractionStep: MIN_OPERATIONAL_QUANTITY,
    fractionMinimum: MIN_OPERATIONAL_QUANTITY,
    tracksStock: true,
    tracksLots: false,
    tracksSerials: false,
    isReturnableContainer: false,
    returnableDepositAmount: 0,
    isActive: true,
    unitAssignments: [],
    providerAssignments: [],
    pharmacyEnabled,
    pharmacy: {
      activeIngredient: '',
      genericName: '',
      concentration: '',
      dosageForm: '',
      administrationRoute: '',
      presentation: '',
      dosesPerPack: '',
      cumCode: '',
      manufacturer: '',
      authorizationHolder: '',
      sanitaryRegistration: '',
      registrationExpiresAt: '',
      classification: 'otc',
      storageConditions: '',
      requiresColdChain: false,
    },
  };
}

export function mapProductToForm(
  product: Product | null,
  defaultPharmacyEnabled = false
): ProductFormValues {
  if (!product) {
    const defaults = createDefaultValues(defaultPharmacyEnabled);
    return defaultPharmacyEnabled
      ? { ...defaults, tracksStock: true, tracksLots: true, tracksSerials: false }
      : defaults;
  }

  const normalizedProviders = normalizeProductProviderSelections(product);

  return {
    name: product.name,
    sku: product.sku,
    description: product.description ?? '',
    categoryId: product.categoryId ?? '',
    providerId: normalizedProviders.primaryProviderId ?? '',
    vatRateId: product.vatRateId ?? '',
    taxComponentVatRateIds:
      product.taxComponents
        ?.map(component => component.vatRateId)
        .filter((id): id is string => id !== null) ??
      (product.vatRateId ? [product.vatRateId] : []),
    locationId: product.locationId ?? '',
    barcode: product.barcode ?? '',
    imageUrl: product.imageUrl ?? '',
    cost: product.cost ?? 0,
    zeroCostConfirmed: Boolean(product.zeroCostConfirmed),
    initialCost: product.initialCost ?? 0,
    price: product.price,
    price2: product.price2,
    price3: product.price3,
    marginPercent1: product.marginPercent1 ?? 0,
    marginPercent2: product.marginPercent2 ?? 0,
    marginPercent3: product.marginPercent3 ?? 0,
    marginAmount1: product.marginAmount1 ?? 0,
    marginAmount2: product.marginAmount2 ?? 0,
    marginAmount3: product.marginAmount3 ?? 0,
    taxRate: product.taxComponents?.[0]?.taxRate ?? product.taxRate,
    stock: product.stock,
    minStock: product.minStock,
    sellByFraction: product.sellByFraction,
    fractionStep: product.fractionStep ?? MIN_OPERATIONAL_QUANTITY,
    fractionMinimum: product.fractionMinimum ?? MIN_OPERATIONAL_QUANTITY,
    tracksStock: product.tracksStock ?? true,
    tracksLots: product.tracksLots,
    tracksSerials: product.tracksSerials ?? false,
    isReturnableContainer: product.isReturnableContainer ?? false,
    returnableDepositAmount: product.returnableDepositAmount ?? 0,
    isActive: product.isActive,
    unitAssignments:
      product.unitAssignments?.map(assignment => ({
        unitId: assignment.unitId,
        barcode: assignment.barcode ?? '',
        equivalence: assignment.equivalence,
        price: assignment.price,
        price2: assignment.price2 ?? 0,
        price3: assignment.price3 ?? 0,
        isBase: assignment.isBase,
      })) ?? [],
    providerAssignments: normalizedProviders.providerAssignments,
    pharmacyEnabled: product.pharmacy != null,
    pharmacy: {
      activeIngredient: product.pharmacy?.activeIngredient ?? '',
      genericName: product.pharmacy?.genericName ?? '',
      concentration: product.pharmacy?.concentration ?? '',
      dosageForm: product.pharmacy?.dosageForm ?? '',
      administrationRoute: product.pharmacy?.administrationRoute ?? '',
      presentation: product.pharmacy?.presentation ?? '',
      dosesPerPack:
        product.pharmacy?.dosesPerPack != null ? String(product.pharmacy.dosesPerPack) : '',
      cumCode: product.pharmacy?.cumCode ?? '',
      manufacturer: product.pharmacy?.manufacturer ?? '',
      authorizationHolder: product.pharmacy?.authorizationHolder ?? '',
      sanitaryRegistration: product.pharmacy?.sanitaryRegistration ?? '',
      registrationExpiresAt: product.pharmacy?.registrationExpiresAt ?? '',
      classification: product.pharmacy?.classification ?? 'otc',
      storageConditions: product.pharmacy?.storageConditions ?? '',
      requiresColdChain: product.pharmacy?.requiresColdChain ?? false,
    },
  };
}

export function parseNumber(value: string): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * Builds the `error` prop for SimpleFormField under
 * `exactOptionalPropertyTypes`: the prop is omitted entirely when there is
 * no message rather than passed as `undefined`.
 */
/** Mirrors the till's GS1 check; a code already stored stays editable, as on the server. */
export function validateBarcodeCheckDigit(
  value: string | null | undefined,
  storedCodes: ReadonlyArray<string | null | undefined>,
  message: string
): string | true {
  const code = value?.trim() ?? '';
  if (storedCodes.some(stored => stored?.trim() === code)) return true;
  return hasInvalidGs1CheckDigit(code) ? message : true;
}

export function errorProp(message: string | undefined): { error?: string } {
  return message ? { error: message } : {};
}

/**
 * Visual required marker. Renders the asterisk as a CSS `::after` pseudo
 * element on the field label so it stays presentation-only: it never lands
 * in the label's text content (keeping `getByLabelText('Name')` exact and
 * the accessible name clean — the required semantic is carried by
 * `aria-required` on the control instead).
 */
export const REQUIRED_LABEL =
  "[&>label]:after:ml-0.5 [&>label]:after:text-danger-600 [&>label]:after:content-['*']";
