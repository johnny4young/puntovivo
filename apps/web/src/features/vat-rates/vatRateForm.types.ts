import type { VatRate } from '@/types';

export interface VatRateFormValues {
  name: string;
  rate: number;
  kind: 'iva' | 'inc';
  isActive: boolean;
  /** Re-stamp the products that already use this rate with the saved percentage. */
  applyToProducts: boolean;
}

const defaultValues: VatRateFormValues = {
  name: '',
  rate: 0,
  kind: 'iva',
  isActive: true,
  applyToProducts: false,
};

export function createVatRateFormValues(vatRate: VatRate | null): VatRateFormValues {
  if (!vatRate) return defaultValues;

  return {
    name: vatRate.name,
    rate: vatRate.rate,
    kind: vatRate.kind ?? 'iva',
    isActive: vatRate.isActive,
    applyToProducts: false,
  };
}
