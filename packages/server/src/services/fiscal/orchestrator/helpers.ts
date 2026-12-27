/**
 * Fiscal orchestrator — pure helpers ( split).
 *
 * Timestamp split, DIAN id-type code mapping, the plain-record guard, the
 * per-country fiscal-enabled check, and the tenant DIAN-enabled flag read.
 *
 * @module services/fiscal/orchestrator/helpers
 */
import { and, eq, inArray } from 'drizzle-orm';
import type { DatabaseInstance } from '../../../db/index.js';
import {
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalOutbox,
  saleReturns,
  sales,
  tenants,
  type FiscalDocumentKind,
} from '../../../db/schema.js';
import type { FiscalAdapterIssueInput, FiscalBuyerProfile } from '../adapter.js';
import { colombianDay, validityBoundaryMs } from '../numbering/day-boundary.js';
import { contingencyType, signedAttemptFirst } from '../ordinary-number.js';
import { declaredDueDate } from '../packs/co/ubl21-xml.js';

/**
 * Wall-clock `YYYY-MM-DD` + `HH:mm:ss±HH:MM` pair for the emission
 * timestamp in the tenant's timezone (DIAN expects Colombian legal time,
 * e.g. `10:53:10-05:00`). An unknown timezone falls back to UTC (`Z`).
 */
export function splitIssueTimestamp(
  now: Date,
  timeZone = 'UTC'
): { issueDate: string; issueTime: string } {
  const instant = Math.floor(now.getTime() / 1000) * 1000;
  let parts: Intl.DateTimeFormatPart[];
  try {
    parts = new Intl.DateTimeFormat('en-CA', {
      timeZone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hourCycle: 'h23',
    }).formatToParts(new Date(instant));
  } catch {
    const iso = new Date(instant).toISOString();
    return { issueDate: iso.slice(0, 10), issueTime: iso.slice(11, 19) + 'Z' };
  }
  const part = (type: Intl.DateTimeFormatPartTypes) =>
    parts.find(entry => entry.type === type)?.value ?? '00';
  const date = `${part('year')}-${part('month')}-${part('day')}`;
  const time = `${part('hour')}:${part('minute')}:${part('second')}`;
  const wallMs = Date.parse(`${date}T${time}Z`);
  const offsetMinutes = Math.round((wallMs - instant) / 60_000);
  if (offsetMinutes === 0) return { issueDate: date, issueTime: `${time}Z` };
  const sign = offsetMinutes < 0 ? '-' : '+';
  const abs = Math.abs(offsetMinutes);
  const offset = `${sign}${String(Math.floor(abs / 60)).padStart(2, '0')}:${String(abs % 60).padStart(2, '0')}`;
  return { issueDate: date, issueTime: `${time}${offset}` };
}

/**
 * Maps an identification-type abbreviation to the DIAN 2-digit code.
 * Used when the tenant's own catalog does not carry a DIAN code
 * mapping (estado actual limitation —  wires the mapping explicitly).
 */
export function abbrToDianCode(abbr: string | null | undefined): string {
  switch ((abbr ?? '').toUpperCase()) {
    case 'CC':
      return '13';
    case 'NIT':
      return '31';
    case 'TI':
      return '12';
    case 'CE':
      return '22';
    case 'PA':
      return '41';
    case 'RC':
      return '11';
    case 'NUIP':
      return '91';
    case 'TE':
      return '21';
    case 'TDE':
      return '42';
    case 'PEP':
      return '47';
    default:
      return '13';
  }
}

export function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * Country-aware fiscal toggles live under `settings.fiscal.<country>.enabled`.
 * When the namespace is absent we preserve the legacy `fiscal_dian_enabled`
 * behavior so Colombia and older tenants keep working.
 */
export function isCountryFiscalEnabled(
  settings: Record<string, unknown>,
  countryCode: string
): boolean {
  const fiscal = settings.fiscal;
  if (!isPlainRecord(fiscal)) return true;

  const countrySettings = fiscal[countryCode.toLowerCase()];
  if (!isPlainRecord(countrySettings)) return true;

  return countrySettings.enabled !== false;
}

/** Current `tenants.settings` blob, `{}` when the tenant row is missing. */
export async function readLiveTenantSettings(
  tx: DatabaseInstance,
  tenantId: string
): Promise<Record<string, unknown>> {
  const row = await tx
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  return (row?.settings ?? {}) as Record<string, unknown>;
}

/** The DIAN master switch in a settings blob; `true`, `"true"`, or `1` count as on. */
export function isDianFlagOn(settings: Record<string, unknown>): boolean {
  const flag = settings.fiscal_dian_enabled ?? settings.fiscalDianEnabled;
  return flag === true || flag === 'true' || flag === 1;
}

/**
 * Check whether the tenant has opted into DIAN emission. Stored in the
 * JSON settings blob to avoid a migration until the feature is widely
 * adopted.
 */
export async function isDianEnabled(tx: DatabaseInstance, tenantId: string): Promise<boolean> {
  const row = await tx
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  if (!row) return false;
  return isDianFlagOn((row.settings ?? {}) as Record<string, unknown>);
}

/**
 * Whether a numbering resolution may issue its next consecutive right now.
 *
 * Two conditions, and they were previously checked on ONE of the two paths
 * that advance a resolution. `prepareSaleFiscalIntent` blocked on both;
 * `enqueueFiscalDocument` checked neither, so the same product validated a
 * consecutive on one path and issued an out-of-range or expired one on the
 * other. Same policy, one implementation, both callers.
 *
 * The reasons are returned rather than thrown because the two callers need
 * different shapes: the intent path records a durable blocked intent, and the
 * enqueue path refuses inline.
 */
export type ResolutionUsability =
  | { ok: true }
  | {
      ok: false;
      reason: 'numbering_resolution_not_effective' | 'numbering_resolution_exhausted';
      details: Record<string, unknown>;
    };

export function checkResolutionUsable(
  resolution: {
    id: string;
    validFrom: string;
    validUntil: string;
    currentNumber: number;
    fromNumber: number;
    toNumber: number;
  },
  requestedAt: string
): ResolutionUsability {
  const requested = Date.parse(requestedAt);
  const from = validityBoundaryMs(resolution.validFrom, 'start');
  const until = validityBoundaryMs(resolution.validUntil, 'end');
  const effective =
    Number.isFinite(requested) &&
    Number.isFinite(from) &&
    Number.isFinite(until) &&
    requested >= from &&
    requested <= until;
  if (!effective) {
    return {
      ok: false,
      reason: 'numbering_resolution_not_effective',
      details: {
        resolutionId: resolution.id,
        requestedAt,
        validFrom: resolution.validFrom,
        validUntil: resolution.validUntil,
      },
    };
  }
  // `currentNumber` is the LAST issued number, so the next one is
  // `currentNumber + 1`: it must not fall below the range start, and the last
  // issuable value is `toNumber` itself.
  if (
    resolution.currentNumber < resolution.fromNumber - 1 ||
    resolution.currentNumber >= resolution.toNumber
  ) {
    return {
      ok: false,
      reason: 'numbering_resolution_exhausted',
      details: {
        resolutionId: resolution.id,
        currentNumber: resolution.currentNumber,
        fromNumber: resolution.fromNumber,
        toNumber: resolution.toNumber,
      },
    };
  }
  return { ok: true };
}

/**
 * Fill the header charges of a payload frozen before they existed. Old sales
 * and voids omitted them; old returns already carry them as lines, so those
 * payloads are complete and must not count the charge twice.
 */
export function hydrateLegacyHeaderCharges<
  T extends Pick<
    FiscalAdapterIssueInput,
    'source' | 'sourceId' | 'tipAmount' | 'serviceChargeAmount' | 'lines'
  >,
>(db: DatabaseInstance, tenantId: string, adapterInput: T): T {
  if (adapterInput.tipAmount !== undefined || adapterInput.serviceChargeAmount !== undefined) {
    return adapterInput;
  }
  if (adapterInput.source === 'purchase' || adapterInput.source === 'purchase_return') {
    return { ...adapterInput, tipAmount: 0, serviceChargeAmount: 0 };
  }
  const chargesAreLines =
    adapterInput.source === 'return' &&
    adapterInput.lines.some(line =>
      line.taxComponents?.some(component => component.componentKey.startsWith('return-adjustment:'))
    );
  if (chargesAreLines) return { ...adapterInput, tipAmount: 0, serviceChargeAmount: 0 };

  const source = adapterInput.source === 'return' ? saleReturns : sales;
  const charges = db
    .select({ tipAmount: source.tipAmount, serviceChargeAmount: source.serviceChargeAmount })
    .from(source)
    .where(and(eq(source.id, adapterInput.sourceId), eq(source.tenantId, tenantId)))
    .get();
  return {
    ...adapterInput,
    tipAmount: charges?.tipAmount ?? 0,
    serviceChargeAmount: charges?.serviceChargeAmount ?? 0,
  };
}

const SALE_ORIGIN_DOCUMENT_KINDS: FiscalDocumentKind[] = ['DEE', 'FEV'];

export interface OriginalSaleFiscalDocument {
  cufe: string;
  kind: FiscalDocumentKind;
  documentNumber: string;
  customerId: string | null;
  buyerTaxId: string;
  buyerTaxIdTypeCode: string;
  buyerName: string;
  buyerEmail: string | null;
  buyerAddress: string | null;
  buyerCity: string | null;
  buyerDepartment: string | null;
  buyerCountry: string | null;
  currencyCode: string;
  localeCode: string;
  providerId: string | null;
  status: string;
  issueDate: string | undefined;
  /** Due date a note repeats: the one the original declared for its credit part. */
  creditDueDate: string | undefined;
  isIssuerContingency: boolean;
  buyerProfile: FiscalBuyerProfile;
}

/** Look up the original sale's fiscal document (`DEE`/`FEV`) referenced by an `NC`/`ND`. */
export function resolveOriginalSaleFiscalDocument(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string
): OriginalSaleFiscalDocument | undefined {
  const row = tx
    .select({
      id: fiscalDocuments.id,
      emittedAt: fiscalDocuments.emittedAt,
      contingencyType,
      cufe: fiscalDocuments.cufe,
      kind: fiscalDocuments.kind,
      documentNumber: fiscalDocuments.documentNumber,
      customerId: fiscalDocuments.customerId,
      buyerTaxId: fiscalDocuments.buyerTaxId,
      buyerTaxIdTypeCode: fiscalDocuments.buyerTaxIdTypeCode,
      buyerName: fiscalDocuments.buyerName,
      buyerEmail: fiscalDocuments.buyerEmail,
      buyerAddress: fiscalDocuments.buyerAddress,
      buyerCity: fiscalDocuments.buyerCity,
      buyerDepartment: fiscalDocuments.buyerDepartment,
      buyerCountry: fiscalDocuments.buyerCountry,
      currencyCode: fiscalDocuments.currencyCode,
      localeCode: fiscalDocuments.localeCode,
      providerId: fiscalDocuments.providerId,
      status: fiscalDocuments.status,
    })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.source, 'sale'),
        eq(fiscalDocuments.sourceId, saleId),
        inArray(fiscalDocuments.kind, SALE_ORIGIN_DOCUMENT_KINDS)
      )
    )
    .get();
  if (!row) return undefined;
  const { id, emittedAt, contingencyType: originalContingencyType, ...document } = row;
  const frozen = readFrozenIssueInput(tx, tenantId, id);
  // The frozen input holds the date in the XML; only a synchronous document has none.
  const issueDate = frozen?.issueDate ?? colombianDay(emittedAt) ?? undefined;
  return {
    ...document,
    issueDate,
    creditDueDate:
      issueDate &&
      declaredDueDate({ source: 'sale', issueDate, creditDueDate: frozen?.creditDueDate }),
    isIssuerContingency: originalContingencyType === '03',
    buyerProfile: {
      personType: frozen?.buyer?.personType,
      vatResponsible: frozen?.buyer?.vatResponsible,
    },
  };
}

/** Issue input of the signed attempt: a requeued document leaves rows with dates never signed. */
function readFrozenIssueInput(
  tx: DatabaseInstance,
  tenantId: string,
  fiscalDocumentId: string
): Partial<FiscalAdapterIssueInput> | undefined {
  const row = tx
    .select({ payload: fiscalOutbox.payload })
    .from(fiscalOutbox)
    .innerJoin(
      fiscalDocuments,
      and(
        eq(fiscalDocuments.id, fiscalOutbox.fiscalDocumentId),
        eq(fiscalDocuments.tenantId, fiscalOutbox.tenantId)
      )
    )
    .where(
      and(eq(fiscalOutbox.tenantId, tenantId), eq(fiscalOutbox.fiscalDocumentId, fiscalDocumentId))
    )
    .orderBy(...signedAttemptFirst)
    .get();
  const input = isPlainRecord(row?.payload) ? row.payload.adapterInput : undefined;
  return isPlainRecord(input) ? input : undefined;
}

/** Look up the original purchase's DSE document referenced by a `NADS`. */
export function resolveOriginalPurchaseFiscalDocument(
  tx: DatabaseInstance,
  tenantId: string,
  purchaseId: string
): OriginalSaleFiscalDocument | undefined {
  const row = tx
    .select({
      id: fiscalDocuments.id,
      emittedAt: fiscalDocuments.emittedAt,
      contingencyType,
      cufe: fiscalDocuments.cufe,
      kind: fiscalDocuments.kind,
      documentNumber: fiscalDocuments.documentNumber,
      customerId: fiscalDocuments.customerId,
      buyerTaxId: fiscalDocuments.buyerTaxId,
      buyerTaxIdTypeCode: fiscalDocuments.buyerTaxIdTypeCode,
      buyerName: fiscalDocuments.buyerName,
      buyerEmail: fiscalDocuments.buyerEmail,
      buyerAddress: fiscalDocuments.buyerAddress,
      buyerCity: fiscalDocuments.buyerCity,
      buyerDepartment: fiscalDocuments.buyerDepartment,
      buyerCountry: fiscalDocuments.buyerCountry,
      currencyCode: fiscalDocuments.currencyCode,
      localeCode: fiscalDocuments.localeCode,
      providerId: fiscalDocuments.providerId,
      status: fiscalDocuments.status,
    })
    .from(fiscalDocuments)
    .where(
      and(
        eq(fiscalDocuments.tenantId, tenantId),
        eq(fiscalDocuments.source, 'purchase'),
        eq(fiscalDocuments.sourceId, purchaseId),
        eq(fiscalDocuments.kind, 'DSE')
      )
    )
    .get();
  if (!row) return undefined;
  const { id, emittedAt, contingencyType: originalContingencyType, ...document } = row;
  const frozen = readFrozenIssueInput(tx, tenantId, id);
  const issueDate = frozen?.issueDate ?? colombianDay(emittedAt) ?? undefined;
  return {
    ...document,
    issueDate,
    creditDueDate:
      issueDate &&
      declaredDueDate({ source: 'purchase', issueDate, creditDueDate: frozen?.creditDueDate }),
    isIssuerContingency: originalContingencyType === '03',
    buyerProfile: {
      personType: frozen?.buyer?.personType,
      vatResponsible: frozen?.buyer?.vatResponsible,
      isNonResident: frozen?.buyer?.isNonResident,
      postalCode: frozen?.buyer?.postalCode,
      municipalityCode: frozen?.buyer?.municipalityCode,
      departmentCode: frozen?.buyer?.departmentCode,
      countryCode: frozen?.buyer?.countryCode,
    },
  };
}

/** Origin kind, falling back to the sale's intent while its document is still pending. */
export function resolveOriginalSaleDocumentKind(
  tx: DatabaseInstance,
  tenantId: string,
  saleId: string
): FiscalDocumentKind | undefined {
  return (
    resolveOriginalSaleFiscalDocument(tx, tenantId, saleId)?.kind ??
    tx
      .select({ kind: fiscalEmissionIntents.kind })
      .from(fiscalEmissionIntents)
      .where(
        and(
          eq(fiscalEmissionIntents.tenantId, tenantId),
          eq(fiscalEmissionIntents.source, 'sale'),
          eq(fiscalEmissionIntents.sourceId, saleId),
          inArray(fiscalEmissionIntents.kind, SALE_ORIGIN_DOCUMENT_KINDS)
        )
      )
      .get()?.kind
  );
}

/** A `pending-` CUFE is a local placeholder and must never reach a note's XML. */
export function issuedCufe(document: { cufe: string } | undefined): string | undefined {
  return document && !document.cufe.startsWith('pending-') ? document.cufe : undefined;
}
