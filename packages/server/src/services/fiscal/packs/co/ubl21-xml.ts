import { createHash } from 'node:crypto';
import { roundMoney } from '../../../../lib/money.js';
import {
  DIAN_DEE_NC_CORRECTION_CONCEPTS,
  DIAN_FEV_NC_CORRECTION_CONCEPTS,
  DIAN_ND_CORRECTION_CONCEPTS,
  type FiscalAdapterIssueInput,
  type FiscalAdapterLine,
} from '../../adapter.js';
import { computeNitVerificationDigit } from './nit.js';
import { readCoFiscalSettings } from './settings.js';

const DIAN_SCHEME_AGENCY_ID = '195';
const DIAN_SCHEME_AGENCY_NAME = 'CO, DIAN (Dirección de Impuestos y Aduanas Nacionales)';
const DIAN_NIT_TYPE_CODE = '31';
const DIAN_AUTH_PROVIDER_NIT = '800197268';

export interface ColombiaUbl21BuildOptions {
  /** 'draft' preserves local inspection identifiers; 'dian' emits DIAN 1.9 / DEE POS 1.0 profile IDs. */
  mode?: 'draft' | 'dian';
  /** Optional DIAN contingency type 08 metadata (48-hour recovery window). */
  contingency?: {
    typeCode?: '08';
    reason?: string;
    startedAtIso?: string;
    deadlineAtIso?: string;
  };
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
  kind: FiscalAdapterIssueInput['kind'],
  originalKind: FiscalAdapterIssueInput['originalKind'],
  isContingency: boolean
) {
  const correctsInvoice = originalKind === 'FEV';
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
      customizationId: correctsInvoice ? '30' : '20',
      profileId: correctsInvoice
        ? 'DIAN 2.1: Nota Débito de Factura Electrónica de Venta'
        : 'DIAN 2.1: Nota de ajuste débito al documento equivalente',
    } as const;
  }
  const typeCode = kind === 'FEV' ? (isContingency ? '03' : '01') : '20';
  return {
    root: 'Invoice',
    namespace: 'urn:oasis:names:specification:ubl:schema:xsd:Invoice-2',
    line: 'InvoiceLine',
    quantity: 'InvoicedQuantity',
    typeElement: 'InvoiceTypeCode' as const,
    typeCode,
    monetaryTotal: 'LegalMonetaryTotal' as const,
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
    input.kind === 'FEV' || input.kind === 'DEE'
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
    `<ext:UBLExtension><ext:ExtensionContent/></ext:UBLExtension>` +
    `</ext:UBLExtensions>`
  );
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
  if (input.kind !== 'NC' && input.kind !== 'ND') {
    return { ok: true, value: null };
  }

  const referenceId = stripIllegalXmlChars(input.originalDocumentNumber ?? '').trim();
  if (!referenceId) {
    return {
      ok: false,
      reason: 'DIAN note is missing the referenced document number for DiscrepancyResponse',
    };
  }

  // Both adjustment notes of an equivalent document share one concept table.
  const catalog: Record<string, string> =
    input.originalKind !== 'FEV'
      ? DIAN_DEE_NC_CORRECTION_CONCEPTS
      : input.kind === 'NC'
        ? DIAN_FEV_NC_CORRECTION_CONCEPTS
        : DIAN_ND_CORRECTION_CONCEPTS;

  const explicitCode =
    input.correctionConceptCode !== undefined ? input.correctionConceptCode.trim() : undefined;
  const inferredCode =
    explicitCode !== undefined
      ? explicitCode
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
  if (input.kind !== 'NC' && input.kind !== 'ND') return '';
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

/**
 * Colombia UBL 2.1 XML serializer (FE 1.9 / DEE POS 1.0 / NC / ND / Contingencia 08).
 * In 'draft' mode it preserves the unsigned local inspection CustomizationID;
 * in 'dian' mode it emits the official DIAN profile IDs ready for XAdES-EPES signing.
 */
export function buildColombiaUbl21DraftXml(
  input: FiscalAdapterIssueInput,
  documentCode: string,
  options: ColombiaUbl21BuildOptions = {}
): string {
  const mode = options.mode ?? 'draft';
  const isContingency = Boolean(options.contingency);
  const shape = documentShape(input.kind, input.originalKind, isContingency);
  const scheme = input.kind === 'FEV' ? 'CUFE-SHA384' : 'CUDE-SHA384';
  const uuid = `<cbc:UUID schemeID="${escapeXml(input.environment)}" schemeName="${scheme}">${escapeXml(documentCode)}</cbc:UUID>`;
  const currency = escapeXml(input.currencyCode);

  const lineDiscountSum = roundMoney(
    input.lines.reduce((sum, line) => sum + Math.max(0, line.discountAmount), 0)
  );
  // Only discounts above per-line discounts belong to header AllowanceTotalAmount,
  // preserving PayableAmount = TaxInclusiveAmount - AllowanceTotalAmount + ChargeTotalAmount.
  const headerAllowance = Math.max(0, roundMoney(input.discountAmount - lineDiscountSum));
  const taxInclusiveAmount = roundMoney(input.totalAmount + headerAllowance);
  const payableAmount = roundMoney(taxInclusiveAmount - headerAllowance);

  const headerAllowanceXml =
    headerAllowance > 0
      ? `<cac:AllowanceCharge><cbc:ID>1</cbc:ID><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:AllowanceChargeReasonCode>00</cbc:AllowanceChargeReasonCode><cbc:AllowanceChargeReason>Descuento comercial</cbc:AllowanceChargeReason><cbc:Amount currencyID="${currency}">${amount(headerAllowance)}</cbc:Amount><cbc:BaseAmount currencyID="${currency}">${amount(taxInclusiveAmount)}</cbc:BaseAmount></cac:AllowanceCharge>`
      : '';

  const contingencyNoteXml = options.contingency
    ? `<cbc:Note>${escapeXml(
        `CONTINGENCIA_TIPO_${options.contingency.typeCode ?? '08'}` +
          (options.contingency.reason ? ` · ${options.contingency.reason}` : '') +
          (options.contingency.deadlineAtIso
            ? ` · Plazo 48h: ${options.contingency.deadlineAtIso}`
            : '')
      )}</cbc:Note>`
    : '';

  const discrepancyResponseXml = buildDiscrepancyResponseXml(input, mode);

  const billingReferenceXml =
    (input.kind === 'NC' || input.kind === 'ND') &&
    input.originalCufe &&
    input.originalDocumentNumber
      ? `<cac:BillingReference><cac:InvoiceDocumentReference><cbc:ID>${escapeXml(input.originalDocumentNumber)}</cbc:ID><cbc:UUID schemeName="${input.originalKind === 'FEV' ? 'CUFE-SHA384' : 'CUDE-SHA384'}">${escapeXml(input.originalCufe)}</cbc:UUID></cac:InvoiceDocumentReference></cac:BillingReference>`
      : '';

  const issuerAttrs = companyIdAttributes(DIAN_NIT_TYPE_CODE, input.issuerNit);
  const buyerAttrs = companyIdAttributes(input.buyer.taxIdTypeCode, input.buyer.taxId);

  const lines = input.lines
    .map(line => {
      const lineExtension = roundMoney(line.lineTotal - line.taxAmount);
      const baseUnitPrice =
        line.quantity > 0 ? roundMoney((lineExtension + line.discountAmount) / line.quantity) : 0;
      const allowance =
        line.discountAmount > 0
          ? `<cac:AllowanceCharge><cbc:ID>1</cbc:ID><cbc:ChargeIndicator>false</cbc:ChargeIndicator><cbc:Amount currencyID="${currency}">${amount(line.discountAmount)}</cbc:Amount></cac:AllowanceCharge>`
          : '';
      const taxTotal = `<cac:TaxTotal><cbc:TaxAmount currencyID="${currency}">${amount(line.taxAmount)}</cbc:TaxAmount>${lineTaxSubtotals(input.currencyCode, line)}</cac:TaxTotal>`;
      // The UBL schema orders these two differently on invoice and note lines.
      const allowanceAndTax =
        shape.line === 'InvoiceLine' ? allowance + taxTotal : taxTotal + allowance;
      return `<cac:${shape.line}><cbc:ID>${line.lineNumber}</cbc:ID><cbc:${shape.quantity} unitCode="${escapeXml(line.unitMeasureCode)}">${escapeXml(line.quantity)}</cbc:${shape.quantity}><cbc:LineExtensionAmount currencyID="${currency}">${amount(lineExtension)}</cbc:LineExtensionAmount>${allowanceAndTax}<cac:Item><cbc:Description>${escapeXml(line.productName)}</cbc:Description>${line.productSku ? `<cac:SellersItemIdentification><cbc:ID>${escapeXml(line.productSku)}</cbc:ID></cac:SellersItemIdentification>` : ''}</cac:Item><cac:Price><cbc:PriceAmount currencyID="${currency}">${amount(baseUnitPrice)}</cbc:PriceAmount><cbc:BaseQuantity unitCode="${escapeXml(line.unitMeasureCode)}">1</cbc:BaseQuantity></cac:Price></cac:${shape.line}>`;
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
    `<cbc:UBLVersionID>2.1</cbc:UBLVersionID>` +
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
    `<cac:AccountingSupplierParty><cac:Party><cac:PartyName><cbc:Name>${escapeXml(input.issuerName ?? input.issuerNit)}</cbc:Name></cac:PartyName><cac:PartyTaxScheme><cbc:RegistrationName>${escapeXml(input.issuerName ?? input.issuerNit)}</cbc:RegistrationName><cbc:CompanyID ${issuerAttrs}>${escapeXml(input.issuerNit)}</cbc:CompanyID>${taxScheme('01')}</cac:PartyTaxScheme></cac:Party></cac:AccountingSupplierParty>` +
    `<cac:AccountingCustomerParty><cac:Party><cac:PartyName><cbc:Name>${escapeXml(input.buyer.name)}</cbc:Name></cac:PartyName><cac:PartyTaxScheme><cbc:RegistrationName>${escapeXml(input.buyer.name)}</cbc:RegistrationName><cbc:CompanyID ${buyerAttrs}>${escapeXml(input.buyer.taxId)}</cbc:CompanyID>${taxScheme('01')}</cac:PartyTaxScheme></cac:Party></cac:AccountingCustomerParty>` +
    headerAllowanceXml +
    headerTaxTotals +
    `<cac:${shape.monetaryTotal}><cbc:LineExtensionAmount currencyID="${currency}">${amount(input.subtotal)}</cbc:LineExtensionAmount><cbc:TaxExclusiveAmount currencyID="${currency}">${amount(input.subtotal)}</cbc:TaxExclusiveAmount><cbc:TaxInclusiveAmount currencyID="${currency}">${amount(taxInclusiveAmount)}</cbc:TaxInclusiveAmount><cbc:AllowanceTotalAmount currencyID="${currency}">${amount(headerAllowance)}</cbc:AllowanceTotalAmount><cbc:PayableAmount currencyID="${currency}">${amount(payableAmount)}</cbc:PayableAmount></cac:${shape.monetaryTotal}>` +
    lines +
    `</${shape.root}>`
  );
}
