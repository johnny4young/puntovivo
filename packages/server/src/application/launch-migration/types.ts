/** -123b — Structural context and result types for launch imports. */
import type { DatabaseInstance } from '../../db/index.js';
import type { UserRole } from '@puntovivo/shared/roles';

export interface LaunchMigrationContext {
  db: DatabaseInstance;
  tenantId: string;
  siteId: string | null;
  user: { id: string; role: UserRole };
  envelope?: { operationId: string; idempotencyKey?: string } | null;
  deviceId?: string | null;
}

export const PRODUCT_IMPORT_FIELDS = [
  'name',
  'sku',
  'description',
  'barcode',
  'unit',
  'price',
  'price2',
  'price3',
  'cost',
  'stock',
  'minStock',
  'taxName',
  'taxRate',
  'tracksStock',
  'tracksLots',
  'sellByFraction',
] as const;

export type ProductImportField = (typeof PRODUCT_IMPORT_FIELDS)[number];

export type ProductImportIssueCode =
  | 'required'
  | 'too_long'
  | 'invalid_number'
  | 'invalid_boolean'
  | 'unit_not_found'
  | 'ambiguous_unit'
  | 'tax_not_found'
  | 'ambiguous_tax'
  | 'out_of_range'
  | 'service_requires_zero_stock'
  | 'service_tracking_conflict'
  | 'lot_tracking_requires_zero_stock'
  | 'decimal_stock_whole_unit'
  | 'fractional_without_unit'
  | 'duplicate_file_sku'
  | 'duplicate_existing_sku'
  | 'duplicate_file_barcode'
  | 'duplicate_existing_barcode'
  | 'invalid_check_digit'
  | 'concurrent_duplicate'
  | 'import_failed'
  | 'stock_failed';

export interface ProductImportIssue {
  code: ProductImportIssueCode;
  field: ProductImportField;
}

export interface NormalizedLaunchProduct {
  name: string;
  sku: string;
  description: string | null;
  barcode: string | null;
  unit: string | null;
  unitId: string | null;
  price: number;
  price2: number;
  price3: number;
  cost: number;
  stock: number;
  minStock: number;
  taxName: string | null;
  taxRate: number;
  vatRateId: string | null;
  tracksStock: boolean;
  tracksLots: boolean;
  sellByFraction: boolean;
  sellByFractionSource: 'explicit' | 'inferred' | 'default';
  fractionStep: number | null;
  fractionMinimum: number | null;
}

export type ProductImportPreviewStatus = 'ready' | 'invalid' | 'duplicate';

export interface ProductImportPreviewRow {
  rowNumber: number;
  status: ProductImportPreviewStatus;
  normalized: NormalizedLaunchProduct;
  issues: ProductImportIssue[];
}

export const CUSTOMER_IMPORT_FIELDS = [
  'name',
  'taxId',
  'email',
  'phone',
  'address',
  'city',
  'state',
  'postalCode',
  'country',
  'notes',
] as const;

export const PROVIDER_IMPORT_FIELDS = [
  'name',
  'taxId',
  'email',
  'phone',
  'address',
  'contactName',
  'cityCode',
] as const;

export type CustomerImportField = (typeof CUSTOMER_IMPORT_FIELDS)[number];
export type ProviderImportField = (typeof PROVIDER_IMPORT_FIELDS)[number];
export type PartyImportField = CustomerImportField | ProviderImportField;

export type PartyImportIssueCode =
  | 'required'
  | 'too_long'
  | 'invalid_email'
  | 'city_not_found'
  | 'duplicate_file_name'
  | 'duplicate_existing_name'
  | 'duplicate_file_tax_id'
  | 'duplicate_existing_tax_id'
  | 'duplicate_file_email'
  | 'duplicate_existing_email'
  | 'concurrent_duplicate'
  | 'import_failed';

export interface PartyImportIssue {
  code: PartyImportIssueCode;
  field: PartyImportField;
}

export interface NormalizedLaunchCustomer {
  name: string;
  taxId: string | null;
  email: string | null;
  phone: string | null;
  address: string | null;
  city: string | null;
  state: string | null;
  postalCode: string | null;
  country: string | null;
  notes: string | null;
}

export interface NormalizedLaunchProvider {
  name: string;
  taxId: string | null;
  email: string | null;
  phone: string | null;
  address: string | null;
  contactName: string | null;
  cityCode: string | null;
  cityId: string | null;
}

export type PartyImportPreviewStatus = 'ready' | 'invalid' | 'duplicate';

export interface CustomerImportPreviewRow {
  rowNumber: number;
  status: PartyImportPreviewStatus;
  normalized: NormalizedLaunchCustomer;
  issues: PartyImportIssue[];
}

export interface ProviderImportPreviewRow {
  rowNumber: number;
  status: PartyImportPreviewStatus;
  normalized: NormalizedLaunchProvider;
  issues: PartyImportIssue[];
}

export const CUSTOMER_BALANCE_IMPORT_FIELDS = ['taxId', 'email', 'openingBalance', 'note'] as const;

export type CustomerBalanceImportField = (typeof CUSTOMER_BALANCE_IMPORT_FIELDS)[number];

export type CustomerBalanceImportIssueCode =
  | 'identity_required'
  | 'invalid_email'
  | 'invalid_number'
  | 'balance_must_be_positive'
  | 'out_of_range'
  | 'too_long'
  | 'customer_not_found'
  | 'ambiguous_customer'
  | 'identifier_conflict'
  | 'duplicate_file_customer'
  | 'duplicate_existing_balance'
  | 'import_failed';

export interface CustomerBalanceImportIssue {
  code: CustomerBalanceImportIssueCode;
  field: CustomerBalanceImportField;
}

export interface NormalizedLaunchCustomerBalance {
  customerId: string | null;
  customerName: string | null;
  taxId: string | null;
  email: string | null;
  openingBalance: number;
  note: string | null;
}

export interface CustomerBalanceImportPreviewRow {
  rowNumber: number;
  status: PartyImportPreviewStatus;
  normalized: NormalizedLaunchCustomerBalance;
  issues: CustomerBalanceImportIssue[];
}

export const OPENING_CASH_IMPORT_FIELDS = [
  'siteName',
  'registerName',
  'openingFloat',
  'denominations',
] as const;

export type OpeningCashImportField = (typeof OPENING_CASH_IMPORT_FIELDS)[number];

export type OpeningCashImportIssueCode =
  | 'required'
  | 'too_long'
  | 'invalid_number'
  | 'out_of_range'
  | 'invalid_denominations'
  | 'denomination_total_mismatch'
  | 'site_not_found'
  | 'ambiguous_site'
  | 'duplicate_file_register'
  | 'duplicate_existing_register'
  | 'active_register'
  | 'concurrent_register_change'
  | 'import_failed';

export interface OpeningCashImportIssue {
  code: OpeningCashImportIssueCode;
  field: OpeningCashImportField;
}

export interface NormalizedLaunchOpeningCash {
  siteId: string | null;
  siteName: string;
  registerName: string;
  openingFloat: number;
  denominations: Array<{ value: number; count: number }>;
  operation: 'create' | 'replace_default';
}

export interface OpeningCashImportPreviewRow {
  rowNumber: number;
  status: PartyImportPreviewStatus;
  normalized: NormalizedLaunchOpeningCash;
  issues: OpeningCashImportIssue[];
}

export const FISCAL_PROFILE_IMPORT_FIELDS = [
  'countryCode',
  'taxIdentifier',
  'economicActivityCode',
  'issueLocation',
  'administrativeAreaCode',
  'environment',
  'siteName',
  'resolutionNumber',
  'resolutionDate',
  'numberingPrefix',
  'rangeFrom',
  'rangeTo',
  'validFrom',
  'validUntil',
] as const;

/** Columns that together describe one Colombian DEE numbering range. */
export const FISCAL_PROFILE_NUMBERING_FIELDS = [
  'siteName',
  'resolutionNumber',
  'resolutionDate',
  'numberingPrefix',
  'rangeFrom',
  'rangeTo',
  'validFrom',
  'validUntil',
] as const satisfies readonly (typeof FISCAL_PROFILE_IMPORT_FIELDS)[number][];

export type FiscalProfileImportField = (typeof FISCAL_PROFILE_IMPORT_FIELDS)[number];
export type FiscalProfileCountryCode = 'CO' | 'MX' | 'CL';

export type FiscalProfileImportIssueCode =
  | 'required'
  | 'too_long'
  | 'unsupported_country'
  | 'tenant_country_mismatch'
  | 'invalid_tax_identifier'
  | 'invalid_check_digit'
  | 'invalid_activity_code'
  | 'invalid_issue_location'
  | 'invalid_administrative_area'
  | 'invalid_number'
  | 'invalid_range'
  | 'invalid_environment'
  | 'invalid_date'
  | 'invalid_prefix'
  | 'unknown_site'
  | 'numbering_range_rejected'
  | 'duplicate_file_profile'
  | 'duplicate_existing_profile'
  | 'existing_profile_conflict'
  | 'concurrent_profile_change'
  | 'import_failed';

/** A wrong check digit carries only the expected digit, never the identifier. */
export type FiscalProfileImportIssue =
  | {
      code: Exclude<FiscalProfileImportIssueCode, 'invalid_check_digit'>;
      field: FiscalProfileImportField;
    }
  | { code: 'invalid_check_digit'; field: 'taxIdentifier'; expectedDigit: number };

export interface NormalizedLaunchFiscalProfile {
  countryCode: FiscalProfileCountryCode | null;
  taxIdentifier: string;
  economicActivityCode: string | null;
  issueLocation: string | null;
  administrativeAreaCode: number | null;
  environment: string;
  /** DEE range to register with the profile; null when the row carries none. */
  numbering: NormalizedLaunchNumberingRange | null;
  activationRequired: true;
}

/** Numbering columns of a fiscal-profile row, parsed but not yet checked against the tenant. */
export interface NormalizedLaunchNumberingRange {
  siteName: string | null;
  resolutionNumber: string;
  resolutionDate: string;
  prefix: string;
  fromNumber: number;
  toNumber: number;
  validFrom: string;
  validUntil: string;
}

export interface FiscalProfileImportPreviewRow {
  rowNumber: number;
  status: PartyImportPreviewStatus;
  normalized: NormalizedLaunchFiscalProfile;
  issues: FiscalProfileImportIssue[];
}
