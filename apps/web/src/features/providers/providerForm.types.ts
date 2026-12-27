import type { Provider } from '@/types';

export interface ProviderFormValues {
  name: string;
  contactName: string;
  taxId: string;
  isElectronicInvoicer: '' | 'true' | 'false';
  taxIdTypeCode: string;
  taxIdCheckDigit: string;
  isNonResident: boolean;
  personType: '' | 'natural' | 'legal';
  postalCode: string;
  countryCode: string;
  email: string;
  phone: string;
  address: string;
  cityId: string;
  isActive: boolean;
}

const defaultValues: ProviderFormValues = {
  name: '',
  contactName: '',
  taxId: '',
  isElectronicInvoicer: '',
  taxIdTypeCode: '',
  taxIdCheckDigit: '',
  isNonResident: false,
  personType: '',
  postalCode: '',
  countryCode: '',
  email: '',
  phone: '',
  address: '',
  cityId: '',
  isActive: true,
};

export function createProviderFormValues(provider: Provider | null): ProviderFormValues {
  if (!provider) return defaultValues;

  return {
    name: provider.name,
    contactName: provider.contactName ?? '',
    taxId: provider.taxId ?? '',
    isElectronicInvoicer:
      provider.isElectronicInvoicer === true
        ? 'true'
        : provider.isElectronicInvoicer === false
          ? 'false'
          : '',
    taxIdTypeCode: provider.taxIdTypeCode ?? '',
    taxIdCheckDigit: provider.taxIdCheckDigit ?? '',
    isNonResident: Boolean(provider.isNonResident),
    personType: provider.personType ?? '',
    postalCode: provider.postalCode ?? '',
    countryCode: provider.countryCode ?? '',
    email: provider.email ?? '',
    phone: provider.phone ?? '',
    address: provider.address ?? '',
    cityId: provider.cityId ?? '',
    isActive: provider.isActive,
  };
}

export function hasAdvancedProviderData(provider: Provider | null): boolean {
  if (!provider) return false;
  const values = createProviderFormValues(provider);
  return Boolean(
    values.taxId ||
    values.address ||
    values.cityId ||
    values.isElectronicInvoicer !== '' ||
    values.taxIdTypeCode ||
    values.postalCode ||
    values.isNonResident ||
    !values.isActive
  );
}
