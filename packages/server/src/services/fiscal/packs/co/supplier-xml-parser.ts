/** Hardened read-only parser for Colombia UBL 2.1 supplier XML (2 MiB / 500 lines, XXE blocked). */
import { XMLParser } from 'fast-xml-parser';
import { throwServerError } from '../../../../lib/errorCodes.js';
import { roundMoney } from '../../../../lib/money.js';

export const SUPPLIER_XML_MAX_BYTES = 2 * 1024 * 1024;
export const SUPPLIER_XML_MAX_LINES = 500;

const FORBIDDEN_DTD_PATTERN = /<!\s*(?:DOCTYPE|ENTITY)\b/i;
const CUFE_PATTERN = /^[0-9a-f]{96}$/i;
const XML_ENTITY_PATTERN = /&(amp|lt|gt|quot|apos|#(\d+)|#x([0-9a-fA-F]+));/g;
const NAMED_XML_ENTITIES: Record<string, string> = {
  amp: '&',
  lt: '<',
  gt: '>',
  quot: '"',
  apos: "'",
};

function isValidXmlCodePoint(cp: number): boolean {
  return (
    cp === 0x9 ||
    cp === 0xa ||
    cp === 0xd ||
    (cp >= 0x20 && cp <= 0xd7ff) ||
    (cp >= 0xe000 && cp <= 0xfffd) ||
    (cp >= 0x10000 && cp <= 0x10ffff)
  );
}

/** Single-pass decoder for standard XML 1.0 built-in entities and numeric character refs. */
function decodeStandardXmlEntities(value: string): string {
  if (!value.includes('&')) return value;
  return value.replace(XML_ENTITY_PATTERN, (match, name: string, dec?: string, hex?: string) => {
    if (dec !== undefined) {
      const codePoint = Number.parseInt(dec, 10);
      return isValidXmlCodePoint(codePoint) ? String.fromCodePoint(codePoint) : match;
    }
    if (hex !== undefined) {
      const codePoint = Number.parseInt(hex, 16);
      return isValidXmlCodePoint(codePoint) ? String.fromCodePoint(codePoint) : match;
    }
    return NAMED_XML_ENTITIES[name] ?? match;
  });
}

const REPEATABLE_TAGS = new Set([
  'InvoiceLine',
  'TaxTotal',
  'TaxSubtotal',
  'Attachment',
  'ExternalReference',
  'PartyTaxScheme',
  'PartyIdentification',
]);

export interface ParsedSupplierXmlLine {
  lineNumber: number;
  description: string;
  sku: string | null;
  quantity: number;
  unitCode: string | null;
  lineExtensionAmount: number;
  taxAmount: number;
  taxRate: number;
  /** Net (tax-exclusive) unit cost for Puntovivo purchase items. */
  netUnitPrice: number;
}

export interface ParsedSupplierXmlInvoice {
  cufe: string;
  invoiceNumber: string;
  issueDate: string | null;
  currency: string;
  currencyMismatch: boolean;
  supplier: {
    name: string;
    taxId: string;
    taxIdTypeCode: string | null;
    dv: string | null;
    email: string | null;
  };
  acquirer: {
    name: string | null;
    nit: string | null;
  };
  subtotal: number;
  taxAmount: number;
  total: number;
  lines: ParsedSupplierXmlLine[];
}

function invalidXml(message: string, details?: Record<string, unknown>): never {
  throwServerError({
    trpcCode: 'BAD_REQUEST',
    errorCode: 'PURCHASE_XML_INVALID',
    message,
    ...(details ? { details } : {}),
  });
}

function assertSafeXmlPayload(rawXml: string, stage: 'outer' | 'embedded'): void {
  if (typeof rawXml !== 'string' || !rawXml.trim()) {
    invalidXml('Supplier XML payload is empty', { stage });
  }
  const bytes = Buffer.byteLength(rawXml, 'utf8');
  if (bytes > SUPPLIER_XML_MAX_BYTES) {
    invalidXml('Supplier XML exceeds the 2 MiB size limit', { stage, bytes });
  }
  if (FORBIDDEN_DTD_PATTERN.test(rawXml)) {
    invalidXml('Supplier XML contains forbidden DTD or entity declarations', { stage });
  }
}

function createParser(): XMLParser {
  return new XMLParser({
    ignoreAttributes: false,
    attributeNamePrefix: '@_',
    removeNSPrefix: true,
    processEntities: false,
    parseTagValue: false,
    trimValues: true,
    isArray: tagName => REPEATABLE_TAGS.has(tagName),
  });
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function asArray<T>(value: unknown): T[] {
  if (Array.isArray(value)) return value as T[];
  return value === undefined || value === null ? [] : [value as T];
}

function readRawText(value: unknown): string {
  if (typeof value === 'string') return value.trim();
  if (typeof value === 'number') return String(value);
  const rec = asRecord(value);
  if (rec && rec['#text'] !== undefined) return String(rec['#text']).trim();
  return '';
}

function readText(value: unknown): string {
  return decodeStandardXmlEntities(readRawText(value));
}

function readAttr(value: unknown, attr: string): string | null {
  const rec = asRecord(value);
  const raw = rec?.[`@_${attr}`];
  return typeof raw === 'string' && raw.trim() ? decodeStandardXmlEntities(raw.trim()) : null;
}

function readNumber(value: unknown): number {
  const text = readRawText(value);
  if (!text) return 0;
  const parsed = Number(text);
  return Number.isFinite(parsed) ? parsed : 0;
}

function assertNonNegativeAmount(amount: number, field: string, details?: Record<string, unknown>) {
  if (amount < 0) {
    invalidXml(`Supplier Invoice XML contains a negative monetary amount in ${field}`, {
      field,
      amount,
      ...details,
    });
  }
  return amount === 0 ? 0 : amount;
}

function extractEmbeddedInvoiceXml(attachedDoc: Record<string, unknown>): string {
  const attachments = asArray<Record<string, unknown>>(attachedDoc.Attachment);
  for (const attachment of attachments) {
    const extRefs = asArray<Record<string, unknown>>(attachment?.ExternalReference);
    for (const ref of extRefs) {
      const rawDescription = readRawText(ref?.Description);
      if (!rawDescription) continue;
      if (/<(?:\w+:)?Invoice\b/i.test(rawDescription)) {
        return rawDescription;
      }
      const decodedDescription = decodeStandardXmlEntities(rawDescription);
      if (/<(?:\w+:)?Invoice\b/i.test(decodedDescription)) {
        return decodedDescription;
      }
    }
  }
  invalidXml('AttachedDocument does not contain an embedded UBL Invoice');
}

function extractPartyInfo(partyWrapper: unknown) {
  const wrapper = asRecord(partyWrapper);
  const party = asRecord(wrapper?.Party);
  const taxSchemes = asArray<Record<string, unknown>>(party?.PartyTaxScheme);
  const primaryScheme = taxSchemes[0];
  const legalEntity = asRecord(party?.PartyLegalEntity);
  const partyName = asRecord(party?.PartyName);
  const contact = asRecord(party?.Contact);

  const companyIdNode = primaryScheme?.CompanyID ?? legalEntity?.CompanyID;
  const name =
    readText(primaryScheme?.RegistrationName) ||
    readText(partyName?.Name) ||
    readText(legalEntity?.RegistrationName);

  return {
    name,
    taxId: readText(companyIdNode),
    taxIdTypeCode: readAttr(companyIdNode, 'schemeName'),
    dv: readAttr(companyIdNode, 'schemeID'),
    email: readText(contact?.ElectronicMail) || null,
  };
}

export function parseColombiaSupplierXml(rawXml: string): ParsedSupplierXmlInvoice {
  assertSafeXmlPayload(rawXml, 'outer');
  const parser = createParser();

  let parsedRoot: Record<string, unknown>;
  try {
    const out = parser.parse(rawXml);
    const rec = asRecord(out);
    if (!rec) invalidXml('Supplier XML could not be parsed');
    parsedRoot = rec;
  } catch (error) {
    if (error && typeof error === 'object' && 'code' in error) throw error;
    invalidXml('Supplier XML is malformed');
  }

  let invoiceNode = asRecord(parsedRoot.Invoice);
  if (!invoiceNode && asRecord(parsedRoot.AttachedDocument)) {
    const embeddedXml = extractEmbeddedInvoiceXml(asRecord(parsedRoot.AttachedDocument)!);
    assertSafeXmlPayload(embeddedXml, 'embedded');
    try {
      const innerParsed = asRecord(parser.parse(embeddedXml));
      invoiceNode = asRecord(innerParsed?.Invoice);
    } catch (error) {
      if (error && typeof error === 'object' && 'code' in error) throw error;
      invalidXml('Embedded UBL Invoice inside AttachedDocument is malformed');
    }
  }

  if (!invoiceNode) {
    invalidXml('XML root must be a UBL 2.1 Invoice or AttachedDocument containing an Invoice');
  }

  const rawCufe = readText(invoiceNode.UUID);
  if (!CUFE_PATTERN.test(rawCufe)) {
    invalidXml('Supplier Invoice XML is missing a valid 96-hex CUFE');
  }
  const cufe = rawCufe.toLowerCase();

  const invoiceNumber = readText(invoiceNode.ID);
  if (!invoiceNumber) {
    invalidXml('Supplier Invoice XML is missing document ID');
  }

  const issueDate = readText(invoiceNode.IssueDate) || null;
  const currency = (readText(invoiceNode.DocumentCurrencyCode) || 'COP').toUpperCase();

  const supplier = extractPartyInfo(invoiceNode.AccountingSupplierParty);
  if (!supplier.taxId || !supplier.name) {
    invalidXml('Supplier Invoice XML is missing AccountingSupplierParty identity');
  }

  const acquirerRaw = extractPartyInfo(invoiceNode.AccountingCustomerParty);
  const acquirerNit = acquirerRaw.taxId ? acquirerRaw.taxId.replace(/\D/g, '') || null : null;

  const monetary = asRecord(invoiceNode.LegalMonetaryTotal);
  const subtotal = assertNonNegativeAmount(
    roundMoney(readNumber(monetary?.LineExtensionAmount ?? monetary?.TaxExclusiveAmount)),
    'LegalMonetaryTotal.LineExtensionAmount'
  );
  const headerTaxTotals = asArray<Record<string, unknown>>(invoiceNode.TaxTotal);
  const taxAmount = assertNonNegativeAmount(
    roundMoney(
      headerTaxTotals.reduce(
        (sum, block) =>
          sum + assertNonNegativeAmount(readNumber(block?.TaxAmount), 'TaxTotal.TaxAmount'),
        0
      )
    ),
    'TaxTotal.TaxAmount'
  );
  const total = assertNonNegativeAmount(
    roundMoney(readNumber(monetary?.PayableAmount)),
    'LegalMonetaryTotal.PayableAmount'
  );

  const rawLines = asArray<Record<string, unknown>>(invoiceNode.InvoiceLine);
  if (rawLines.length === 0) {
    invalidXml('Supplier Invoice XML has no InvoiceLine entries');
  }
  if (rawLines.length > SUPPLIER_XML_MAX_LINES) {
    invalidXml(`Supplier Invoice XML exceeds the ${SUPPLIER_XML_MAX_LINES}-line limit`, {
      lineCount: rawLines.length,
    });
  }

  const lines: ParsedSupplierXmlLine[] = rawLines.map((line, idx) => {
    const qtyNode = line.InvoicedQuantity;
    const quantity = readNumber(qtyNode);
    if (!(quantity > 0)) {
      invalidXml(`InvoiceLine ${idx + 1} has a non-positive quantity`, { lineNumber: idx + 1 });
    }
    const lineExtensionAmount = assertNonNegativeAmount(
      roundMoney(readNumber(line.LineExtensionAmount)),
      'InvoiceLine.LineExtensionAmount',
      { lineNumber: idx + 1 }
    );
    const lineTaxes = asArray<Record<string, unknown>>(line.TaxTotal);
    const lineTaxAmount = assertNonNegativeAmount(
      roundMoney(
        lineTaxes.reduce(
          (sum, block) =>
            sum +
            assertNonNegativeAmount(
              readNumber(block?.TaxAmount),
              'InvoiceLine.TaxTotal.TaxAmount',
              {
                lineNumber: idx + 1,
              }
            ),
          0
        )
      ),
      'InvoiceLine.TaxTotal.TaxAmount',
      { lineNumber: idx + 1 }
    );
    let taxRate = 0;
    for (const taxBlock of lineTaxes) {
      const subtotals = asArray<Record<string, unknown>>(taxBlock?.TaxSubtotal);
      const firstCat = asRecord(subtotals[0]?.TaxCategory);
      const pct = assertNonNegativeAmount(
        readNumber(firstCat?.Percent),
        'InvoiceLine.TaxCategory.Percent',
        { lineNumber: idx + 1 }
      );
      if (pct > 0) {
        taxRate = roundMoney(pct);
        break;
      }
    }
    const item = asRecord(line.Item);
    const sellersId = asRecord(item?.SellersItemIdentification);
    const standardId = asRecord(item?.StandardItemIdentification);
    const description = readText(item?.Description) || `Línea ${idx + 1}`;
    const sku = readText(sellersId?.ID) || readText(standardId?.ID) || null;
    const lineNumber = Math.max(1, Math.trunc(readNumber(line.ID)) || idx + 1);
    const netUnitPrice = roundMoney(lineExtensionAmount / quantity);

    return {
      lineNumber,
      description,
      sku,
      quantity,
      unitCode: readAttr(qtyNode, 'unitCode'),
      lineExtensionAmount,
      taxAmount: lineTaxAmount,
      taxRate,
      netUnitPrice,
    };
  });

  return {
    cufe,
    invoiceNumber,
    issueDate,
    currency,
    currencyMismatch: currency !== 'COP',
    supplier,
    acquirer: {
      name: acquirerRaw.name || null,
      nit: acquirerNit,
    },
    subtotal,
    taxAmount,
    total,
    lines,
  };
}
