/**
 * Durable fiscal emission intents.
 *
 * Completed-sale transactions persist one frozen intent before committing the
 * Command Envelope result. Materialization is local-only: it allocates the
 * fiscal consecutive and creates the document, item snapshots and provider
 * outbox in one later transaction. A crash can therefore delay emission, but
 * cannot erase the obligation to emit.
 *
 * @module services/fiscal/orchestrator/intents
 */
import { and, eq, inArray, isNull, lte, or, sql } from 'drizzle-orm';
import { nanoid } from 'nanoid';
import type { DatabaseInstance } from '../../../db/index.js';
import { createClockStepRealigner } from '../../../lib/outbox/clock-step.js';
import {
  companies,
  fiscalDocumentItems,
  fiscalDocumentItemTaxComponents,
  fiscalDocuments,
  fiscalEmissionIntents,
  fiscalOutbox,
  providerPayableInvoicePurchases,
  providerPayableInvoices,
  tenants,
  type FiscalDocumentKind,
  type FiscalDocumentSource,
  type FiscalEmissionIntentRow,
} from '../../../db/schema.js';
import { writeAuditLog } from '../../audit-logs.js';
import type { PuntovivoLogger } from '../../../logging/logger.js';
import { resolveTenantLocale } from '../../tenant-locale.js';
import {
  resolveFiscalHashEnvironment,
  resolveFiscalIssuerTaxId,
  withLiveFiscalSecrets,
  freezeFiscalSettings,
} from '../issuer-context.js';
import type { FiscalAdapterIssueInput } from '../adapter.js';
import { CONSUMIDOR_FINAL, type FiscalEnvironment } from '../cufe.js';
import { allocateNextFolio } from '../packs/cl/caf-allocator.js';
import { mapInternalKindToTipoDte } from '../packs/cl/mappings.js';
import { describeFiscalProvider, getFiscalAdapter, isSupportedFiscalCountry } from '../registry.js';
import {
  assertFiscalTaxHeaderParity,
  getResolvedLineTaxComponents,
  sumTaxTotals,
  toAdapterLines,
  toDocumentItemValues,
  toDocumentTaxComponentValues,
} from './tax-lines.js';
import {
  hydrateLegacyHeaderCharges,
  isCountryFiscalEnabled,
  isDianEnabled,
  isPlainRecord,
  readLiveTenantSettings,
  resolveOriginalPurchaseFiscalDocument,
  resolveOriginalSaleDocumentKind,
  resolveOriginalSaleFiscalDocument,
  splitIssueTimestamp,
} from './helpers.js';
import {
  declaresCredit,
  findColombiaTotalsDefect,
  resolveDianDiscrepancyResponse,
} from '../packs/co/ubl21-xml.js';
import { readCoFiscalSettings } from '../packs/co/settings.js';
import { clockSkewBlockDetails, evaluateCoClockSkew } from '../packs/co/clock-skew.js';
import {
  distinctPaymentMethods,
  resolveBuyer,
  resolveCreditDueDate,
  resolvePaymentMethods,
  resolvePosRegister,
  type FiscalMonetarySnapshot,
} from './snapshots.js';
import {
  advanceFiscalConsecutive,
  nextFiscalNumber,
  numberingEnvironmentFromSettings,
  peekNumberingRange,
  selectNumberingRange,
} from '../numbering/select.js';
import type { EmitFiscalDocumentResult, ResolvedBuyer, ResolvedLine } from './types.js';

const INTENT_PAYLOAD_VERSION = 1;
/** Kinds a sale itself issues; notes reference whichever one it got. */
const SALE_DOCUMENT_KINDS = ['DEE', 'FEV'] as const satisfies readonly FiscalDocumentKind[];
const MAX_MATERIALIZATION_ATTEMPTS = 8;
const MATERIALIZATION_RETRY_BASE_MS = 1_000;

type FiscalAdapterInputTemplate = Omit<FiscalAdapterIssueInput, 'resolution' | 'chileAllocation'>;

interface FiscalIntentResolutionSnapshot {
  id: string;
  resolutionNumber: string;
  prefix: string;
  technicalKey: string | null;
  fromNumber: number;
  toNumber: number;
  validFrom: string;
  validUntil: string;
}

export interface FiscalEmissionIntentPayloadV1 {
  version: 1;
  requestedAt: string;
  countryCode: string;
  providerId: string;
  siteId: string;
  buyerCustomerId: string | null;
  resolution: FiscalIntentResolutionSnapshot | null;
  adapterInput: FiscalAdapterInputTemplate;
  amounts: FiscalMonetarySnapshot;
  lines: ResolvedLine[];
}

export interface PreparedSaleFiscalIntent {
  id: string;
  tenantId: string;
  source: FiscalDocumentSource;
  sourceId: string;
  saleId: string | null;
  purchaseId?: string | null | undefined;
  kind: FiscalDocumentKind;
  requestedByUserId: string;
  status: 'queued' | 'blocked';
  payload: FiscalEmissionIntentPayloadV1;
  lastError: Record<string, unknown> | null;
  createdAt: string;
}

export interface PurchaseFiscalPreconditions {
  enabled: boolean;
  countryCode: string;
  currency: string;
  locale: string;
  timezone: string;
  tenantSettings: Record<string, unknown>;
  frozenSettings: Record<string, unknown>;
  companyName: string | undefined;
  providerId: string;
  adapterValidationOk: boolean;
  adapterValidationIssues: unknown;
}

/**
 * Pre-load all async metadata needed to build a purchase DSE/NADS intent
 * before opening a synchronous SQLite `better-sqlite3` write transaction.
 */
export async function loadPurchaseFiscalPreconditions(
  db: DatabaseInstance,
  tenantId: string,
  log?: Pick<PuntovivoLogger, 'warn' | 'debug'>
): Promise<PurchaseFiscalPreconditions | null> {
  if (!(await isDianEnabled(db, tenantId))) return null;
  const locale = await resolveTenantLocale(db, tenantId);
  if (locale.countryCode !== 'CO' || !isSupportedFiscalCountry(locale.countryCode)) return null;

  const tenantRow = await db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const tenantSettings = (tenantRow?.settings ?? {}) as Record<string, unknown>;
  if (!isCountryFiscalEnabled(tenantSettings, locale.countryCode)) return null;

  const companyRow = await db
    .select({ name: companies.name })
    .from(companies)
    .where(eq(companies.tenantId, tenantId))
    .limit(1)
    .get();

  const adapter = getFiscalAdapter(locale.countryCode);
  const frozenSettings = freezeFiscalSettings(tenantSettings, locale.countryCode);
  let adapterValidationOk: boolean;
  let adapterValidationIssues: unknown;
  try {
    const validation = await adapter.validateConfig({
      tenantId,
      countryCode: adapter.countryCode,
      settings: withLiveFiscalSecrets(frozenSettings, tenantSettings) ?? frozenSettings,
    });
    adapterValidationOk = validation.ok;
    if (!validation.ok) adapterValidationIssues = validation.issues;
  } catch (error) {
    adapterValidationOk = false;
    adapterValidationIssues = 'adapter_configuration_validation_failed';
    log?.warn(
      { err: error, tenantId, countryCode: adapter.countryCode },
      'purchase fiscal intent configuration validation failed'
    );
  }

  return {
    enabled: true,
    countryCode: locale.countryCode,
    currency: locale.currency,
    locale: locale.locale,
    timezone: locale.timezone,
    tenantSettings,
    frozenSettings,
    companyName: companyRow?.name ?? undefined,
    providerId: adapter.providerId,
    adapterValidationOk,
    adapterValidationIssues,
  };
}

export interface PurchaseSellerSnapshot {
  taxId: string;
  taxIdTypeCode: string;
  name: string;
  email: string | null;
  address: string | null;
  city: string | null;
  department: string | null;
  country: string | null;
  personType?: 'natural' | 'legal' | undefined;
  isNonResident?: boolean | undefined;
  postalCode?: string | null | undefined;
  municipalityCode?: string | null | undefined;
  departmentCode?: string | null | undefined;
  countryCode?: string | null | undefined;
}

export interface BuildPurchaseFiscalIntentArgs {
  preconditions: PurchaseFiscalPreconditions;
  tenantId: string;
  userId: string;
  purchaseId: string;
  siteId: string;
  source: 'purchase' | 'purchase_return' | 'void';
  sourceId: string;
  kind: 'DSE' | 'NADS';
  seller: PurchaseSellerSnapshot;
  amounts: FiscalMonetarySnapshot;
  lines: ResolvedLine[];
  requestedAt: string;
  originalCufe?: string | undefined;
  correctionConceptCode?: string | undefined;
  correctionDescription?: string | undefined;
  reasonCode?: string | undefined;
}

function resolvePurchaseCreditDueDate(
  tx: DatabaseInstance,
  tenantId: string,
  purchaseId: string
): string | undefined {
  const joined = tx
    .select({
      dueAt: providerPayableInvoices.dueAt,
    })
    .from(providerPayableInvoicePurchases)
    .innerJoin(
      providerPayableInvoices,
      and(
        eq(providerPayableInvoices.id, providerPayableInvoicePurchases.invoiceId),
        eq(providerPayableInvoices.tenantId, tenantId)
      )
    )
    .where(
      and(
        eq(providerPayableInvoicePurchases.tenantId, tenantId),
        eq(providerPayableInvoicePurchases.purchaseId, purchaseId)
      )
    )
    .all()
    .find(row => Boolean(row.dueAt));
  if (joined?.dueAt) return joined.dueAt.slice(0, 10);

  const direct = tx
    .select({ dueAt: providerPayableInvoices.dueAt })
    .from(providerPayableInvoices)
    .where(
      and(
        eq(providerPayableInvoices.tenantId, tenantId),
        eq(providerPayableInvoices.purchaseId, purchaseId)
      )
    )
    .get();
  return direct?.dueAt ? direct.dueAt.slice(0, 10) : undefined;
}

/**
 * Synchronous in-tx builder for purchase DSE / NADS emission intents.
 * For `NADS`, a missing numbering range stays `queued` with `resolution: null`
 * so `selectNumberingRange` auto-provisions an internal range at materialization.
 */
export function buildPurchaseFiscalIntentInTx(
  tx: DatabaseInstance,
  args: BuildPurchaseFiscalIntentArgs
): PreparedSaleFiscalIntent {
  const { preconditions, tenantId, userId, purchaseId, siteId, source, sourceId, kind, seller } =
    args;
  const numbering = peekNumberingRange(tx, {
    tenantId,
    siteId,
    kind,
    environment: numberingEnvironmentFromSettings(preconditions.tenantSettings),
    at: args.requestedAt,
  });
  const resolution = numbering.ok ? numbering.range : null;
  const { issueDate, issueTime } = splitIssueTimestamp(
    new Date(args.requestedAt),
    preconditions.timezone
  );
  const creditDueDate = resolvePurchaseCreditDueDate(tx, tenantId, purchaseId);
  const paymentMethod = creditDueDate ? 'credit' : 'cash';
  const paymentMethods = [paymentMethod];
  const headerTaxTotals = sumTaxTotals(args.lines);
  const unnamedLine = args.lines.find(line => line.productName === null);

  const adapterInput: FiscalAdapterInputTemplate = {
    tenantId,
    source,
    sourceId,
    kind,
    issueDate,
    issueTime,
    environment: resolveFiscalHashEnvironment(
      preconditions.countryCode,
      preconditions.tenantSettings
    ),
    issuerNit: resolveFiscalIssuerTaxId(
      preconditions.countryCode,
      preconditions.tenantSettings,
      tenantId
    ),
    issuerName: preconditions.companyName,
    tenantSettings: preconditions.frozenSettings,
    currencyCode: preconditions.currency,
    localeCode: preconditions.locale,
    paymentMethod,
    paymentMethods,
    ...(creditDueDate ? { creditDueDate } : {}),
    buyer: {
      taxId: seller.taxId,
      taxIdTypeCode: seller.taxIdTypeCode,
      name: seller.name,
      email: seller.email,
      address: seller.address,
      city: seller.city,
      department: seller.department,
      country: seller.country,
      personType: seller.personType,
      isNonResident: seller.isNonResident,
      postalCode: seller.postalCode,
      municipalityCode: seller.municipalityCode,
      departmentCode: seller.departmentCode,
      countryCode: seller.countryCode,
    },
    subtotal: args.amounts.subtotal,
    ivaAmount: headerTaxTotals.ivaAmount,
    incAmount: 0,
    icaAmount: 0,
    discountAmount: args.amounts.discountAmount,
    tipAmount: 0,
    serviceChargeAmount: 0,
    totalAmount: args.amounts.total,
    lines: unnamedLine === undefined ? toAdapterLines(args.lines) : [],
    originalCufe:
      args.originalCufe && !args.originalCufe.startsWith('pending-')
        ? args.originalCufe
        : undefined,
    ...(kind === 'NADS' ? { originalKind: 'DSE' as const } : {}),
    correctionConceptCode: args.correctionConceptCode,
    correctionDescription: args.correctionDescription,
    reasonCode: args.reasonCode,
  };

  let status: PreparedSaleFiscalIntent['status'] = 'queued';
  let lastError: Record<string, unknown> | null = null;

  // NADS auto-provisions its internal range on materialization; DSE needs an authorized range.
  if (!numbering.ok && kind !== 'NADS') {
    status = 'blocked';
    lastError = blockedError(numbering.reason, numbering.details);
  } else if (args.lines.length === 0) {
    status = 'blocked';
    lastError = blockedError('purchase_lines_missing');
  } else if (unnamedLine !== undefined) {
    status = 'blocked';
    lastError = blockedError('line_snapshot_unknown', {
      lineNumber: unnamedLine.lineNumber,
      productId: unnamedLine.productId,
    });
  } else {
    const defect = findColombiaTotalsDefect(adapterInput);
    if (defect) {
      status = 'blocked';
      lastError = blockedError(defect.reason, { message: defect.message, ...defect.details });
    }
  }

  if (status === 'queued' && kind === 'NADS') {
    const existingOrigin = resolveOriginalPurchaseFiscalDocument(tx, tenantId, purchaseId);
    const discrepancy = resolveDianDiscrepancyResponse({
      kind: 'NADS',
      originalKind: 'DSE',
      source,
      originalDocumentNumber: existingOrigin?.documentNumber ?? 'PENDING',
      correctionConceptCode: args.correctionConceptCode,
      correctionDescription: args.correctionDescription,
      reasonCode: args.reasonCode,
    });
    if (!discrepancy.ok) {
      status = 'blocked';
      lastError = blockedError('invalid_discrepancy_response', { reason: discrepancy.reason });
    }
  }

  if (status === 'queued') {
    const coSettings = readCoFiscalSettings(preconditions.tenantSettings);
    const clockEval = evaluateCoClockSkew(coSettings, Date.parse(args.requestedAt));
    if (clockEval.state === 'blocked') {
      status = 'blocked';
      lastError = blockedError('clock_skew_exceeded', clockSkewBlockDetails(coSettings, clockEval));
    }
  }

  if (status === 'queued' && !preconditions.adapterValidationOk) {
    status = 'blocked';
    lastError =
      preconditions.adapterValidationIssues === 'adapter_configuration_validation_failed'
        ? blockedError('adapter_configuration_validation_failed')
        : blockedError('adapter_configuration_invalid', preconditions.adapterValidationIssues);
  }

  const resolutionSnapshot: FiscalIntentResolutionSnapshot | null = resolution
    ? {
        id: resolution.id,
        resolutionNumber: resolution.resolutionNumber,
        prefix: resolution.prefix,
        technicalKey: resolution.technicalKey,
        fromNumber: resolution.fromNumber,
        toNumber: resolution.toNumber,
        validFrom: resolution.validFrom,
        validUntil: resolution.validUntil,
      }
    : null;

  return {
    id: nanoid(),
    tenantId,
    source,
    sourceId,
    saleId: null,
    purchaseId,
    kind,
    requestedByUserId: userId,
    status,
    payload: {
      version: 1,
      requestedAt: args.requestedAt,
      countryCode: preconditions.countryCode,
      providerId: preconditions.providerId,
      siteId,
      buyerCustomerId: null,
      resolution: resolutionSnapshot,
      adapterInput,
      amounts: args.amounts,
      lines: args.lines,
    },
    lastError,
    createdAt: args.requestedAt,
  };
}

export interface PrepareSaleFiscalIntentArgs {
  db: DatabaseInstance;
  tenantId: string;
  userId: string;
  saleId: string;
  siteId: string;
  customerId: string | null;
  paymentMethod: string;
  /** Tenders of a sale being completed; stored sales read their own. */
  payments?: ReadonlyArray<{ method: string; amount: number }> | undefined;
  amounts: FiscalMonetarySnapshot;
  lines: ResolvedLine[];
  completedAt: string;
  log: Pick<PuntovivoLogger, 'warn' | 'debug'>;
  source?: FiscalDocumentSource | undefined;
  sourceId?: string | undefined;
  kind?: FiscalDocumentKind | undefined;
  /** Buyer the customer asked the document to name, frozen instead of the customer row. */
  buyer?: ResolvedBuyer | undefined;
  originalCufe?: string | undefined;
  correctionConceptCode?: string | undefined;
  correctionDescription?: string | undefined;
  reasonCode?: string | undefined;
  environment?: FiscalEnvironment | undefined;
}

function blockedError(reason: string, details?: unknown): Record<string, unknown> {
  return {
    code: 'FISCAL_INTENT_BLOCKED',
    reason,
    ...(details === undefined ? {} : { details }),
  };
}

class FiscalIntentBlockedError extends Error {
  constructor(
    readonly reason: string,
    readonly details?: unknown
  ) {
    super(`Fiscal intent blocked: ${reason}`);
    this.name = 'FiscalIntentBlockedError';
  }
}

class FiscalIntentDependencyPendingError extends Error {
  constructor(readonly reason: string) {
    super(`Fiscal intent dependency pending: ${reason}`);
    this.name = 'FiscalIntentDependencyPendingError';
  }
}

/**
 * Resolve every mutable fiscal input before the sale owns the SQLite writer.
 * Once the tenant has enabled a supported fiscal pack, missing configuration
 * creates a durable `blocked` intent rather than silently dropping the work.
 */
export async function prepareSaleFiscalIntent(
  args: PrepareSaleFiscalIntentArgs
): Promise<PreparedSaleFiscalIntent | null> {
  const {
    db,
    tenantId,
    userId,
    saleId,
    siteId,
    customerId,
    paymentMethod,
    amounts,
    lines,
    completedAt,
  } = args;
  const source = args.source ?? 'sale';
  const sourceId = args.sourceId ?? saleId;
  const kind = args.kind ?? 'DEE';
  if (!(await isDianEnabled(db, tenantId))) return null;

  const locale = await resolveTenantLocale(db, tenantId);
  if (!isSupportedFiscalCountry(locale.countryCode)) return null;

  const tenantRow = await db
    .select({ settings: tenants.settings })
    .from(tenants)
    .where(eq(tenants.id, tenantId))
    .get();
  const tenantSettings = (tenantRow?.settings ?? {}) as Record<string, unknown>;
  if (!isCountryFiscalEnabled(tenantSettings, locale.countryCode)) return null;

  const adapter = getFiscalAdapter(locale.countryCode);
  const [buyer, companyRow, numbering] = await Promise.all([
    args.buyer ?? resolveBuyer(db, tenantId, customerId),
    db
      .select({ name: companies.name })
      .from(companies)
      .where(eq(companies.tenantId, tenantId))
      .limit(1)
      .get(),
    Promise.resolve(
      peekNumberingRange(db, {
        tenantId,
        siteId,
        kind,
        environment: numberingEnvironmentFromSettings(tenantSettings),
        at: completedAt,
      })
    ),
  ]);
  const resolution = numbering.ok ? numbering.range : null;
  // Secrets stay out of the durable payload; the worker re-attaches them.
  const frozenSettings = freezeFiscalSettings(tenantSettings, locale.countryCode);
  const { issueDate, issueTime } = splitIssueTimestamp(new Date(completedAt), locale.timezone);
  const headerTaxTotals = sumTaxTotals(lines);
  // A line whose sale-time description was never recorded. Resolved here, ahead
  // of the adapter input, because the intent has to BLOCK on it rather than
  // throw: this runs while a sale is being completed, and a sale must not fail
  // because a fiscal document cannot be built.
  const unnamedLine = lines.find(line => line.productName === null);
  const adapterInput: FiscalAdapterInputTemplate = {
    tenantId,
    source,
    sourceId,
    kind,
    issueDate,
    issueTime,
    environment:
      args.environment ?? resolveFiscalHashEnvironment(locale.countryCode, tenantSettings),
    issuerNit: resolveFiscalIssuerTaxId(locale.countryCode, tenantSettings, tenantId),
    issuerName: companyRow?.name ?? undefined,
    tenantSettings: frozenSettings,
    currencyCode: locale.currency,
    localeCode: locale.locale,
    paymentMethod,
    paymentMethods: args.payments
      ? distinctPaymentMethods(args.payments)
      : resolvePaymentMethods(db, tenantId, saleId),
    buyer: {
      taxId: buyer.taxId,
      taxIdTypeCode: buyer.taxIdTypeCode,
      name: buyer.name,
      email: buyer.email,
      address: buyer.address,
      city: buyer.city,
      department: buyer.department,
      country: buyer.country,
      personType: buyer.personType,
      vatResponsible: buyer.vatResponsible,
    },
    subtotal: amounts.subtotal,
    ivaAmount: headerTaxTotals.ivaAmount,
    incAmount: headerTaxTotals.incAmount,
    icaAmount: 0,
    discountAmount: amounts.discountAmount,
    tipAmount: amounts.tipAmount ?? 0,
    serviceChargeAmount: amounts.serviceChargeAmount ?? 0,
    totalAmount: amounts.total,
    // Safe here only because `unnamedLine` is resolved above and blocks the
    // intent: toAdapterLines refuses a null name by throwing, and a missing
    // snapshot deserves a durable blocked intent the operator can see, not an
    // exception in the middle of completing a sale.
    lines: unnamedLine === undefined ? toAdapterLines(lines) : [],
    originalCufe:
      args.originalCufe && !args.originalCufe.startsWith('pending-')
        ? args.originalCufe
        : undefined,
    correctionConceptCode: args.correctionConceptCode,
    correctionDescription: args.correctionDescription,
    reasonCode: args.reasonCode,
  };

  let status: PreparedSaleFiscalIntent['status'] = 'queued';
  let lastError: Record<string, unknown> | null = null;
  // Shared with the enqueue path so both refuse the same consecutives.
  if (!numbering.ok) {
    status = 'blocked';
    lastError = blockedError(numbering.reason, numbering.details);
  } else if (lines.length === 0) {
    status = 'blocked';
    lastError = blockedError('sale_lines_missing');
  } else if (unnamedLine !== undefined) {
    // Migration 0052 states the rule the whole subsystem follows: unknown
    // provenance stays explicitly unknown. A document cannot be built without
    // inventing the description, so the intent stays durably blocked and the
    // operator sees why instead of the sale failing.
    status = 'blocked';
    lastError = blockedError('line_snapshot_unknown', {
      lineNumber: unnamedLine.lineNumber,
      productId: unnamedLine.productId,
    });
  } else {
    try {
      assertFiscalTaxHeaderParity(amounts.taxAmount, headerTaxTotals);
    } catch {
      status = 'blocked';
      lastError = blockedError('tax_header_mismatch', {
        headerTaxAmount: amounts.taxAmount,
        ...headerTaxTotals,
      });
    }
  }
  if (status === 'queued' && adapter.countryCode === 'CO') {
    const defect = findColombiaTotalsDefect(adapterInput);
    if (defect) {
      status = 'blocked';
      lastError = blockedError(defect.reason, { message: defect.message, ...defect.details });
    }
  }
  if (status === 'queued' && adapter.countryCode === 'CO' && (kind === 'NC' || kind === 'ND')) {
    const existingOrigin = resolveOriginalSaleFiscalDocument(db, tenantId, saleId);
    const discrepancy = resolveDianDiscrepancyResponse({
      kind,
      originalKind:
        resolveOriginalSaleDocumentKind(db, tenantId, saleId) ??
        (args.correctionConceptCode === '6' ? 'FEV' : undefined),
      source,
      // Reference number is finalized on materialization; validate the concept code here
      // so invalid notes stay durably blocked instead of consuming a consecutive.
      originalDocumentNumber: existingOrigin?.documentNumber ?? 'PENDING',
      correctionConceptCode: args.correctionConceptCode,
      correctionDescription: args.correctionDescription,
      reasonCode: args.reasonCode,
    });
    if (!discrepancy.ok) {
      status = 'blocked';
      lastError = blockedError('invalid_discrepancy_response', { reason: discrepancy.reason });
    }
  }
  if (status === 'queued' && adapter.countryCode === 'CO') {
    const coSettings = readCoFiscalSettings(tenantSettings);
    const clockEval = evaluateCoClockSkew(coSettings, Date.parse(completedAt));
    if (clockEval.state === 'blocked') {
      status = 'blocked';
      lastError = blockedError('clock_skew_exceeded', clockSkewBlockDetails(coSettings, clockEval));
    } else if (clockEval.state === 'warn') {
      args.log.warn(
        {
          tenantId,
          saleId,
          clockSkewMs: coSettings.lastClockSkewMs,
          thresholdSeconds: coSettings.clockSkewThresholdSeconds,
        },
        'CO local clock skew above warning threshold; proceeding with fiscal intent'
      );
    }
  }
  if (status === 'queued') {
    try {
      const validation = await adapter.validateConfig({
        tenantId,
        countryCode: adapter.countryCode,
        settings: withLiveFiscalSecrets(frozenSettings, tenantSettings) ?? frozenSettings,
      });
      if (!validation.ok) {
        status = 'blocked';
        lastError = blockedError('adapter_configuration_invalid', validation.issues);
      }
    } catch (error) {
      status = 'blocked';
      lastError = blockedError('adapter_configuration_validation_failed');
      args.log.warn(
        { err: error, tenantId, countryCode: adapter.countryCode },
        'fiscal intent configuration validation failed; preserving blocked intent'
      );
    }
  }
  const resolutionSnapshot: FiscalIntentResolutionSnapshot | null = resolution
    ? {
        id: resolution.id,
        resolutionNumber: resolution.resolutionNumber,
        prefix: resolution.prefix,
        technicalKey: resolution.technicalKey,
        fromNumber: resolution.fromNumber,
        toNumber: resolution.toNumber,
        validFrom: resolution.validFrom,
        validUntil: resolution.validUntil,
      }
    : null;

  return {
    id: nanoid(),
    tenantId,
    source,
    sourceId,
    saleId,
    kind,
    requestedByUserId: userId,
    status,
    payload: {
      version: 1,
      requestedAt: completedAt,
      countryCode: locale.countryCode,
      providerId: adapter.providerId,
      siteId,
      buyerCustomerId: buyer.customerId,
      resolution: resolutionSnapshot,
      adapterInput,
      amounts,
      lines,
    },
    lastError,
    createdAt: completedAt,
  };
}

/** Insert the prepared intent in the caller's already-open write transaction. */
export function insertFiscalIntentInTransaction(
  tx: DatabaseInstance,
  intent: PreparedSaleFiscalIntent | null
): string | null {
  if (!intent) return null;
  const existing = tx
    .select({ id: fiscalEmissionIntents.id })
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, intent.tenantId),
        eq(fiscalEmissionIntents.source, intent.source),
        eq(fiscalEmissionIntents.sourceId, intent.sourceId),
        eq(fiscalEmissionIntents.kind, intent.kind)
      )
    )
    .get();
  if (existing) return existing.id;

  const { adapterInput } = intent.payload;
  // Read here because the receivable is written after the intent is prepared.
  const payload: FiscalEmissionIntentPayloadV1 =
    intent.source === 'sale' && intent.saleId && declaresCredit(adapterInput)
      ? {
          ...intent.payload,
          adapterInput: {
            ...adapterInput,
            creditDueDate: resolveCreditDueDate(tx, intent.tenantId, intent.saleId),
          },
        }
      : intent.payload;

  tx.insert(fiscalEmissionIntents)
    .values({
      id: intent.id,
      tenantId: intent.tenantId,
      source: intent.source,
      sourceId: intent.sourceId,
      saleId: intent.saleId,
      purchaseId: intent.purchaseId ?? null,
      kind: intent.kind,
      requestedByUserId: intent.requestedByUserId,
      status: intent.status,
      payload: payload as unknown as Record<string, unknown>,
      payloadVersion: INTENT_PAYLOAD_VERSION,
      fiscalDocumentId: null,
      attempts: 0,
      nextRetryAt: null,
      lastError: intent.lastError,
      claimToken: null,
      lockedAt: null,
      createdAt: intent.createdAt,
      updatedAt: intent.createdAt,
    })
    .run();
  return intent.id;
}

/**
 * Re-arming an intent blocked by its pack configuration re-reads the
 * issuer contract (fiscal settings branch, issuer id, environment) from
 * the tenant's current settings: that frozen contract was the defect.
 * Amounts, lines, buyer, numbering and the sale timestamp stay frozen.
 * Returns null when the payload must be kept as is.
 */
export function refreshBlockedIntentIssuerContract(
  payload: unknown,
  lastError: unknown,
  liveSettings: Record<string, unknown>
): FiscalEmissionIntentPayloadV1 | null {
  const reason = isPlainRecord(lastError) ? lastError.reason : undefined;
  if (reason !== 'adapter_configuration_invalid' || !isIntentPayloadV1(payload)) return null;
  const { countryCode, adapterInput } = payload;
  return {
    ...payload,
    adapterInput: {
      ...adapterInput,
      tenantSettings: freezeFiscalSettings(liveSettings, countryCode),
      issuerNit: resolveFiscalIssuerTaxId(countryCode, liveSettings, adapterInput.tenantId),
      environment: resolveFiscalHashEnvironment(countryCode, liveSettings),
    },
  };
}

/**
 * Re-arm every intent of one country that was waiting only for its issuer
 * configuration, so completing the settings resumes emission by itself.
 */
export function rearmConfigurationBlockedIntents(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    actorId: string;
    countryCode: string;
    liveSettings: Record<string, unknown>;
  }
): number {
  const nowIso = new Date().toISOString();
  const ownedAndBlocked = and(
    eq(fiscalEmissionIntents.tenantId, args.tenantId),
    eq(fiscalEmissionIntents.status, 'blocked')
  );
  const blocked = tx
    .select({
      id: fiscalEmissionIntents.id,
      attempts: fiscalEmissionIntents.attempts,
      payload: fiscalEmissionIntents.payload,
      lastError: fiscalEmissionIntents.lastError,
    })
    .from(fiscalEmissionIntents)
    .where(ownedAndBlocked)
    .all();
  let rearmed = 0;
  for (const row of blocked) {
    const payload = refreshBlockedIntentIssuerContract(
      row.payload,
      row.lastError,
      args.liveSettings
    );
    if (payload?.countryCode !== args.countryCode) continue;
    tx.update(fiscalEmissionIntents)
      .set({
        payload: payload as unknown as Record<string, unknown>,
        status: 'queued',
        nextRetryAt: null,
        claimToken: null,
        lockedAt: null,
        updatedAt: nowIso,
      })
      .where(and(eq(fiscalEmissionIntents.id, row.id), ownedAndBlocked))
      .run();
    writeAuditLog({
      tx,
      tenantId: args.tenantId,
      actorId: args.actorId,
      action: 'fiscal.intent.rearmed',
      resourceType: 'fiscal_emission_intent',
      resourceId: row.id,
      before: { status: 'blocked', attempts: row.attempts },
      after: { status: 'queued', attempts: row.attempts, issuerContractRefreshed: true },
    });
    rearmed += 1;
  }
  return rearmed;
}

/** Moves a clock-skew blocked intent to the current time, the moment it is really issued. */
export function restampClockSkewIntentPayload(
  payload: FiscalEmissionIntentPayloadV1,
  now: Date,
  timezone: string
): FiscalEmissionIntentPayloadV1 {
  return {
    ...payload,
    requestedAt: now.toISOString(),
    adapterInput: { ...payload.adapterInput, ...splitIssueTimestamp(now, timezone) },
  };
}

/**
 * Re-arm intents blocked on `clock_skew_exceeded`. They were never signed nor
 * sent, so each one takes the current time and drops its old reason. Without
 * an actor the audit entry names the user who requested the sale.
 */
export function rearmClockSkewBlockedIntents(
  tx: DatabaseInstance,
  args: {
    tenantId: string;
    actorId?: string | undefined;
    countryCode: string;
    intentIds?: readonly string[] | undefined;
    trigger?: 'check_clock' | 'threshold_change' | 'retry' | 'clock_probe' | undefined;
    now?: Date | undefined;
    timezone?: string | undefined;
  }
): number {
  const nowDate = args.now ?? new Date();
  const nowIso = nowDate.toISOString();
  const timezone = args.timezone ?? 'America/Bogota';
  const ownedAndBlocked = and(
    eq(fiscalEmissionIntents.tenantId, args.tenantId),
    eq(fiscalEmissionIntents.status, 'blocked')
  );
  const blocked = tx
    .select({
      id: fiscalEmissionIntents.id,
      attempts: fiscalEmissionIntents.attempts,
      payload: fiscalEmissionIntents.payload,
      lastError: fiscalEmissionIntents.lastError,
      requestedByUserId: fiscalEmissionIntents.requestedByUserId,
    })
    .from(fiscalEmissionIntents)
    .where(
      args.intentIds
        ? and(ownedAndBlocked, inArray(fiscalEmissionIntents.id, [...args.intentIds]))
        : ownedAndBlocked
    )
    .all();

  let rearmed = 0;
  for (const row of blocked) {
    if (!isPlainRecord(row.lastError) || row.lastError.reason !== 'clock_skew_exceeded') continue;
    if (!isIntentPayloadV1(row.payload) || row.payload.countryCode !== args.countryCode) continue;

    const restamped = restampClockSkewIntentPayload(row.payload, nowDate, timezone);
    tx.update(fiscalEmissionIntents)
      .set({
        payload: restamped as unknown as Record<string, unknown>,
        status: 'queued',
        lastError: null,
        nextRetryAt: null,
        claimToken: null,
        lockedAt: null,
        updatedAt: nowIso,
      })
      .where(and(eq(fiscalEmissionIntents.id, row.id), ownedAndBlocked))
      .run();

    writeAuditLog({
      tx,
      tenantId: args.tenantId,
      actorId: args.actorId ?? row.requestedByUserId,
      action: 'fiscal.intent.rearmed',
      resourceType: 'fiscal_emission_intent',
      resourceId: row.id,
      before: {
        status: 'blocked',
        attempts: row.attempts,
        reason: 'clock_skew_exceeded',
        requestedAt: row.payload.requestedAt,
      },
      after: { status: 'queued', attempts: row.attempts, requestedAt: restamped.requestedAt },
      ...(args.trigger ? { metadata: { trigger: args.trigger } } : {}),
    });
    rearmed += 1;
  }
  return rearmed;
}

/** Provider of an intent of this country waiting only for its clock, or null when none waits. */
export function findClockSkewBlockedIntentProvider(
  db: DatabaseInstance,
  tenantId: string,
  countryCode: string
): string | null {
  const row = db
    .select({
      providerId: sql<
        string | null
      >`json_extract(${fiscalEmissionIntents.payload}, '$.providerId')`,
    })
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, tenantId),
        eq(fiscalEmissionIntents.status, 'blocked'),
        sql`json_extract(${fiscalEmissionIntents.lastError}, '$.reason') = 'clock_skew_exceeded'`,
        sql`json_extract(${fiscalEmissionIntents.payload}, '$.countryCode') = ${countryCode}`
      )
    )
    .limit(1)
    .get();
  return row ? (row.providerId ?? '') : null;
}

function isIntentPayloadV1(value: unknown): value is FiscalEmissionIntentPayloadV1 {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return false;
  const candidate = value as Partial<FiscalEmissionIntentPayloadV1>;
  return (
    candidate.version === 1 &&
    typeof candidate.requestedAt === 'string' &&
    typeof candidate.countryCode === 'string' &&
    typeof candidate.providerId === 'string' &&
    typeof candidate.siteId === 'string' &&
    typeof candidate.adapterInput === 'object' &&
    candidate.adapterInput !== null &&
    typeof candidate.amounts === 'object' &&
    candidate.amounts !== null &&
    Array.isArray(candidate.lines)
  );
}

function readFiscalDocumentResult(
  db: DatabaseInstance,
  tenantId: string,
  fiscalDocumentId: string
): EmitFiscalDocumentResult | null {
  return (
    db
      .select({
        id: fiscalDocuments.id,
        cufe: fiscalDocuments.cufe,
        documentNumber: fiscalDocuments.documentNumber,
        status: fiscalDocuments.status,
      })
      .from(fiscalDocuments)
      .where(and(eq(fiscalDocuments.id, fiscalDocumentId), eq(fiscalDocuments.tenantId, tenantId)))
      .get() ?? null
  );
}

function materializeClaimedIntent(
  db: DatabaseInstance,
  row: FiscalEmissionIntentRow,
  claimToken: string
): EmitFiscalDocumentResult {
  if (row.payloadVersion !== INTENT_PAYLOAD_VERSION || !isIntentPayloadV1(row.payload)) {
    throw new Error('Unsupported or malformed fiscal intent payload');
  }
  const payload = row.payload;
  if (
    payload.adapterInput.tenantId !== row.tenantId ||
    payload.adapterInput.source !== row.source ||
    payload.adapterInput.sourceId !== row.sourceId ||
    payload.adapterInput.kind !== row.kind
  ) {
    throw new Error('Fiscal intent identity does not match its frozen payload');
  }
  // Null when no range could number the sale; a range registered since then
  // serves the intent once it is re-armed.
  const resolutionSnapshot = payload.resolution;

  return db.transaction(
    tx => {
      const duplicate = tx
        .select({
          id: fiscalDocuments.id,
          cufe: fiscalDocuments.cufe,
          documentNumber: fiscalDocuments.documentNumber,
          status: fiscalDocuments.status,
        })
        .from(fiscalDocuments)
        .where(
          and(
            eq(fiscalDocuments.tenantId, row.tenantId),
            eq(fiscalDocuments.source, row.source),
            eq(fiscalDocuments.sourceId, row.sourceId),
            eq(fiscalDocuments.kind, row.kind)
          )
        )
        .get();
      if (duplicate) {
        const linked = tx
          .update(fiscalEmissionIntents)
          .set({
            status: 'materialized',
            fiscalDocumentId: duplicate.id,
            claimToken: null,
            lockedAt: null,
            nextRetryAt: null,
            lastError: null,
            updatedAt: new Date().toISOString(),
          })
          .where(
            and(
              eq(fiscalEmissionIntents.id, row.id),
              eq(fiscalEmissionIntents.tenantId, row.tenantId),
              eq(fiscalEmissionIntents.status, 'materializing'),
              eq(fiscalEmissionIntents.claimToken, claimToken)
            )
          )
          .run();
        if (linked.changes !== 1) throw new Error('Fiscal intent claim was lost');
        return duplicate;
      }

      // Numbering is allocated here, not at sale time: a range spent or
      // retired since the sale hands over to its successor in this same tx.
      const selection = selectNumberingRange(tx, {
        tenantId: row.tenantId,
        siteId: payload.siteId,
        kind: row.kind,
        environment: numberingEnvironmentFromSettings(payload.adapterInput.tenantSettings),
        at: payload.requestedAt,
        actorId: row.requestedByUserId,
      });
      if (!selection.ok) {
        throw new FiscalIntentBlockedError(selection.reason, {
          resolutionId: resolutionSnapshot?.id ?? null,
          ...selection.details,
        });
      }
      const resolution = selection.range;
      if (payload.lines.length === 0) {
        throw new FiscalIntentBlockedError('sale_lines_missing');
      }
      if (
        resolutionSnapshot &&
        resolution.id === resolutionSnapshot.id &&
        (resolution.resolutionNumber !== resolutionSnapshot.resolutionNumber ||
          resolution.prefix !== resolutionSnapshot.prefix ||
          resolution.technicalKey !== resolutionSnapshot.technicalKey ||
          resolution.fromNumber !== resolutionSnapshot.fromNumber ||
          resolution.toNumber !== resolutionSnapshot.toNumber ||
          resolution.validFrom !== resolutionSnapshot.validFrom ||
          resolution.validUntil !== resolutionSnapshot.validUntil)
      ) {
        throw new FiscalIntentBlockedError('numbering_resolution_changed', {
          resolutionId: resolutionSnapshot.id,
        });
      }

      const headerTaxTotals = sumTaxTotals(payload.lines);
      assertFiscalTaxHeaderParity(payload.amounts.taxAmount, {
        ivaAmount: headerTaxTotals.ivaAmount,
        incAmount: headerTaxTotals.incAmount,
      });

      const next = nextFiscalNumber(tx, row.tenantId, resolution, payload.countryCode);
      if (!next) {
        throw new FiscalIntentBlockedError('numbering_document_number_taken', {
          resolutionId: resolution.id,
        });
      }
      const { consecutive, documentNumber } = next;
      const originalDocument =
        row.kind === 'NC' || row.kind === 'ND'
          ? row.saleId
            ? resolveOriginalSaleFiscalDocument(tx, row.tenantId, row.saleId)
            : undefined
          : row.kind === 'NADS'
            ? row.purchaseId
              ? resolveOriginalPurchaseFiscalDocument(tx, row.tenantId, row.purchaseId)
              : undefined
            : undefined;
      let originalCufe = payload.adapterInput.originalCufe;
      if (row.kind === 'NC' || row.kind === 'ND') {
        if (!originalDocument || originalDocument.cufe.startsWith('pending-')) {
          throw new FiscalIntentDependencyPendingError('original_dee_not_accepted');
        }
        const originalProvider = originalDocument.providerId
          ? describeFiscalProvider(originalDocument.providerId)
          : null;
        // Mock/draft packs produce local evidence, not authority acceptance.
        // Only known non-certified packs may reference their emitted draft;
        // never relax the acceptance requirement for a certified/unknown pack.
        const localDraft =
          originalProvider &&
          originalProvider.maturity !== 'certified' &&
          (originalDocument.status === 'sent' || originalDocument.status === 'pending');
        if (originalDocument.status !== 'accepted' && !localDraft) {
          throw new FiscalIntentDependencyPendingError('original_dee_not_accepted');
        }
        if (originalCufe && originalCufe !== originalDocument.cufe) {
          throw new FiscalIntentBlockedError('original_dee_changed', {
            saleId: row.saleId,
          });
        }
        if (
          (originalProvider && originalProvider.countryCode !== payload.countryCode) ||
          originalDocument.providerId !== payload.providerId
        ) {
          throw new FiscalIntentBlockedError('original_dee_contract_changed', {
            saleId: row.saleId,
          });
        }
        originalCufe = originalDocument.cufe;
      } else if (row.kind === 'NADS') {
        if (originalDocument?.status === 'rejected') {
          throw new FiscalIntentBlockedError('original_dse_rejected', {
            purchaseId: row.purchaseId,
          });
        }
        if (!originalDocument || originalDocument.cufe.startsWith('pending-')) {
          throw new FiscalIntentDependencyPendingError('original_dse_not_accepted');
        }
        const originalProvider = originalDocument.providerId
          ? describeFiscalProvider(originalDocument.providerId)
          : null;
        const localDraft =
          originalProvider &&
          originalProvider.maturity !== 'certified' &&
          (originalDocument.status === 'sent' || originalDocument.status === 'pending');
        if (originalDocument.status !== 'accepted' && !localDraft) {
          throw new FiscalIntentDependencyPendingError('original_dse_not_accepted');
        }
        if (originalCufe && originalCufe !== originalDocument.cufe) {
          throw new FiscalIntentBlockedError('original_dse_changed', {
            purchaseId: row.purchaseId,
          });
        }
        if (
          (originalProvider && originalProvider.countryCode !== payload.countryCode) ||
          originalDocument.providerId !== payload.providerId
        ) {
          throw new FiscalIntentBlockedError('original_dse_contract_changed', {
            purchaseId: row.purchaseId,
          });
        }
        originalCufe = originalDocument.cufe;
      }
      const hydratedAdapterInput = hydrateLegacyHeaderCharges(
        tx,
        row.tenantId,
        payload.adapterInput
      );
      const adapterInput: FiscalAdapterIssueInput = {
        ...hydratedAdapterInput,
        posRegister:
          row.kind === 'DEE' && row.saleId
            ? resolvePosRegister(tx, row.tenantId, row.saleId)
            : undefined,
        originalCufe,
        ...(originalDocument
          ? {
              originalKind: originalDocument.kind,
              originalDocumentNumber: originalDocument.documentNumber,
              originalIssueDate: originalDocument.issueDate,
              originalIsIssuerContingency: originalDocument.isIssuerContingency,
              creditDueDate: declaresCredit(hydratedAdapterInput)
                ? originalDocument.creditDueDate
                : undefined,
            }
          : {}),
        // A credit/adjustment note references immutable fiscal evidence, never a
        // current catalog record or a later tenant currency change.
        buyer: originalDocument
          ? {
              taxId: originalDocument.buyerTaxId,
              taxIdTypeCode: originalDocument.buyerTaxIdTypeCode,
              name: originalDocument.buyerName,
              email: originalDocument.buyerEmail,
              address: originalDocument.buyerAddress,
              city: originalDocument.buyerCity,
              department: originalDocument.buyerDepartment,
              country: originalDocument.buyerCountry,
              ...originalDocument.buyerProfile,
            }
          : hydratedAdapterInput.buyer,
        currencyCode: originalDocument?.currencyCode ?? hydratedAdapterInput.currencyCode,
        localeCode: originalDocument?.localeCode ?? hydratedAdapterInput.localeCode,
        resolution: {
          id: resolution.id,
          resolutionNumber: resolution.resolutionNumber,
          prefix: resolution.prefix,
          technicalKey: resolution.technicalKey,
          consecutive,
          documentNumber,
          validFrom: resolution.validFrom,
          validUntil: resolution.validUntil,
          fromNumber: resolution.fromNumber,
          toNumber: resolution.toNumber,
        },
      };
      // Intents prepared before their origin existed, or re-armed by an operator,
      // must be refused here: past this point the consecutive is spent.
      if (payload.countryCode === 'CO') {
        const discrepancy = resolveDianDiscrepancyResponse(adapterInput);
        if (!discrepancy.ok) {
          throw new FiscalIntentBlockedError('invalid_discrepancy_response', {
            reason: discrepancy.reason,
          });
        }
        const defect = findColombiaTotalsDefect(adapterInput);
        if (defect) {
          throw new FiscalIntentBlockedError(defect.reason, {
            message: defect.message,
            ...defect.details,
          });
        }
      }
      if (payload.countryCode === 'CL') {
        const buyerHasRut =
          !!adapterInput.buyer.taxId && adapterInput.buyer.taxId !== CONSUMIDOR_FINAL.taxId;
        const tipoDte = mapInternalKindToTipoDte(row.source, buyerHasRut);
        const allocation = allocateNextFolio(tx, { tenantId: row.tenantId, tipoDte });
        adapterInput.chileAllocation = {
          cafId: allocation.cafId,
          folio: allocation.folio,
          tipoDte: allocation.tipoDte,
          rutEmisor: allocation.rutEmisor,
          rawCafXml: allocation.rawCafXml,
          rangeRemaining: allocation.rangeRemaining,
        };
      }

      const fiscalDocumentId = nanoid();
      const placeholderCufe = `pending-${nanoid(40)}`;
      const now = new Date().toISOString();
      const buyer = adapterInput.buyer;
      tx.insert(fiscalDocuments)
        .values({
          id: fiscalDocumentId,
          tenantId: row.tenantId,
          source: row.source,
          sourceId: row.sourceId,
          kind: row.kind,
          resolutionId: resolution.id,
          consecutive,
          documentNumber,
          cufe: placeholderCufe,
          status: 'pending',
          customerId: originalDocument ? originalDocument.customerId : payload.buyerCustomerId,
          purchaseId: row.purchaseId ?? null,
          buyerTaxId: buyer.taxId,
          buyerTaxIdTypeCode: buyer.taxIdTypeCode,
          buyerName: buyer.name,
          buyerEmail: buyer.email,
          buyerAddress: buyer.address,
          buyerCity: buyer.city,
          buyerDepartment: buyer.department,
          buyerCountry: buyer.country,
          subtotal: payload.amounts.subtotal,
          taxAmount: payload.amounts.taxAmount,
          discountAmount: payload.amounts.discountAmount,
          totalAmount: payload.amounts.total,
          currencyCode: adapterInput.currencyCode,
          localeCode: adapterInput.localeCode,
          originalCufe: adapterInput.originalCufe ?? null,
          reasonCode: payload.adapterInput.reasonCode ?? null,
          providerId: payload.providerId,
          providerResponse: null,
          xmlRef: null,
          retries: 0,
          emittedByUserId: row.requestedByUserId,
          emittedAt: payload.requestedAt,
          updatedAt: now,
        })
        .run();

      for (const line of payload.lines) {
        const fiscalDocumentItemId = nanoid();
        tx.insert(fiscalDocumentItems)
          .values({ id: fiscalDocumentItemId, ...toDocumentItemValues(fiscalDocumentId, line) })
          .run();
        for (const component of getResolvedLineTaxComponents(line)) {
          tx.insert(fiscalDocumentItemTaxComponents)
            .values({
              id: nanoid(),
              ...toDocumentTaxComponentValues(row.tenantId, fiscalDocumentItemId, component),
              createdAt: now,
            })
            .run();
        }
      }

      advanceFiscalConsecutive(tx, {
        resolution,
        consecutive,
        tenantId: row.tenantId,
        siteId: payload.siteId,
        kind: row.kind,
        now,
      });

      tx.insert(fiscalOutbox)
        .values({
          id: nanoid(),
          tenantId: row.tenantId,
          status: 'queued',
          kind: 'emit',
          fiscalDocumentId,
          providerId: payload.providerId,
          cufe: null,
          payload: {
            countryCode: payload.countryCode,
            providerId: payload.providerId,
            fiscalDocumentId,
            adapterInput,
          },
          payloadVersion: 1,
          attempts: 0,
          nextRetryAt: null,
          lastError: null,
          priority: 0,
          claimToken: null,
          lockedAt: null,
          createdAt: now,
          updatedAt: now,
        })
        .run();

      const completed = tx
        .update(fiscalEmissionIntents)
        .set({
          status: 'materialized',
          fiscalDocumentId,
          claimToken: null,
          lockedAt: null,
          nextRetryAt: null,
          lastError: null,
          updatedAt: now,
        })
        .where(
          and(
            eq(fiscalEmissionIntents.id, row.id),
            eq(fiscalEmissionIntents.tenantId, row.tenantId),
            eq(fiscalEmissionIntents.status, 'materializing'),
            eq(fiscalEmissionIntents.claimToken, claimToken)
          )
        )
        .run();
      if (completed.changes !== 1) throw new Error('Fiscal intent claim was lost');

      return { id: fiscalDocumentId, cufe: placeholderCufe, documentNumber, status: 'pending' };
    },
    // Reserve the single SQLite writer before the first fiscal mutation.
    // This path reads the numbering resolution and then writes it, which is
    // exactly the read-to-write upgrade a deferred transaction can lose --
    // surfacing SQLITE_BUSY immediately, bypassing busy_timeout. Every other
    // critical writer in the codebase reserves it up front; the fiscal ones
    // did not.
    { behavior: 'immediate' }
  );
}

function retryDelayMs(attempts: number): number {
  return Math.min(MATERIALIZATION_RETRY_BASE_MS * 2 ** Math.max(0, attempts - 1), 60_000);
}

function safeMaterializationError(error: unknown): Record<string, unknown> {
  if (error instanceof FiscalIntentDependencyPendingError) {
    return {
      code: 'FISCAL_INTENT_DEPENDENCY_PENDING',
      reason: error.reason,
    };
  }
  return {
    code: 'FISCAL_INTENT_MATERIALIZATION_FAILED',
    message: error instanceof Error ? error.message.slice(0, 500) : 'Unknown materialization error',
  };
}

async function validateFrozenAdapterContract(
  db: DatabaseInstance,
  row: FiscalEmissionIntentRow
): Promise<void> {
  if (row.payloadVersion !== INTENT_PAYLOAD_VERSION || !isIntentPayloadV1(row.payload)) return;
  const payload = row.payload;
  const adapter = getFiscalAdapter(payload.countryCode);
  if (adapter.providerId !== payload.providerId) {
    throw new FiscalIntentBlockedError('fiscal_provider_changed', {
      expectedProviderId: payload.providerId,
    });
  }
  const liveTenantSettings = await readLiveTenantSettings(db, row.tenantId);
  if (payload.countryCode === 'CO') {
    const coSettings = readCoFiscalSettings(liveTenantSettings);
    const clockEval = evaluateCoClockSkew(coSettings);
    if (clockEval.state === 'blocked') {
      throw new FiscalIntentBlockedError(
        'clock_skew_exceeded',
        clockSkewBlockDetails(coSettings, clockEval)
      );
    }
  }
  const validation = await adapter.validateConfig({
    tenantId: row.tenantId,
    countryCode: payload.countryCode,
    settings: withLiveFiscalSecrets(payload.adapterInput.tenantSettings, liveTenantSettings) ?? {},
  });
  if (!validation.ok) {
    throw new FiscalIntentBlockedError('adapter_configuration_invalid', validation.issues);
  }
}

/** Claim and materialize one exact intent. Safe under concurrent worker ticks. */
export async function materializeFiscalEmissionIntent(args: {
  db: DatabaseInstance;
  tenantId: string;
  intentId: string;
  log: Pick<PuntovivoLogger, 'warn' | 'debug'>;
}): Promise<EmitFiscalDocumentResult | null> {
  const existing = await args.db
    .select()
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.id, args.intentId),
        eq(fiscalEmissionIntents.tenantId, args.tenantId)
      )
    )
    .get();
  if (!existing) return null;
  if (existing.status === 'materialized' && existing.fiscalDocumentId) {
    return readFiscalDocumentResult(args.db, args.tenantId, existing.fiscalDocumentId);
  }
  if (existing.status === 'blocked' || existing.status === 'dead_letter') return null;

  const now = new Date().toISOString();
  if (existing.status === 'retrying' && existing.nextRetryAt && existing.nextRetryAt > now) {
    return null;
  }
  const claimToken = nanoid();
  const claimed = await args.db
    .update(fiscalEmissionIntents)
    .set({ status: 'materializing', claimToken, lockedAt: now, updatedAt: now })
    .where(
      and(
        eq(fiscalEmissionIntents.id, existing.id),
        eq(fiscalEmissionIntents.tenantId, existing.tenantId),
        or(
          eq(fiscalEmissionIntents.status, 'queued'),
          eq(fiscalEmissionIntents.status, 'retrying')
        ),
        isNull(fiscalEmissionIntents.claimToken)
      )
    )
    .run();
  if (claimed.changes !== 1) return null;

  try {
    // A manual re-arm never substitutes live tenant configuration or a new
    // provider; only fiscal secrets, which are never frozen, are read live.
    // Validate the frozen contract before allocating a number.
    await validateFrozenAdapterContract(args.db, existing);
    return materializeClaimedIntent(args.db, existing, claimToken);
  } catch (error) {
    if (error instanceof FiscalIntentBlockedError) {
      const blockedAt = new Date().toISOString();
      await args.db
        .update(fiscalEmissionIntents)
        .set({
          status: 'blocked',
          nextRetryAt: null,
          lastError: blockedError(error.reason, error.details),
          claimToken: null,
          lockedAt: null,
          updatedAt: blockedAt,
        })
        .where(
          and(
            eq(fiscalEmissionIntents.id, existing.id),
            eq(fiscalEmissionIntents.tenantId, existing.tenantId),
            eq(fiscalEmissionIntents.status, 'materializing'),
            eq(fiscalEmissionIntents.claimToken, claimToken)
          )
        )
        .run();
      args.log.warn(
        {
          tenantId: existing.tenantId,
          intentId: existing.id,
          reason: error.reason,
        },
        'fiscal intent requires operator intervention'
      );
      return null;
    }
    // Waiting for the original document is not a transient execution failure.
    // Keep it visible and retry at a bounded pace without exhausting attempts.
    const dependencyPending = error instanceof FiscalIntentDependencyPendingError;
    const attempts = existing.attempts + (dependencyPending ? 0 : 1);
    const terminal = !dependencyPending && attempts >= MAX_MATERIALIZATION_ATTEMPTS;
    const failedAt = new Date().toISOString();
    await args.db
      .update(fiscalEmissionIntents)
      .set({
        status: terminal ? 'dead_letter' : 'retrying',
        attempts,
        nextRetryAt: terminal
          ? null
          : new Date(
              Date.now() + (dependencyPending ? 60_000 : retryDelayMs(attempts))
            ).toISOString(),
        lastError: safeMaterializationError(error),
        claimToken: null,
        lockedAt: null,
        updatedAt: failedAt,
      })
      .where(
        and(
          eq(fiscalEmissionIntents.id, existing.id),
          eq(fiscalEmissionIntents.tenantId, existing.tenantId),
          eq(fiscalEmissionIntents.status, 'materializing'),
          eq(fiscalEmissionIntents.claimToken, claimToken)
        )
      )
      .run();
    args.log.warn(
      { err: error, tenantId: existing.tenantId, intentId: existing.id, attempts },
      'fiscal intent materialization failed'
    );
    return null;
  }
}

const realignIntentsAfterClockStep = createClockStepRealigner(fiscalEmissionIntents);

/** Materialize the oldest eligible intent for a tenant, if any. */
export async function materializeNextFiscalEmissionIntent(args: {
  db: DatabaseInstance;
  tenantId: string;
  log: Pick<PuntovivoLogger, 'warn' | 'debug'>;
}): Promise<boolean> {
  const now = new Date().toISOString();
  realignIntentsAfterClockStep(args.db, now);
  const candidate = await args.db
    .select({ id: fiscalEmissionIntents.id })
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, args.tenantId),
        or(
          eq(fiscalEmissionIntents.status, 'queued'),
          and(
            eq(fiscalEmissionIntents.status, 'retrying'),
            or(
              isNull(fiscalEmissionIntents.nextRetryAt),
              lte(fiscalEmissionIntents.nextRetryAt, now)
            )
          )
        ),
        isNull(fiscalEmissionIntents.claimToken)
      )
    )
    .orderBy(fiscalEmissionIntents.createdAt)
    .get();
  if (!candidate) return false;
  await materializeFiscalEmissionIntent({ ...args, intentId: candidate.id });
  return true;
}

/** Reclaim a process that died while materializing a local intent. */
export async function sweepStaleFiscalIntentClaims(
  db: DatabaseInstance,
  cutoffIso: string
): Promise<void> {
  await db
    .update(fiscalEmissionIntents)
    .set({
      status: 'queued',
      claimToken: null,
      lockedAt: null,
      updatedAt: new Date().toISOString(),
    })
    .where(
      and(
        eq(fiscalEmissionIntents.status, 'materializing'),
        lte(fiscalEmissionIntents.lockedAt, cutoffIso)
      )
    );
}

/** Resolve the intent id created by a completed-sale transaction. */
export async function findSaleFiscalIntentId(
  db: DatabaseInstance,
  tenantId: string,
  saleId: string
): Promise<string | null> {
  const row = await db
    .select({ id: fiscalEmissionIntents.id })
    .from(fiscalEmissionIntents)
    .where(
      and(
        eq(fiscalEmissionIntents.tenantId, tenantId),
        eq(fiscalEmissionIntents.source, 'sale'),
        eq(fiscalEmissionIntents.sourceId, saleId),
        inArray(fiscalEmissionIntents.kind, SALE_DOCUMENT_KINDS)
      )
    )
    .get();
  return row?.id ?? null;
}
