import { createHash } from 'node:crypto';
import { dianIdentifierName } from '@puntovivo/shared/dian-identifier';
import { roundMoney } from '../../../../lib/money.js';
import {
  DIAN_DEE_NC_CORRECTION_CONCEPTS,
  DIAN_FEV_NC_CORRECTION_CONCEPTS,
  DIAN_NADS_CORRECTION_CONCEPTS,
  DIAN_ND_CORRECTION_CONCEPTS,
  type FiscalAdapterIssueInput,
  type FiscalAdapterLine,
} from '../../adapter.js';
import { computeNitVerificationDigit } from './nit.js';
import {
  readCoFiscalSettings,
  type CoFiscalSettings,
  type DianContingencyCause,
  type DianContingencyTypeCode,
} from './settings.js';

const DIAN_SCHEME_AGENCY_ID = '195';
const DIAN_SCHEME_AGENCY_NAME = 'CO, DIAN (Dirección de Impuestos y Aduanas Nacionales)';
const DIAN_NIT_TYPE_CODE = '31';
const DIAN_AUTH_PROVIDER_NIT = '800197268';
const DIAN_DEFAULT_MERCHANT_REGISTRATION = '0000000-00';
const DIAN_CONSUMIDOR_FINAL_ID = '222222222222';
/** DEE table 16.3: ticket of a P.O.S. register. */
const DIAN_POS_DOCUMENT_CODE = '20';

/** DIAN caps every POS extension value at 100 characters. */
const POS_EXTENSION_VALUE_MAX = 100;

/** Tenders the document declares; a payload without the list has only the dominant one. */
function declaredTenders(
  input: Pick<FiscalAdapterIssueInput, 'paymentMethod' | 'paymentMethods'>
): Array<string | undefined> {
  return input.paymentMethods?.length ? input.paymentMethods : [input.paymentMethod];
}

/** Whether part of the document is on credit, so it has a due date to declare. */
export function declaresCredit(
  input: Pick<FiscalAdapterIssueInput, 'paymentMethod' | 'paymentMethods'>
): boolean {
  return declaredTenders(input).includes('credit');
}

/**
 * Due date the XML declares for the credit part. DIAN rejects credit without one, so without
 * a term it is the issue date. A sale never falls due before it is issued; a note repeats the
 * date of its original, which may have passed.
 */
export function declaredDueDate({
  source,
  issueDate,
  creditDueDate = issueDate,
}: Pick<FiscalAdapterIssueInput, 'source' | 'issueDate' | 'creditDueDate'>): string {
  return (source === 'sale' || source === 'purchase') && creditDueDate < issueDate
    ? issueDate
    : creditDueDate;
}

/**
 * Map Puntovivo payment methods to DIAN Table 13.3.4.2 PaymentMeansCode and PaymentMeans ID
 * (1=Contado, 2=Crédito). `card` does not record debit or credit, so it declares 48.
 */
export function mapPaymentMethodToDianPaymentMeans(paymentMethod: string | null | undefined): {
  paymentFormId: '1' | '2';
  paymentMeansCode: string;
} {
  const normalized = (paymentMethod ?? 'cash').trim().toLowerCase();
  if (normalized === 'credit') {
    return { paymentFormId: '2', paymentMeansCode: 'ZZZ' };
  }
  if (normalized === 'cash') {
    return { paymentFormId: '1', paymentMeansCode: '10' };
  }
  if (normalized === 'card') {
    return { paymentFormId: '1', paymentMeansCode: '48' };
  }
  if (normalized === 'transfer') {
    return { paymentFormId: '1', paymentMeansCode: '47' };
  }
  return { paymentFormId: '1', paymentMeansCode: 'ZZZ' };
}

function buildDianAddressInner(args: {
  municipalityCode?: string | null | undefined;
  cityName?: string | null | undefined;
  postalZone?: string | null | undefined;
  departmentName?: string | null | undefined;
  departmentCode?: string | null | undefined;
  addressLine?: string | null | undefined;
  countryCode?: string | null | undefined;
}): string {
  const countryCode = (args.countryCode ?? 'CO').trim().toUpperCase() || 'CO';
  return (
    (args.municipalityCode ? `<cbc:ID>${escapeXml(args.municipalityCode)}</cbc:ID>` : '') +
    (args.cityName ? `<cbc:CityName>${escapeXml(args.cityName)}</cbc:CityName>` : '') +
    (args.postalZone ? `<cbc:PostalZone>${escapeXml(args.postalZone)}</cbc:PostalZone>` : '') +
    (args.departmentName
      ? `<cbc:CountrySubentity>${escapeXml(args.departmentName)}</cbc:CountrySubentity>`
      : '') +
    (args.departmentCode
      ? `<cbc:CountrySubentityCode>${escapeXml(args.departmentCode)}</cbc:CountrySubentityCode>`
      : '') +
    (args.addressLine
      ? `<cac:AddressLine><cbc:Line>${escapeXml(args.addressLine)}</cbc:Line></cac:AddressLine>`
      : '') +
    `<cac:Country><cbc:IdentificationCode>${escapeXml(countryCode)}</cbc:IdentificationCode><cbc:Name languageID="es">${countryCode === 'CO' ? 'Colombia' : escapeXml(countryCode)}</cbc:Name></cac:Country>`
  );
}

function buildSupplierPartyXml(
  input: FiscalAdapterIssueInput,
  settings: CoFiscalSettings,
  issuerAttrs: string,
  mode: 'draft' | 'dian'
): string {
  const issuerName = input.issuerName ?? input.issuerNit;
  const organizationType = settings.organizationType ?? '1';
  const taxRegimeCode = settings.taxRegimeCode ?? '48';
  const taxLevelCode = settings.taxLevelCode ?? 'R-99-PN';
  // The issuer group only admits 01 or 04. No setting states INC, so it counts when the
  // document charges it; without that, an issuer outside VAT stays undetermined.
  const schemeOutsideVat = input.incAmount > 0 ? '04' : 'ZZ';
  const issuerTaxSchemeCode = taxRegimeCode === '49' ? schemeOutsideVat : '01';
  const merchantReg =
    settings.merchantRegistration ?? (mode === 'draft' ? DIAN_DEFAULT_MERCHANT_REGISTRATION : null);
  const useDraftAddressDefaults = mode === 'draft' && !settings.municipalityCode;
  const addressInner = buildDianAddressInner({
    municipalityCode: settings.municipalityCode ?? (useDraftAddressDefaults ? '11001' : null),
    cityName: settings.municipalityName ?? (useDraftAddressDefaults ? 'Bogotá, D.C.' : null),
    postalZone: settings.postalZone,
    departmentName: settings.departmentName ?? (useDraftAddressDefaults ? 'Bogotá' : null),
    departmentCode: settings.departmentCode ?? (useDraftAddressDefaults ? '11' : null),
    addressLine:
      settings.addressLine ?? (mode === 'draft' ? 'Dirección fiscal no registrada' : null),
    countryCode: 'CO',
  });
  const contactXml = settings.fiscalEmail
    ? `<cac:Contact><cbc:ElectronicMail>${escapeXml(settings.fiscalEmail)}</cbc:ElectronicMail></cac:Contact>`
    : '';
  const merchantRegNameXml = merchantReg ? `<cbc:Name>${escapeXml(merchantReg)}</cbc:Name>` : '';

  return (
    `<cac:AccountingSupplierParty>` +
    `<cbc:AdditionalAccountID>${escapeXml(organizationType)}</cbc:AdditionalAccountID>` +
    `<cac:Party>` +
    `<cac:PartyName><cbc:Name>${escapeXml(issuerName)}</cbc:Name></cac:PartyName>` +
    `<cac:PhysicalLocation><cac:Address>${addressInner}</cac:Address></cac:PhysicalLocation>` +
    `<cac:PartyTaxScheme>` +
    `<cbc:RegistrationName>${escapeXml(issuerName)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${issuerAttrs}>${escapeXml(input.issuerNit)}</cbc:CompanyID>` +
    `<cbc:TaxLevelCode listName="${escapeXml(taxRegimeCode)}">${escapeXml(taxLevelCode)}</cbc:TaxLevelCode>` +
    `<cac:RegistrationAddress>${addressInner}</cac:RegistrationAddress>` +
    `${taxScheme(issuerTaxSchemeCode)}` +
    `</cac:PartyTaxScheme>` +
    `<cac:PartyLegalEntity>` +
    `<cbc:RegistrationName>${escapeXml(issuerName)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${issuerAttrs}>${escapeXml(input.issuerNit)}</cbc:CompanyID>` +
    `<cac:CorporateRegistrationScheme>` +
    (input.resolution.prefix ? `<cbc:ID>${escapeXml(input.resolution.prefix)}</cbc:ID>` : '') +
    merchantRegNameXml +
    `</cac:CorporateRegistrationScheme>` +
    `</cac:PartyLegalEntity>` +
    contactXml +
    `</cac:Party>` +
    `</cac:AccountingSupplierParty>`
  );
}

function isNoteKind(kind: FiscalAdapterIssueInput['kind']): boolean {
  return kind === 'NC' || kind === 'ND' || kind === 'NADS';
}

function isSupportDocumentKind(kind: FiscalAdapterIssueInput['kind']): boolean {
  return kind === 'DSE' || kind === 'NADS';
}

/** Seller (SNO) as AccountingSupplierParty for DSE / NADS per Annex DS v1.1. */
function buildDseSupplierPartyXml(input: FiscalAdapterIssueInput): string {
  const seller = input.buyer;
  const sellerAttrs = companyIdAttributes(seller.taxIdTypeCode, seller.taxId);
  const guessedLegal = seller.taxIdTypeCode === DIAN_NIT_TYPE_CODE;
  const accountId = (seller.personType ? seller.personType === 'legal' : guessedLegal) ? '1' : '2';
  const countryCode = (seller.countryCode ?? (seller.isNonResident ? seller.country : 'CO') ?? 'CO')
    .trim()
    .toUpperCase();
  const addressInner = buildDianAddressInner({
    municipalityCode: seller.isNonResident ? null : seller.municipalityCode,
    cityName: seller.city,
    postalZone: seller.postalCode,
    departmentName: seller.department,
    departmentCode: seller.isNonResident ? null : seller.departmentCode,
    addressLine: seller.address,
    countryCode,
  });
  const contactXml = seller.email
    ? `<cac:Contact><cbc:ElectronicMail>${escapeXml(seller.email)}</cbc:ElectronicMail></cac:Contact>`
    : '';

  return (
    `<cac:AccountingSupplierParty>` +
    `<cbc:AdditionalAccountID>${accountId}</cbc:AdditionalAccountID>` +
    `<cac:Party>` +
    `<cac:PartyName><cbc:Name>${escapeXml(seller.name)}</cbc:Name></cac:PartyName>` +
    `<cac:PhysicalLocation><cac:Address>${addressInner}</cac:Address></cac:PhysicalLocation>` +
    `<cac:PartyTaxScheme>` +
    `<cbc:RegistrationName>${escapeXml(seller.name)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${sellerAttrs}>${escapeXml(seller.taxId)}</cbc:CompanyID>` +
    `<cbc:TaxLevelCode listName="49">R-99-PN</cbc:TaxLevelCode>` +
    `<cac:RegistrationAddress>${addressInner}</cac:RegistrationAddress>` +
    `${taxScheme('ZZ')}` +
    `</cac:PartyTaxScheme>` +
    `<cac:PartyLegalEntity>` +
    `<cbc:RegistrationName>${escapeXml(seller.name)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${sellerAttrs}>${escapeXml(seller.taxId)}</cbc:CompanyID>` +
    `</cac:PartyLegalEntity>` +
    contactXml +
    `</cac:Party>` +
    `</cac:AccountingSupplierParty>`
  );
}

/** Acquirer (ABS / tenant) as AccountingCustomerParty for DSE / NADS per Annex DS v1.1. */
function buildDseCustomerPartyXml(
  input: FiscalAdapterIssueInput,
  settings: CoFiscalSettings,
  issuerAttrs: string,
  mode: 'draft' | 'dian'
): string {
  const acquirerName = input.issuerName ?? input.issuerNit;
  const organizationType = settings.organizationType ?? '1';
  const taxRegimeCode = settings.taxRegimeCode ?? '48';
  const taxLevelCode = settings.taxLevelCode ?? 'R-99-PN';
  const acquirerTaxSchemeCode = taxRegimeCode === '49' ? 'ZZ' : '01';
  const useDraftAddressDefaults = mode === 'draft' && !settings.municipalityCode;
  const addressInner = buildDianAddressInner({
    municipalityCode: settings.municipalityCode ?? (useDraftAddressDefaults ? '11001' : null),
    cityName: settings.municipalityName ?? (useDraftAddressDefaults ? 'Bogotá, D.C.' : null),
    postalZone: settings.postalZone,
    departmentName: settings.departmentName ?? (useDraftAddressDefaults ? 'Bogotá' : null),
    departmentCode: settings.departmentCode ?? (useDraftAddressDefaults ? '11' : null),
    addressLine:
      settings.addressLine ?? (mode === 'draft' ? 'Dirección fiscal no registrada' : null),
    countryCode: 'CO',
  });
  const contactXml = settings.fiscalEmail
    ? `<cac:Contact><cbc:ElectronicMail>${escapeXml(settings.fiscalEmail)}</cbc:ElectronicMail></cac:Contact>`
    : '';

  return (
    `<cac:AccountingCustomerParty>` +
    `<cbc:AdditionalAccountID>${escapeXml(organizationType)}</cbc:AdditionalAccountID>` +
    `<cac:Party>` +
    `<cac:PartyName><cbc:Name>${escapeXml(acquirerName)}</cbc:Name></cac:PartyName>` +
    `<cac:PhysicalLocation><cac:Address>${addressInner}</cac:Address></cac:PhysicalLocation>` +
    `<cac:PartyTaxScheme>` +
    `<cbc:RegistrationName>${escapeXml(acquirerName)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${issuerAttrs}>${escapeXml(input.issuerNit)}</cbc:CompanyID>` +
    `<cbc:TaxLevelCode listName="${escapeXml(taxRegimeCode)}">${escapeXml(taxLevelCode)}</cbc:TaxLevelCode>` +
    `<cac:RegistrationAddress>${addressInner}</cac:RegistrationAddress>` +
    `${taxScheme(acquirerTaxSchemeCode)}` +
    `</cac:PartyTaxScheme>` +
    `<cac:PartyLegalEntity>` +
    `<cbc:RegistrationName>${escapeXml(acquirerName)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${issuerAttrs}>${escapeXml(input.issuerNit)}</cbc:CompanyID>` +
    `</cac:PartyLegalEntity>` +
    contactXml +
    `</cac:Party>` +
    `</cac:AccountingCustomerParty>`
  );
}

function isDeeFamily(input: FiscalAdapterIssueInput): boolean {
  return input.kind === 'DEE' || input.originalKind === 'DEE';
}

function isConsumidorFinal(input: FiscalAdapterIssueInput): boolean {
  return input.buyer.taxId.replace(/\D/g, '') === DIAN_CONSUMIDOR_FINAL_ID;
}

function buildCustomerPartyXml(input: FiscalAdapterIssueInput): string {
  const consumidorFinal = isConsumidorFinal(input);
  const deeFamily = isDeeFamily(input);
  const taxIdTypeCode = consumidorFinal ? '13' : input.buyer.taxIdTypeCode;
  const buyerAttrs = companyIdAttributes(taxIdTypeCode, input.buyer.taxId);
  // Without a customer record that states them, the id type suggests person type and regime.
  const { personType, vatResponsible } = consumidorFinal ? {} : input.buyer;
  const guessedLegal = taxIdTypeCode === DIAN_NIT_TYPE_CODE;
  const buyerAccountId = (personType ? personType === 'legal' : guessedLegal) ? '1' : '2';
  const buyerRegime = (vatResponsible ?? guessedLegal) ? '48' : '49';
  // DIAN rejects an equivalent document whose buyer tax scheme is not ZZ.
  const buyerTaxSchemeCode = buyerRegime === '48' && !deeFamily ? '01' : 'ZZ';
  const partyIdentification =
    buyerAccountId === '2' || deeFamily
      ? `<cac:PartyIdentification><cbc:ID ${buyerAttrs}>${escapeXml(input.buyer.taxId)}</cbc:ID></cac:PartyIdentification>`
      : '';
  // An anonymous sale must not carry a personal email into the fiscal document.
  const buyerContact =
    input.buyer.email && !consumidorFinal
      ? `<cac:Contact><cbc:ElectronicMail>${escapeXml(input.buyer.email)}</cbc:ElectronicMail></cac:Contact>`
      : '';

  // The optional address groups stay out: customers have no DANE codes, and
  // DIAN rejects a registration address without them.
  return (
    `<cac:AccountingCustomerParty>` +
    `<cbc:AdditionalAccountID>${buyerAccountId}</cbc:AdditionalAccountID>` +
    `<cac:Party>` +
    partyIdentification +
    `<cac:PartyName><cbc:Name>${escapeXml(input.buyer.name)}</cbc:Name></cac:PartyName>` +
    `<cac:PartyTaxScheme>` +
    `<cbc:RegistrationName>${escapeXml(input.buyer.name)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${buyerAttrs}>${escapeXml(input.buyer.taxId)}</cbc:CompanyID>` +
    `<cbc:TaxLevelCode listName="${buyerRegime}">R-99-PN</cbc:TaxLevelCode>` +
    `${taxScheme(buyerTaxSchemeCode)}` +
    `</cac:PartyTaxScheme>` +
    `<cac:PartyLegalEntity>` +
    `<cbc:RegistrationName>${escapeXml(input.buyer.name)}</cbc:RegistrationName>` +
    `<cbc:CompanyID ${buyerAttrs}>${escapeXml(input.buyer.taxId)}</cbc:CompanyID>` +
    `</cac:PartyLegalEntity>` +
    buyerContact +
    `</cac:Party>` +
    `</cac:AccountingCustomerParty>`
  );
}

function buildPaymentMeansXml(input: FiscalAdapterIssueInput): string {
  // DIAN repeats the group per tender; the credit part goes first so no reader takes it as paid.
  const groups = declaredTenders(input)
    .map(mapPaymentMethodToDianPaymentMeans)
    .sort((a, b) => b.paymentFormId.localeCompare(a.paymentFormId))
    .map(({ paymentFormId, paymentMeansCode }) => {
      const dueDateXml =
        paymentFormId === '2'
          ? `<cbc:PaymentDueDate>${escapeXml(declaredDueDate(input))}</cbc:PaymentDueDate>`
          : '';
      return (
        `<cac:PaymentMeans>` +
        `<cbc:ID>${paymentFormId}</cbc:ID>` +
        `<cbc:PaymentMeansCode>${escapeXml(paymentMeansCode)}</cbc:PaymentMeansCode>` +
        dueDateXml +
        `</cac:PaymentMeans>`
      );
    });
  return [...new Set(groups)].join('');
}

function posExtension(
  wrapper: string,
  group: string,
  pairs: ReadonlyArray<readonly [name: string, value: string]>
): string {
  const content = pairs
    .map(
      ([name, value]) =>
        `<Name>${name}</Name><Value>${escapeXml(value.slice(0, POS_EXTENSION_VALUE_MAX))}</Value>`
    )
    .join('');
  return `<ext:UBLExtension><ext:ExtensionContent><${wrapper}><${group}>${content}</${group}></${wrapper}></ext:ExtensionContent></ext:UBLExtension>`;
}

/** The three POS extensions: literal Name/Value pairs, each group in its own UBLExtension. */
function buildDeePosExtensionsXml(
  input: FiscalAdapterIssueInput,
  settings: CoFiscalSettings
): string {
  if (input.kind !== 'DEE') return '';
  const register = input.posRegister;
  const location = [register?.siteName, settings.addressLine].filter(Boolean).join(' - ');
  return (
    posExtension('FabricanteSoftware', 'InformacionDelFabricanteDelSoftware', [
      ['NombreApellido', 'Puntovivo'],
      ['RazonSocial', 'Puntovivo POS'],
      ['NombreSoftware', 'Puntovivo'],
    ]) +
    posExtension('BeneficiosComprador', 'InformacionBeneficiosComprador', [
      ['Codigo', input.buyer.taxId],
      ['NombresApellidos', input.buyer.name],
      ['Puntos', '0'],
    ]) +
    posExtension('PuntoVenta', 'InformacionCajaVenta', [
      ['PlacaCaja', register?.registerName || input.resolution.prefix || 'POS'],
      ['UbicaciónCaja', location || 'Caja Principal'],
      ['Cajero', register?.cashierName || 'POS'],
      ['TipoCaja', 'POS'],
      ['CódigoVenta', input.resolution.documentNumber],
      ['SubTotal', amount(input.subtotal)],
    ])
  );
}

export interface DianContingencyMetadata {
  typeCode: DianContingencyTypeCode;
  cause: DianContingencyCause;
  reason?: string | undefined;
}

export interface ColombiaUbl21BuildOptions {
  /** 'draft' preserves local inspection identifiers; 'dian' emits DIAN 1.9 / DEE POS 1.0 / DS 1.1 profile IDs. */
  mode?: 'draft' | 'dian';
  contingency?: DianContingencyMetadata | undefined;
  /** Bogotá YYYY-MM-DD derived from the DSE signing instant (Annex DSFC02b). */
  dsePeriodDate?: string | undefined;
}

// Strip XML 1.0 illegal control characters and unpaired UTF-16 surrogates
// before XML entity escaping so arbitrary cashier notes cannot break signing.
function stripIllegalXmlChars(input: string): string {
  let out = '';
  for (let i = 0; i < input.length; i++) {
    const code = input.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = i + 1 < input.length ? input.charCodeAt(i + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += input[i]! + input[i + 1]!;
        i++;
      }
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) continue;
    if (
      code === 0x09 ||
      code === 0x0a ||
      code === 0x0d ||
      (code >= 0x20 && code <= 0x7e) ||
      (code >= 0x80 && code <= 0xd7ff) ||
      (code >= 0xe000 && code <= 0xfffd)
    ) {
      out += input[i]!;
    }
  }
  return out;
}

function truncateCodePoints(input: string, maxCodePoints: number): string {
  const points = Array.from(input);
  return points.length <= maxCodePoints ? input : points.slice(0, maxCodePoints).join('');
}

function escapeXml(value: unknown): string {
  return stripIllegalXmlChars(String(value ?? ''))
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&apos;');
}

function amount(value: number): string {
  return roundMoney(value).toFixed(2);
}

function taxName(code: string): string {
  if (code === '04') return 'INC';
  if (code === '03') return 'ICA';
  if (code === 'ZZ') return 'No aplica';
  return 'IVA';
}

function taxScheme(code: string): string {
  return `<cac:TaxScheme><cbc:ID>${escapeXml(code)}</cbc:ID><cbc:Name>${taxName(code)}</cbc:Name></cac:TaxScheme>`;
}

function companyIdAttributes(taxIdTypeCode: string, taxIdDigits: string): string {
  const digits = taxIdDigits.replace(/\D/g, '');
  const dvAttr =
    taxIdTypeCode === DIAN_NIT_TYPE_CODE && digits.length >= 5
      ? ` schemeID="${computeNitVerificationDigit(digits)}"`
      : '';
  return `schemeAgencyID="${DIAN_SCHEME_AGENCY_ID}" schemeAgencyName="${escapeXml(DIAN_SCHEME_AGENCY_NAME)}"${dvAttr} schemeName="${escapeXml(taxIdTypeCode)}"`;
}

function lineTaxComponents(line: FiscalAdapterLine) {
  return line.taxComponents?.length
    ? line.taxComponents
    : [
        {
          componentKey: `legacy:${line.taxCategoryCode}:${line.taxRate}`,
          taxKind: line.taxCategoryCode === '04' ? ('inc' as const) : ('iva' as const),
          taxRate: line.taxRate,
          taxableAmount: roundMoney(line.lineTotal - line.taxAmount),
          taxAmount: line.taxAmount,
          taxCategoryCode: line.taxCategoryCode,
          position: 0,
        },
      ];
}

function lineTaxSubtotals(currency: string, line: FiscalAdapterLine): string {
  return lineTaxComponents(line)
    .map(
      component =>
        `<cac:TaxSubtotal><cbc:TaxableAmount currencyID="${escapeXml(currency)}">${amount(component.taxableAmount)}</cbc:TaxableAmount><cbc:TaxAmount currencyID="${escapeXml(currency)}">${amount(component.taxAmount)}</cbc:TaxAmount><cac:TaxCategory><cbc:Percent>${amount(component.taxRate)}</cbc:Percent>${taxScheme(component.taxCategoryCode)}</cac:TaxCategory></cac:TaxSubtotal>`
    )
    .join('');
}

interface AggregatedTaxBucket {
  schemeCode: string;
  rate: number;
  taxableAmount: number;
  taxAmount: number;
}

function aggregateTaxBuckets(
  input: FiscalAdapterIssueInput
): Map<string, Map<string, AggregatedTaxBucket>> {
  const byScheme = new Map<string, Map<string, AggregatedTaxBucket>>();

  for (const line of input.lines) {
    for (const component of lineTaxComponents(line)) {
      const schemeCode = component.taxCategoryCode || '01';
      const rateKey = roundMoney(component.taxRate).toFixed(2);
      let schemeMap = byScheme.get(schemeCode);
      if (!schemeMap) {
        schemeMap = new Map();
        byScheme.set(schemeCode, schemeMap);
      }
      const existing = schemeMap.get(rateKey);
      if (existing) {
        existing.taxableAmount = roundMoney(existing.taxableAmount + component.taxableAmount);
        existing.taxAmount = roundMoney(existing.taxAmount + component.taxAmount);
      } else {
        schemeMap.set(rateKey, {
          schemeCode,
          rate: roundMoney(component.taxRate),
          taxableAmount: roundMoney(component.taxableAmount),
          taxAmount: roundMoney(component.taxAmount),
        });
      }
    }
  }

  return byScheme;
}

/** Header tax amount per DIAN scheme code as the XML reports it (01 IVA, 04 INC, 03 ICA). */
export function colombiaTaxSchemeTotals(input: FiscalAdapterIssueInput): Map<string, number> {
  const totals = new Map<string, number>();
  for (const [schemeCode, buckets] of aggregateTaxBuckets(input)) {
    totals.set(
      schemeCode,
      roundMoney([...buckets.values()].reduce((sum, bucket) => sum + bucket.taxAmount, 0))
    );
  }
  return totals;
}

/**
 * Group document-level TaxTotal blocks by DIAN tax scheme (01 IVA, 04 INC, 03 ICA)
 * and TaxSubtotal rows by (scheme, rate), matching DIAN Anexo Técnico 1.9 / DEE POS 1.0.
 */
function buildHeaderTaxTotals(currency: string, input: FiscalAdapterIssueInput): string {
  const byScheme = aggregateTaxBuckets(input);
  if (byScheme.size === 0) {
    return `<cac:TaxTotal><cbc:TaxAmount currencyID="${currency}">0.00</cbc:TaxAmount><cac:TaxSubtotal><cbc:TaxableAmount currencyID="${currency}">${amount(input.subtotal)}</cbc:TaxableAmount><cbc:TaxAmount currencyID="${currency}">0.00</cbc:TaxAmount><cac:TaxCategory><cbc:Percent>0.00</cbc:Percent>${taxScheme('01')}</cac:TaxCategory></cac:TaxSubtotal></cac:TaxTotal>`;
  }

  const orderedSchemes = [...byScheme.keys()].sort();
  return orderedSchemes
    .map(schemeCode => {
      const rateMap = byScheme.get(schemeCode)!;
      const buckets = [...rateMap.values()].sort((a, b) => a.rate - b.rate);
      const schemeTotal = roundMoney(buckets.reduce((sum, bucket) => sum + bucket.taxAmount, 0));
      const subtotals = buckets
        .map(
          bucket =>
            `<cac:TaxSubtotal><cbc:TaxableAmount currencyID="${currency}">${amount(bucket.taxableAmount)}</cbc:TaxableAmount><cbc:TaxAmount currencyID="${currency}">${amount(bucket.taxAmount)}</cbc:TaxAmount><cac:TaxCategory><cbc:Percent>${amount(bucket.rate)}</cbc:Percent>${taxScheme(bucket.schemeCode)}</cac:TaxCategory></cac:TaxSubtotal>`
        )
        .join('');
      return `<cac:TaxTotal><cbc:TaxAmount currencyID="${currency}">${amount(schemeTotal)}</cbc:TaxAmount>${subtotals}</cac:TaxTotal>`;
    })
    .join('');
}

function documentShape(
  input: Pick<FiscalAdapterIssueInput, 'kind' | 'originalKind' | 'buyer'>,
  contingencyTypeCode: DianContingencyTypeCode | null
) {
  const { kind, originalKind } = input;
  const correctsInvoice = originalKind === 'FEV';
  if (kind === 'DSE') {
    return {
      root: 'Invoice',
      namespace: 'urn:oasis:names:specification:ubl:schema:xsd:Invoice-2',
      line: 'InvoiceLine',
      quantity: 'InvoicedQuantity',
      typeElement: 'InvoiceTypeCode' as const,
      typeCode: '05',
      monetaryTotal: 'LegalMonetaryTotal' as const,
      ublVersionId: 'UBL 2.1',
      customizationId: input.buyer.isNonResident ? '11' : '10',
      profileId:
        'DIAN 2.1: documento soporte en adquisiciones efectuadas a no obligados a facturar.',
    } as const;
  }
  if (kind === 'NADS') {
    return {
      root: 'CreditNote',
      namespace: 'urn:oasis:names:specification:ubl:schema:xsd:CreditNote-2',
      line: 'CreditNoteLine',
      quantity: 'CreditedQuantity',
      typeElement: 'CreditNoteTypeCode' as const,
      typeCode: '95',
      monetaryTotal: 'LegalMonetaryTotal' as const,
      ublVersionId: 'UBL 2.1',
      customizationId: input.buyer.isNonResident ? '11' : '10',
      profileId:
        'DIAN 2.1: Nota de ajuste al documento soporte en adquisiciones efectuadas a sujetos no obligados a expedir factura o documento equivalente',
    } as const;
  }
  if (kind === 'NC') {
    return {
      root: 'CreditNote',
      namespace: 'urn:oasis:names:specification:ubl:schema:xsd:CreditNote-2',
      line: 'CreditNoteLine',
      quantity: 'CreditedQuantity',
      typeElement: 'CreditNoteTypeCode' as const,
      // 91 = nota crédito de la factura; 94 = nota de ajuste crédito al documento equivalente.
      typeCode: correctsInvoice ? '91' : '94',
      monetaryTotal: 'LegalMonetaryTotal' as const,
      ublVersionId: '2.1',
      customizationId: '20',
      profileId: correctsInvoice
        ? 'DIAN 2.1: Nota Crédito de Factura Electrónica de Venta'
        : 'DIAN 2.1: Nota de ajuste crédito al documento equivalente',
    } as const;
  }
  if (kind === 'ND') {
    return {
      root: 'DebitNote',
      namespace: 'urn:oasis:names:specification:ubl:schema:xsd:DebitNote-2',
      line: 'DebitNoteLine',
      quantity: 'DebitedQuantity',
      // UBL 2.1 DebitNoteType has no DebitNoteTypeCode element in XSD.
      typeElement: null,
      typeCode: correctsInvoice ? '92' : '93',
      monetaryTotal: 'RequestedMonetaryTotal' as const,
      ublVersionId: '2.1',
      customizationId: correctsInvoice ? '30' : '20',
      profileId: correctsInvoice
        ? 'DIAN 2.1: Nota Débito de Factura Electrónica de Venta'
        : 'DIAN 2.1: Nota de ajuste débito al documento equivalente',
    } as const;
  }
  const typeCode = contingencyTypeCode ?? (kind === 'FEV' ? '01' : DIAN_POS_DOCUMENT_CODE);
  return {
    root: 'Invoice',
    namespace: 'urn:oasis:names:specification:ubl:schema:xsd:Invoice-2',
    line: 'InvoiceLine',
    quantity: 'InvoicedQuantity',
    typeElement: 'InvoiceTypeCode' as const,
    typeCode,
    monetaryTotal: 'LegalMonetaryTotal' as const,
    ublVersionId: '2.1',
    customizationId: kind === 'FEV' ? '10' : '20',
    profileId:
      kind === 'FEV'
        ? 'DIAN 2.1: Factura Electrónica de Venta'
        : 'DIAN 2.1: Documento Equivalente Electrónico del Tiquete de Máquina Registradora con Sistema P.O.S.',
  } as const;
}

function buildDianExtensions(input: FiscalAdapterIssueInput, documentCode: string): string {
  const settings = readCoFiscalSettings(input.tenantSettings);
  const issuerDigits = input.issuerNit.replace(/\D/g, '');
  const issuerAttrs = companyIdAttributes(DIAN_NIT_TYPE_CODE, issuerDigits);
  const softwareId = settings.softwareId ?? '';
  const softwareSecurityCode =
    softwareId && settings.softwarePin
      ? createHash('sha384')
          .update(`${softwareId}${settings.softwarePin}${input.resolution.documentNumber}`)
          .digest('hex')
      : '';
  const qrHost =
    input.environment === '1'
      ? 'https://catalogo-vpfe.dian.gov.co/document/searchqr'
      : 'https://catalogo-vpfe-hab.dian.gov.co/document/searchqr';
  const qrUrl = `${qrHost}?documentkey=${documentCode}`;
  const invoiceControl =
    input.kind === 'DSE'
      ? `<sts:InvoiceControl>` +
        `<sts:InvoiceAuthorization>${escapeXml(input.resolution.resolutionNumber)}</sts:InvoiceAuthorization>` +
        (input.resolution.validFrom && input.resolution.validUntil
          ? `<sts:AuthorizationPeriod><cbc:StartDate>${escapeXml(input.resolution.validFrom.slice(0, 10))}</cbc:StartDate><cbc:EndDate>${escapeXml(input.resolution.validUntil.slice(0, 10))}</cbc:EndDate></sts:AuthorizationPeriod>`
          : '') +
        `<sts:AuthorizedInvoices>` +
        `<sts:Prefix>${escapeXml(input.resolution.prefix)}</sts:Prefix>` +
        (input.resolution.fromNumber !== undefined
          ? `<sts:From>${escapeXml(input.resolution.fromNumber)}</sts:From>`
          : '') +
        (input.resolution.toNumber !== undefined
          ? `<sts:To>${escapeXml(input.resolution.toNumber)}</sts:To>`
          : '') +
        `</sts:AuthorizedInvoices>` +
        `</sts:InvoiceControl>`
      : input.kind === 'FEV' || input.kind === 'DEE'
        ? `<sts:InvoiceControl><sts:InvoiceAuthorization>${escapeXml(input.resolution.resolutionNumber)}</sts:InvoiceAuthorization><sts:AuthorizedInvoices><sts:Prefix>${escapeXml(input.resolution.prefix)}</sts:Prefix></sts:AuthorizedInvoices></sts:InvoiceControl>`
        : '';

  return (
    `<ext:UBLExtensions>` +
    `<ext:UBLExtension><ext:ExtensionContent>` +
    `<sts:DianExtensions>` +
    invoiceControl +
    `<sts:InvoiceSource><cbc:IdentificationCode listAgencyID="6" listAgencyName="United Nations Economic Commission for Europe" listSchemeURI="urn:oasis:names:specification:ubl:codelist:gc:CountryIdentificationCode-2.1">CO</cbc:IdentificationCode></sts:InvoiceSource>` +
    `<sts:SoftwareProvider><sts:ProviderID ${issuerAttrs}>${escapeXml(issuerDigits || input.issuerNit)}</sts:ProviderID><sts:SoftwareID schemeAgencyID="${DIAN_SCHEME_AGENCY_ID}" schemeAgencyName="${escapeXml(DIAN_SCHEME_AGENCY_NAME)}">${escapeXml(softwareId)}</sts:SoftwareID></sts:SoftwareProvider>` +
    `<sts:SoftwareSecurityCode schemeAgencyID="${DIAN_SCHEME_AGENCY_ID}" schemeAgencyName="${escapeXml(DIAN_SCHEME_AGENCY_NAME)}">${escapeXml(softwareSecurityCode)}</sts:SoftwareSecurityCode>` +
    `<sts:AuthorizationProvider><sts:AuthorizationProviderID schemeAgencyID="${DIAN_SCHEME_AGENCY_ID}" schemeAgencyName="${escapeXml(DIAN_SCHEME_AGENCY_NAME)}" schemeID="4" schemeName="31">${DIAN_AUTH_PROVIDER_NIT}</sts:AuthorizationProviderID></sts:AuthorizationProvider>` +
    `<sts:QRCode>${escapeXml(qrUrl)}</sts:QRCode>` +
    `</sts:DianExtensions>` +
    `</ext:ExtensionContent></ext:UBLExtension>` +
    buildDeePosExtensionsXml(input, settings) +
    `<ext:UBLExtension><ext:ExtensionContent/></ext:UBLExtension>` +
    `</ext:UBLExtensions>`
  );
}

export interface ColombiaLegalMonetaryTotals {
  lineExtensionAmount: number;
  taxExclusiveAmount: number;
  taxInclusiveAmount: number;
  allowanceTotalAmount: number;
  chargeTotalAmount: number;
  tipAmount: number;
  serviceChargeAmount: number;
  payableAmount: number;
}

/**
 * Compute DIAN UBL 2.1 `LegalMonetaryTotal` values obeying:
 * `PayableAmount = TaxInclusiveAmount - AllowanceTotalAmount + ChargeTotalAmount`.
 * `input.discountAmount` is strictly the header-level discount; line discounts are
 * already reflected inside `input.subtotal` and each line's `LineExtensionAmount`.
 */
export function computeColombiaLegalMonetaryTotals(
  input: Pick<
    FiscalAdapterIssueInput,
    | 'subtotal'
    | 'ivaAmount'
    | 'incAmount'
    | 'icaAmount'
    | 'discountAmount'
    | 'tipAmount'
    | 'serviceChargeAmount'
    | 'lines'
  >
): ColombiaLegalMonetaryTotals {
  const allowanceTotalAmount = Math.max(0, roundMoney(input.discountAmount));
  const tipAmount = Math.max(0, roundMoney(input.tipAmount ?? 0));
  const serviceChargeAmount = Math.max(0, roundMoney(input.serviceChargeAmount ?? 0));
  const chargeTotalAmount = roundMoney(tipAmount + serviceChargeAmount);
  const lineExtensionAmount = roundMoney(input.subtotal);
  const taxExclusiveAmount = lineExtensionAmount;
  const totalTax = roundMoney(input.ivaAmount + input.incAmount + input.icaAmount);
  const taxInclusiveAmount = roundMoney(lineExtensionAmount + totalTax);
  const payableAmount = roundMoney(taxInclusiveAmount - allowanceTotalAmount + chargeTotalAmount);

  return {
    lineExtensionAmount,
    taxExclusiveAmount,
    taxInclusiveAmount,
    allowanceTotalAmount,
    chargeTotalAmount,
    tipAmount,
    serviceChargeAmount,
    payableAmount,
  };
}

export type ColombiaMonetaryValidationResult =
  | { ok: true; monetary: ColombiaLegalMonetaryTotals }
  | { ok: false; message: string; details: Record<string, unknown> };

/**
 * Validate finiteness, non-negativity, line-extension parity, and
 * `PayableAmount === totalAmount` before numbering allocation or signing.
 */
export function validateColombiaMonetaryTotals(
  input: Pick<
    FiscalAdapterIssueInput,
    | 'subtotal'
    | 'ivaAmount'
    | 'incAmount'
    | 'icaAmount'
    | 'discountAmount'
    | 'tipAmount'
    | 'serviceChargeAmount'
    | 'totalAmount'
    | 'lines'
  >
): ColombiaMonetaryValidationResult {
  const checkedFields: Array<[string, number]> = [
    ['subtotal', input.subtotal],
    ['ivaAmount', input.ivaAmount],
    ['incAmount', input.incAmount],
    ['icaAmount', input.icaAmount],
    ['discountAmount', input.discountAmount],
    ['tipAmount', input.tipAmount ?? 0],
    ['serviceChargeAmount', input.serviceChargeAmount ?? 0],
    ['totalAmount', input.totalAmount],
  ];
  for (const [field, value] of checkedFields) {
    if (!Number.isFinite(value) || value < 0) {
      return {
        ok: false,
        message: `DIAN monetary field ${field} must be a finite non-negative number (received ${String(value)})`,
        details: { field, value },
      };
    }
  }
  const monetary = computeColombiaLegalMonetaryTotals(input);
  if (input.lines.length > 0) {
    const sumLineExtensions = roundMoney(
      input.lines.reduce((sum, line) => sum + roundMoney(line.lineTotal - line.taxAmount), 0)
    );
    if (sumLineExtensions !== monetary.lineExtensionAmount) {
      return {
        ok: false,
        message: `DIAN LineExtensionAmount (${monetary.lineExtensionAmount}) does not equal the sum of product lines (${sumLineExtensions})`,
        details: { ...monetary, sumLineExtensions },
      };
    }
  }
  const expectedTotal = roundMoney(input.totalAmount);
  if (monetary.payableAmount !== expectedTotal) {
    return {
      ok: false,
      message: `DIAN LegalMonetaryTotal PayableAmount (${monetary.payableAmount}) does not equal document totalAmount (${expectedTotal})`,
      details: { ...monetary, totalAmount: expectedTotal },
    };
  }
  return { ok: true, monetary };
}

/**
 * What must hold before an invoice or POS document takes a number. DIAN rejects
 * a charge above its own base (FAQ07/DEAQ07) and a base above the document
 * total (FAQ09/DEAQ09), so a tip larger than the sale satisfies neither. On
 * notes the second rule is only a notification.
 */
export function findColombiaTotalsDefect(
  input: Parameters<typeof validateColombiaMonetaryTotals>[0] &
    Pick<FiscalAdapterIssueInput, 'kind'>
): { reason: string; message: string; details: Record<string, unknown> } | null {
  const check = validateColombiaMonetaryTotals(input);
  if (!check.ok) {
    return { reason: 'monetary_total_mismatch', message: check.message, details: check.details };
  }
  const { tipAmount, serviceChargeAmount, taxInclusiveAmount } = check.monetary;
  const isNote = isNoteKind(input.kind);
  if (isNote || Math.max(tipAmount, serviceChargeAmount) <= taxInclusiveAmount) return null;
  return {
    reason: 'charge_exceeds_total',
    message: 'DIAN rejects a tip or service charge larger than the document total',
    details: { tipAmount, serviceChargeAmount, taxInclusiveAmount },
  };
}

function formatMultiplierFactor(chargeAmount: number, baseAmount: number): string {
  const factor = baseAmount > 0 ? Math.min(100, roundMoney((chargeAmount / baseAmount) * 100)) : 0;
  return amount(factor);
}

export interface ResolvedDianDiscrepancyResponse {
  referenceId: string;
  responseCode: string;
  description: string;
}

/** The return screens store these keys; a legal document needs readable Spanish. */
const RETURN_REASON_LABELS: Record<string, string> = {
  expired: 'Vencido o en mal estado',
  duplicate: 'Compra duplicada',
  wrong_item: 'Cambio de producto',
  charge_error: 'Error de cobro',
  other: '',
};

/**
 * Resolve and validate the DIAN `<cac:DiscrepancyResponse>` payload. Notes on a
 * FEV use the FE 1.9 tables (`NC` `1`..`6`, `ND` `1`..`4`); both notes on a DEE
 * use the DEE 1.0 table (`1`..`5`).
 * Returns `{ ok: true, value: null }` for non-note documents (FEV/DEE) and
 * `{ ok: false, reason }` when a note lacks a valid concept or reference number.
 */
export function resolveDianDiscrepancyResponse(
  input: Pick<
    FiscalAdapterIssueInput,
    | 'kind'
    | 'originalKind'
    | 'source'
    | 'originalDocumentNumber'
    | 'correctionConceptCode'
    | 'correctionDescription'
    | 'reasonCode'
  >
): { ok: true; value: ResolvedDianDiscrepancyResponse | null } | { ok: false; reason: string } {
  if (!isNoteKind(input.kind)) {
    return { ok: true, value: null };
  }

  const referenceId = stripIllegalXmlChars(input.originalDocumentNumber ?? '').trim();
  if (!referenceId) {
    return {
      ok: false,
      reason: 'DIAN note is missing the referenced document number for DiscrepancyResponse',
    };
  }

  // NADS uses the Annex DS v1.1 concept table; DEE notes share the DEE 1.0 table.
  const catalog: Record<string, string> =
    input.kind === 'NADS'
      ? DIAN_NADS_CORRECTION_CONCEPTS
      : input.originalKind !== 'FEV'
        ? DIAN_DEE_NC_CORRECTION_CONCEPTS
        : input.kind === 'NC'
          ? DIAN_FEV_NC_CORRECTION_CONCEPTS
          : DIAN_ND_CORRECTION_CONCEPTS;

  const explicitCode =
    input.correctionConceptCode !== undefined ? input.correctionConceptCode.trim() : undefined;
  const inferredCode =
    explicitCode !== undefined
      ? explicitCode
      : input.kind === 'NADS'
        ? input.source === 'void'
          ? '2'
          : input.source === 'purchase_return'
            ? '1'
            : undefined
        : input.kind === 'NC'
          ? input.source === 'void'
            ? '2'
            : input.source === 'return'
              ? '1'
              : undefined
          : undefined;

  if (!inferredCode || !Object.hasOwn(catalog, inferredCode)) {
    const allowed = Object.keys(catalog).join(', ');
    return {
      ok: false,
      reason: `DIAN ${input.kind} requires a valid correction concept code (${allowed}); received ${JSON.stringify(explicitCode ?? null)}`,
    };
  }

  const officialLabel = catalog[inferredCode]!;
  const reason = stripIllegalXmlChars(input.correctionDescription ?? input.reasonCode ?? '').trim();
  const rawDescription = Object.hasOwn(RETURN_REASON_LABELS, reason)
    ? RETURN_REASON_LABELS[reason]!
    : reason;
  // DIAN CBF04/DBF04 expect Description >= 20 chars aligned with the official concept.
  let composedDescription = rawDescription || officialLabel;
  if (rawDescription && Array.from(rawDescription).length < 20) {
    composedDescription = `${officialLabel}: ${rawDescription}`;
  }
  if (Array.from(composedDescription).length < 20) {
    composedDescription = `${composedDescription} sobre documento ${referenceId}`;
  }
  const description = truncateCodePoints(composedDescription, 500);

  return {
    ok: true,
    value: {
      referenceId,
      responseCode: inferredCode,
      description,
    },
  };
}

function buildDiscrepancyResponseXml(
  input: FiscalAdapterIssueInput,
  mode: 'draft' | 'dian'
): string {
  if (!isNoteKind(input.kind)) return '';
  if (!input.originalCufe || !input.originalDocumentNumber) {
    if (mode === 'dian') {
      throw new Error('DIAN note requires originalCufe and originalDocumentNumber');
    }
    return '';
  }
  const resolved = resolveDianDiscrepancyResponse(input);
  if (!resolved.ok) {
    if (mode === 'dian') {
      throw new Error(resolved.reason);
    }
    return '';
  }
  if (!resolved.value) return '';
  const { referenceId, responseCode, description } = resolved.value;
  return (
    `<cac:DiscrepancyResponse>` +
    `<cbc:ReferenceID>${escapeXml(referenceId)}</cbc:ReferenceID>` +
    `<cbc:ResponseCode>${escapeXml(responseCode)}</cbc:ResponseCode>` +
    `<cbc:Description>${escapeXml(description)}</cbc:Description>` +
    `</cac:DiscrepancyResponse>`
  );
}

/** The document a note corrects, in UBL order: number, code, issue date, document type. */
function buildBillingReferenceXml(input: FiscalAdapterIssueInput): string {
  if (!isNoteKind(input.kind)) return '';
  if (!input.originalCufe || !input.originalDocumentNumber) return '';
  const correctsInvoice = input.originalKind === 'FEV';
  const correctsSupportDoc = input.kind === 'NADS' || input.originalKind === 'DSE';
  const identifier = dianIdentifierName(
    correctsSupportDoc ? 'DSE' : input.originalKind,
    input.originalIsIssuerContingency ? '03' : null
  );
  return (
    `<cac:BillingReference><cac:InvoiceDocumentReference>` +
    `<cbc:ID>${escapeXml(input.originalDocumentNumber)}</cbc:ID>` +
    `<cbc:UUID schemeName="${identifier}-SHA384">${escapeXml(input.originalCufe)}</cbc:UUID>` +
    (input.originalIssueDate
      ? `<cbc:IssueDate>${escapeXml(input.originalIssueDate)}</cbc:IssueDate>`
      : '') +
    // Only the equivalent-document annex defines DocumentTypeCode=20 on the reference.
    (correctsInvoice || correctsSupportDoc
      ? ''
      : `<cbc:DocumentTypeCode>${DIAN_POS_DOCUMENT_CODE}</cbc:DocumentTypeCode>`) +
    `</cac:InvoiceDocumentReference></cac:BillingReference>`
  );
}

/**
 * Colombia UBL 2.1 XML serializer (FE 1.9 / DEE POS 1.0 / NC / ND / Contingencia 03, 04 y 08).
 * In 'draft' mode it preserves the unsigned local inspection CustomizationID;
 * in 'dian' mode it emits the official DIAN profile IDs ready for XAdES-EPES signing.
 */
export function buildColombiaUbl21DraftXml(
  input: FiscalAdapterIssueInput,
  documentCode: string,
  options: ColombiaUbl21BuildOptions = {}
): string {
  const mode = options.mode ?? 'draft';
  const contingencyTypeCode = options.contingency?.typeCode ?? null;
  const shape = documentShape(input, contingencyTypeCode);
  const supportDoc = isSupportDocumentKind(input.kind);
  const dsePeriodDate = options.dsePeriodDate ?? input.issueDate;
  // DIAN assigns no technical key to a contingency range, so type 03 hashes the PIN.
  const scheme = `${dianIdentifierName(input.kind, contingencyTypeCode)}-SHA384`;
  const uuid = `<cbc:UUID schemeID="${escapeXml(input.environment)}" schemeName="${scheme}">${escapeXml(documentCode)}</cbc:UUID>`;
  const currency = escapeXml(input.currencyCode);

  const monetary = computeColombiaLegalMonetaryTotals(input);

  const headerAllowanceCharges: string[] = [];
  if (monetary.allowanceTotalAmount > 0) {
    const discountBase = Math.max(monetary.taxInclusiveAmount, monetary.allowanceTotalAmount);
    headerAllowanceCharges.push(
      `<cac:AllowanceCharge><cbc:ID>${headerAllowanceCharges.length + 1}</cbc:ID><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>00</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Descuento comercial</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>${formatMultiplierFactor(monetary.allowanceTotalAmount, discountBase)}</cbc:MultiplierFactorNumeric><cbc:Amount currencyID="${currency}">${amount(monetary.allowanceTotalAmount)}</cbc:Amount><cbc:BaseAmount currencyID="${currency}">${amount(discountBase)}</cbc:BaseAmount></cac:AllowanceCharge>`
    );
  }
  if (monetary.tipAmount > 0) {
    // Clamp BaseAmount >= Amount so DIAN FAQ06/FAQ07 stay valid when a tip exceeds or applies to a zero-base ticket.
    const tipBase = Math.max(monetary.taxInclusiveAmount, monetary.tipAmount);
    headerAllowanceCharges.push(
      `<cac:AllowanceCharge><cbc:ID>${headerAllowanceCharges.length + 1}</cbc:ID><cbc:ChargeIndicator>true</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>03</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Propina voluntaria</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>${formatMultiplierFactor(monetary.tipAmount, tipBase)}</cbc:MultiplierFactorNumeric><cbc:Amount currencyID="${currency}">${amount(monetary.tipAmount)}</cbc:Amount><cbc:BaseAmount currencyID="${currency}">${amount(tipBase)}</cbc:BaseAmount></cac:AllowanceCharge>`
    );
  }
  if (monetary.serviceChargeAmount > 0) {
    const discountedBase = Math.max(
      0,
      roundMoney(monetary.taxInclusiveAmount - monetary.allowanceTotalAmount)
    );
    const serviceBase = Math.max(discountedBase, monetary.serviceChargeAmount);
    headerAllowanceCharges.push(
      `<cac:AllowanceCharge><cbc:ID>${headerAllowanceCharges.length + 1}</cbc:ID><cbc:ChargeIndicator>true</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>03</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Cargo por servicio</cbc:AllowanceChargeReason><cbc:MultiplierFactorNumeric>${formatMultiplierFactor(monetary.serviceChargeAmount, serviceBase)}</cbc:MultiplierFactorNumeric><cbc:Amount currencyID="${currency}">${amount(monetary.serviceChargeAmount)}</cbc:Amount><cbc:BaseAmount currencyID="${currency}">${amount(serviceBase)}</cbc:BaseAmount></cac:AllowanceCharge>`
    );
  }
  const headerAllowanceXml = headerAllowanceCharges.join('');
  const chargeTotalXml =
    monetary.chargeTotalAmount > 0
      ? `<cbc:ChargeTotalAmount currencyID="${currency}">${amount(monetary.chargeTotalAmount)}</cbc:ChargeTotalAmount>`
      : '';

  const contingencyNoteXml = options.contingency
    ? `<cbc:Note>${escapeXml(
        `CONTINGENCIA_TIPO_${options.contingency.typeCode}` +
          ` (${options.contingency.cause === 'dian_outage' ? 'DIAN' : 'EMISOR'})` +
          (options.contingency.reason ? ` · ${options.contingency.reason}` : '')
      )}</cbc:Note>`
    : '';

  // DIAN rejects types 03 and 08 without a reference to the document handed to the buyer.
  const additionalDocRefXml =
    contingencyTypeCode === '03' || contingencyTypeCode === '08'
      ? `<cac:AdditionalDocumentReference><cbc:ID>${escapeXml(input.resolution.documentNumber)}</cbc:ID><cbc:IssueDate>${escapeXml(input.issueDate)}</cbc:IssueDate><cbc:DocumentTypeCode>${contingencyTypeCode}</cbc:DocumentTypeCode></cac:AdditionalDocumentReference>`
      : '';

  const discrepancyResponseXml = buildDiscrepancyResponseXml(input, mode);

  const billingReferenceXml = buildBillingReferenceXml(input);

  const settings = readCoFiscalSettings(input.tenantSettings);
  const issuerAttrs = companyIdAttributes(DIAN_NIT_TYPE_CODE, input.issuerNit);
  const supplierPartyXml = supportDoc
    ? buildDseSupplierPartyXml(input)
    : buildSupplierPartyXml(input, settings, issuerAttrs, mode);
  const customerPartyXml = supportDoc
    ? buildDseCustomerPartyXml(input, settings, issuerAttrs, mode)
    : buildCustomerPartyXml(input);
  const paymentMeansXml = buildPaymentMeansXml(input);

  const lines = input.lines
    .map(line => {
      const lineExtension = roundMoney(line.lineTotal - line.taxAmount);
      const baseUnitPrice =
        line.quantity > 0 ? roundMoney((lineExtension + line.discountAmount) / line.quantity) : 0;
      const dseInvoicePeriod =
        input.kind === 'DSE'
          ? `<cac:InvoicePeriod><cbc:StartDate>${escapeXml(dsePeriodDate)}</cbc:StartDate><cbc:DescriptionCode>1</cbc:DescriptionCode><cbc:Description>Por operación</cbc:Description></cac:InvoicePeriod>`
          : '';
      const allowance =
        line.discountAmount > 0
          ? `<cac:AllowanceCharge><cbc:ID>1</cbc:ID><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:Amount currencyID="${currency}">${amount(line.discountAmount)}</cbc:Amount></cac:AllowanceCharge>`
          : '';
      const taxTotal = `<cac:TaxTotal><cbc:TaxAmount currencyID="${currency}">${amount(line.taxAmount)}</cbc:TaxAmount>${lineTaxSubtotals(input.currencyCode, line)}</cac:TaxTotal>`;
      // The UBL schema orders these two differently on invoice and note lines.
      const allowanceAndTax =
        shape.line === 'InvoiceLine' ? allowance + taxTotal : taxTotal + allowance;
      return `<cac:${shape.line}><cbc:ID>${line.lineNumber}</cbc:ID><cbc:${shape.quantity} unitCode="${escapeXml(line.unitMeasureCode)}">${escapeXml(line.quantity)}</cbc:${shape.quantity}><cbc:LineExtensionAmount currencyID="${currency}">${amount(lineExtension)}</cbc:LineExtensionAmount>${dseInvoicePeriod}${allowanceAndTax}<cac:Item><cbc:Description>${escapeXml(line.productName)}</cbc:Description>${line.productSku ? `<cac:SellersItemIdentification><cbc:ID>${escapeXml(line.productSku)}</cbc:ID></cac:SellersItemIdentification>` : ''}</cac:Item><cac:Price><cbc:PriceAmount currencyID="${currency}">${amount(baseUnitPrice)}</cbc:PriceAmount><cbc:BaseQuantity unitCode="${escapeXml(line.unitMeasureCode)}">1</cbc:BaseQuantity></cac:Price></cac:${shape.line}>`;
    })
    .join('');

  const customizationId = mode === 'dian' ? shape.customizationId : 'local-unsigned-draft';
  const profileId = mode === 'dian' ? shape.profileId : 'Puntovivo local inspection draft';
  const headerTaxTotals = buildHeaderTaxTotals(currency, input);
  const dianExtensions = buildDianExtensions(input, documentCode);

  return (
    `<?xml version="1.0" encoding="UTF-8"?>` +
    `<${shape.root}` +
    ` xmlns="${shape.namespace}"` +
    ` xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"` +
    ` xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2"` +
    ` xmlns:ds="http://www.w3.org/2000/09/xmldsig#"` +
    ` xmlns:ext="urn:oasis:names:specification:ubl:schema:xsd:CommonExtensionComponents-2"` +
    ` xmlns:sts="dian:gov:co:facturaelectronica:Structures-2-1"` +
    ` xmlns:xades="http://uri.etsi.org/01903/v1.3.2#"` +
    ` xmlns:xades141="http://uri.etsi.org/01903/v1.4.1#"` +
    ` xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">` +
    dianExtensions +
    `<cbc:UBLVersionID>${shape.ublVersionId}</cbc:UBLVersionID>` +
    `<cbc:CustomizationID>${escapeXml(customizationId)}</cbc:CustomizationID>` +
    `<cbc:ProfileID>${escapeXml(profileId)}</cbc:ProfileID>` +
    `<cbc:ProfileExecutionID>${escapeXml(input.environment)}</cbc:ProfileExecutionID>` +
    `<cbc:ID>${escapeXml(input.resolution.documentNumber)}</cbc:ID>` +
    uuid +
    `<cbc:IssueDate>${escapeXml(input.issueDate)}</cbc:IssueDate>` +
    `<cbc:IssueTime>${escapeXml(input.issueTime)}</cbc:IssueTime>` +
    (shape.typeElement
      ? `<cbc:${shape.typeElement}>${shape.typeCode}</cbc:${shape.typeElement}>`
      : '') +
    contingencyNoteXml +
    `<cbc:DocumentCurrencyCode>${currency}</cbc:DocumentCurrencyCode>` +
    `<cbc:LineCountNumeric>${input.lines.length}</cbc:LineCountNumeric>` +
    discrepancyResponseXml +
    billingReferenceXml +
    additionalDocRefXml +
    supplierPartyXml +
    customerPartyXml +
    (input.kind === 'ND'
      ? headerAllowanceXml + paymentMeansXml
      : paymentMeansXml + headerAllowanceXml) +
    headerTaxTotals +
    `<cac:${shape.monetaryTotal}><cbc:LineExtensionAmount currencyID="${currency}">${amount(monetary.lineExtensionAmount)}</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID="${currency}">${amount(monetary.taxExclusiveAmount)}</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID="${currency}">${amount(monetary.taxInclusiveAmount)}</cbc:TaxInclusiveAmount><cbc:AllowanceTotalAmount currencyID="${currency}">${amount(monetary.allowanceTotalAmount)}</cbc:AllowanceTotalAmount>${chargeTotalXml}<cbc:PayableAmount currencyID="${currency}">${amount(monetary.payableAmount)}</cbc:PayableAmount></cac:${shape.monetaryTotal}>` +
    lines +
    `</${shape.root}>`
  );
}
