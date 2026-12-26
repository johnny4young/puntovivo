import {
  useFieldArray,
  useForm,
  useWatch,
  type UseFieldArrayReturn,
  type UseFormReturn,
  type UseFormRegisterReturn,
} from 'react-hook-form';
import { useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { MIN_OPERATIONAL_QUANTITY } from '@puntovivo/shared/unit-math';
import type { Product } from '@/types';
import { calculatePricing } from './pricing';
import { mapProductToForm } from './productForm.helpers';
import type {
  MarginAmountField,
  MarginPercentField,
  PricingField,
  ProductFormValues,
  ProductRole,
} from './productForm.types';

type PricingInput = { marginPercent: number } | { marginAmount: number } | { price: number };

/**
 * Inputs the form logic needs. Mirrors the subset of ProductFormModalProps
 * that drives react-hook-form: the mode + product seed the defaults, the
 * optional defaultName pre-fills create mode, and onSubmit / onCreated wire
 * the submit pipeline.
 */
export interface UseProductFormArgs {
  mode: ProductRole;
  product: Product | null;
  // explicit `| undefined` on optional fields.
  defaultName?: string | undefined;
  defaultBarcode?: string | undefined;
  onSubmit: (values: ProductFormValues) => Promise<Product | void>;
  onCreated?: ((product: Product) => void) | undefined;
  onInvalid?: (() => void) | undefined;
  defaultPharmacyEnabled?: boolean | undefined;
}

/**
 * Owns the react-hook-form wiring for the product form: the `useForm`
 * instance (with the create-mode `defaultName` prefill), the
 * `handleSubmit` wrapper that fires `onCreated` on create, the two
 * `useFieldArray` controllers, every pre-built `form.register(...)` field
 * config, the price/margin sync helpers, the base-unit + provider-duplicate
 * logic, and the render-time `useWatch` values the tabs/footer read. The
 * returned object is a single bundle threaded by prop into the tab
 * components — no context/provider.
 */
export interface UseProductFormReturn {
  form: UseFormReturn<ProductFormValues>;
  errors: UseFormReturn<ProductFormValues>['formState']['errors'];
  handleSubmit: ReturnType<UseFormReturn<ProductFormValues>['handleSubmit']>;
  unitAssignmentsFieldArray: UseFieldArrayReturn<ProductFormValues, 'unitAssignments', 'id'>;
  providerAssignmentsFieldArray: UseFieldArrayReturn<
    ProductFormValues,
    'providerAssignments',
    'id'
  >;
  costField: UseFormRegisterReturn<'cost'>;
  zeroCostConfirmedField: UseFormRegisterReturn<'zeroCostConfirmed'>;
  watchedCost: number;
  initialCostField: UseFormRegisterReturn<'initialCost'>;
  taxRateField: UseFormRegisterReturn<'taxRate'>;
  stockField: UseFormRegisterReturn<'stock'>;
  minStockField: UseFormRegisterReturn<'minStock'>;
  fractionStepField: UseFormRegisterReturn<'fractionStep'>;
  fractionMinimumField: UseFormRegisterReturn<'fractionMinimum'>;
  sellByFractionField: UseFormRegisterReturn<'sellByFraction'>;
  tracksLotsField: UseFormRegisterReturn<'tracksLots'>;
  tracksSerialsField: UseFormRegisterReturn<'tracksSerials'>;
  isReturnableContainerField: UseFormRegisterReturn<'isReturnableContainer'>;
  returnableDepositAmountField: UseFormRegisterReturn<'returnableDepositAmount'>;
  vatRateField: UseFormRegisterReturn<'vatRateId'>;
  syncTier: (
    priceField: PricingField,
    percentField: MarginPercentField,
    amountField: MarginAmountField,
    pricingInput: PricingInput
  ) => void;
  syncAllTiersFromCost: (cost: number) => void;
  handleBaseUnitChange: (index: number) => void;
  validateProviderAssignment: (providerId: string, index: number) => string | true;
  selectedVatRateId: string;
  selectedTaxComponentIds: string[];
  sellByFraction: boolean;
  tracksStock: boolean;
  /** Stock this product had when the form opened; 0 in create mode. */
  initialStock: number;
  tracksLots: boolean;
  tracksSerials: boolean;
  isReturnableContainer: boolean;
  isActive: boolean;
  pharmacyEnabled: boolean;
}

export function useProductForm({
  mode,
  product,
  defaultName,
  defaultBarcode,
  onSubmit,
  onCreated,
  onInvalid,
  defaultPharmacyEnabled = false,
}: UseProductFormArgs): UseProductFormReturn {
  const { t } = useTranslation('products');
  const form = useForm<ProductFormValues>({
    defaultValues: (() => {
      const base = mapProductToForm(product, defaultPharmacyEnabled);
      // only pre-fill on create mode; edit-mode never
      // overwrites the product's existing name.
      if (mode !== 'create') return base;
      return {
        ...base,
        ...(defaultName ? { name: defaultName } : {}),
        ...(defaultBarcode ? { barcode: defaultBarcode } : {}),
      };
    })(),
  });
  // wrap onSubmit so we can fire onCreated with the
  // returned product. handleSubmit from react-hook-form drops the
  // resolved value of the handler, so we capture it inside the
  // wrapper before the form library swallows it.
  const handleSubmit = form.handleSubmit(
    async values => {
      const result = await onSubmit(values);
      if (mode === 'create' && result && onCreated) {
        onCreated(result);
      }
    },
    () => onInvalid?.()
  );
  const selectedVatRateId = useWatch({
    control: form.control,
    name: 'vatRateId',
  });
  const selectedTaxComponentIds = useWatch({
    control: form.control,
    name: 'taxComponentVatRateIds',
  });
  const unitAssignmentsFieldArray = useFieldArray({
    control: form.control,
    name: 'unitAssignments',
  });
  const providerAssignmentsFieldArray = useFieldArray({
    control: form.control,
    name: 'providerAssignments',
  });

  const validateProviderAssignment = (providerId: string, index: number) => {
    if (!providerId) {
      return t('form.providerAssignments.providerRequired');
    }

    const duplicateIndex = form
      .getValues('providerAssignments')
      .findIndex(
        (assignment, assignmentIndex) =>
          assignmentIndex !== index && assignment.providerId === providerId
      );

    return duplicateIndex === -1 || t('form.providerAssignments.providerDuplicate');
  };

  const syncBaseUnitTierPrice = (
    priceField: PricingField,
    previousProductValue: number,
    nextProductValue: number
  ) => {
    const baseIndex = form.getValues('unitAssignments').findIndex(assignment => assignment.isBase);
    if (baseIndex < 0) return;

    const options = { shouldDirty: true, shouldValidate: true } as const;
    // A vertical template starts its explicit base assignment at the same
    // price as the product. Keep that linked value aligned until the operator
    // deliberately diverges the unit price. Existing catalogs are allowed to
    // keep an independent base-assignment price and must never be overwritten
    // merely because the product margin changed.
    if (priceField === 'price') {
      if (form.getValues(`unitAssignments.${baseIndex}.price`) === previousProductValue) {
        form.setValue(`unitAssignments.${baseIndex}.price`, nextProductValue, options);
      }
    } else if (priceField === 'price2') {
      if (form.getValues(`unitAssignments.${baseIndex}.price2`) === previousProductValue) {
        form.setValue(`unitAssignments.${baseIndex}.price2`, nextProductValue, options);
      }
    } else {
      if (form.getValues(`unitAssignments.${baseIndex}.price3`) === previousProductValue) {
        form.setValue(`unitAssignments.${baseIndex}.price3`, nextProductValue, options);
      }
    }
  };

  // Tiers whose margin the operator typed; a cost change keeps those margins and reprices.
  const marginLedTiers = useRef(new Set<PricingField>());
  const mirroredInitialCost = useRef(0);

  const syncTier = (
    priceField: PricingField,
    percentField: MarginPercentField,
    amountField: MarginAmountField,
    pricingInput: PricingInput
  ) => {
    if ('price' in pricingInput) marginLedTiers.current.delete(priceField);
    else marginLedTiers.current.add(priceField);
    const previousProductValue = form.getValues(priceField);
    const result = calculatePricing({ cost: form.getValues('cost'), ...pricingInput });
    form.setValue(priceField, result.price, { shouldDirty: true, shouldValidate: true });
    syncBaseUnitTierPrice(priceField, previousProductValue, result.price);
    form.setValue(percentField, result.marginPercent, { shouldDirty: true, shouldValidate: true });
    form.setValue(amountField, result.marginAmount, { shouldDirty: true, shouldValidate: true });
  };

  const syncAllTiersFromCost = (cost: number) => {
    form.setValue('cost', cost, { shouldDirty: true, shouldValidate: true });
    if (cost > 0 && form.getValues('zeroCostConfirmed')) {
      form.setValue('zeroCostConfirmed', false, { shouldDirty: true });
    }
    // A new product values its opening stock at cost until initial cost is typed apart.
    // The cost input stores its value before calling here, so compare with the last mirror.
    if (mode === 'create' && (form.getValues('initialCost') || 0) === mirroredInitialCost.current) {
      form.setValue('initialCost', cost, { shouldDirty: true, shouldValidate: true });
      mirroredInitialCost.current = cost;
    }

    const tiers: Array<[PricingField, MarginPercentField, MarginAmountField]> = [
      ['price', 'marginPercent1', 'marginAmount1'],
      ['price2', 'marginPercent2', 'marginAmount2'],
      ['price3', 'marginPercent3', 'marginAmount3'],
    ];

    for (const [priceField, percentField, amountField] of tiers) {
      const previousProductValue = form.getValues(priceField) || 0;
      if (marginLedTiers.current.has(priceField)) {
        const result = calculatePricing({ cost, marginPercent: form.getValues(percentField) });
        form.setValue(priceField, result.price, { shouldDirty: true, shouldValidate: true });
        syncBaseUnitTierPrice(priceField, previousProductValue, result.price);
        form.setValue(percentField, result.marginPercent, {
          shouldDirty: true,
          shouldValidate: true,
        });
        form.setValue(amountField, result.marginAmount, {
          shouldDirty: true,
          shouldValidate: true,
        });
        continue;
      }
      // An empty tier stays 0, which means it falls back to tier 1.
      const result =
        previousProductValue > 0
          ? calculatePricing({ cost, price: previousProductValue })
          : { marginPercent: 0, marginAmount: 0 };
      form.setValue(percentField, result.marginPercent, {
        shouldDirty: true,
        shouldValidate: true,
      });
      form.setValue(amountField, result.marginAmount, { shouldDirty: true, shouldValidate: true });
    }
  };

  const costField = form.register('cost', { min: 0, valueAsNumber: true });
  const zeroCostConfirmedField = form.register('zeroCostConfirmed');
  const watchedCost = useWatch({
    control: form.control,
    name: 'cost',
  });
  const initialCostField = form.register('initialCost', { min: 0, valueAsNumber: true });
  const taxRateField = form.register('taxRate', { min: 0, max: 100, valueAsNumber: true });
  const stockField = form.register('stock', {
    min: 0,
    valueAsNumber: true,
    validate: value => {
      const tracksLots = form.getValues('tracksLots');
      const tracksSerials = form.getValues('tracksSerials');
      if (!form.getValues('tracksStock')) {
        return value === 0 ? true : t('form.fields.serviceItemStockError');
      }
      if (!tracksLots && !tracksSerials) return true;
      if (
        (product?.tracksLots === true || product?.tracksSerials === true) &&
        value === product.stock
      ) {
        return true;
      }
      if (value === 0) return true;
      return tracksSerials
        ? t('form.fields.trackedStockError')
        : t('form.fields.tracksLotsStockError');
    },
  });
  const minStockField = form.register('minStock', { min: 0, valueAsNumber: true });
  const fractionStepField = form.register('fractionStep', {
    min: MIN_OPERATIONAL_QUANTITY,
    valueAsNumber: true,
  });
  const fractionMinimumField = form.register('fractionMinimum', {
    min: MIN_OPERATIONAL_QUANTITY,
    valueAsNumber: true,
  });
  const sellByFractionField = form.register('sellByFraction');
  const tracksLotsField = form.register('tracksLots');
  const tracksSerialsField = form.register('tracksSerials');
  const isReturnableContainerField = form.register('isReturnableContainer');
  const returnableDepositAmountField = form.register('returnableDepositAmount', {
    min: 0,
    valueAsNumber: true,
  });
  const vatRateField = form.register('vatRateId');
  const sellByFraction = useWatch({
    control: form.control,
    name: 'sellByFraction',
  });
  const tracksStock = useWatch({
    control: form.control,
    name: 'tracksStock',
  });
  const tracksLots = useWatch({
    control: form.control,
    name: 'tracksLots',
  });
  const tracksSerials = useWatch({
    control: form.control,
    name: 'tracksSerials',
  });
  const isReturnableContainer = useWatch({
    control: form.control,
    name: 'isReturnableContainer',
  });
  const isActive = useWatch({
    control: form.control,
    name: 'isActive',
  });
  const pharmacyEnabled = useWatch({
    control: form.control,
    name: 'pharmacyEnabled',
  });
  const { errors } = form.formState;

  const handleBaseUnitChange = (index: number) => {
    const assignments = form.getValues('unitAssignments');
    assignments.forEach((_, assignmentIndex) => {
      form.setValue(`unitAssignments.${assignmentIndex}.isBase`, assignmentIndex === index, {
        shouldDirty: true,
        shouldValidate: true,
      });
    });
    form.setValue(`unitAssignments.${index}.equivalence`, 1, {
      shouldDirty: true,
      shouldValidate: true,
    });
  };

  return {
    form,
    errors,
    handleSubmit,
    unitAssignmentsFieldArray,
    providerAssignmentsFieldArray,
    costField,
    zeroCostConfirmedField,
    watchedCost,
    initialCostField,
    taxRateField,
    stockField,
    minStockField,
    fractionStepField,
    fractionMinimumField,
    sellByFractionField,
    tracksLotsField,
    tracksSerialsField,
    isReturnableContainerField,
    returnableDepositAmountField,
    vatRateField,
    syncTier,
    syncAllTiersFromCost,
    handleBaseUnitChange,
    validateProviderAssignment,
    selectedVatRateId,
    selectedTaxComponentIds,
    sellByFraction,
    tracksStock,
    initialStock: product?.stock ?? 0,
    tracksLots,
    tracksSerials,
    isReturnableContainer,
    isActive,
    pharmacyEnabled,
  };
}
