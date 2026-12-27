/**
 * Country-neutral fiscal adapter contract.
 *
 * Every fiscal-document emitter implements this contract. The
 * Colombia currently uses a deterministic mock; Mexico and Chile emit
 * structurally valid draft XML. Certified authority integrations can
 * replace those adapters without changing the orchestration contract.
 *
 * Methods map 1:1 to DIAN-style lifecycle events:
 * - `validateConfig(input)` — pre-flight check: does the tenant
 *   carry every setting the pack needs (NIT for CO, RFC for MX,
 *   RUT for CL, certificate, resolution, environment)?
 * - `issue(input)` — emit a new document (DEE, FEV, NC, ND for CO;
 *   CFDI for MX; boleta/factura for CL).
 * - `voidDocument(...)` — cancel a previously issued document.
 * - `fetchStatus(cufe, context?)` — poll an in-flight document for acceptance.
 *
 * Capability flags let the orchestrator skip methods an adapter does
 * not implement yet (e.g. the Colombia mock reports
 * `supportsVoid=true` because it can compose a NC; Fase B adapters
 * will report whether the PT's fetch-status endpoint is online).
 *
 * @module services/fiscal/adapter
 */

import type {
  FiscalDocumentKind,
  FiscalDocumentSource,
  FiscalDocumentStatus,
} from '../../db/schema.js';
import type { FiscalEnvironment } from './cufe.js';
import type { TaxKind } from '../../db/schema.js';
import type { DianContingencyCause } from './packs/co/settings.js';
import type { DianClockSkewSample } from './packs/co/clock-skew.js';

/**
 * Official DIAN Anexo Técnico FE 1.9 (Res. 000165/2023) — Credit Note (`NC`,
 * TypeCode `91`) correction concepts for electronic invoices (`FEV`).
 */
export const DIAN_FEV_NC_CORRECTION_CONCEPTS = {
  '1': 'Devolución parcial de los bienes y/o no aceptación parcial del servicio',
  '2': 'Anulación de factura electrónica',
  '3': 'Rebaja o descuento parcial o total',
  '4': 'Ajuste de precio',
  '5': 'Descuento comercial por pronto pago',
  '6': 'Descuento comercial por volumen de ventas',
} as const;

/**
 * Official DIAN Anexo Técnico DEE POS 1.0 (Res. 000165/2023) — Adjustment Note
 * correction concepts (`NC` `94`, `ND` `93`) for POS equivalent documents (`DEE`).
 */
export const DIAN_DEE_NC_CORRECTION_CONCEPTS = {
  '1': 'Devolución parcial de los bienes y/o no aceptación parcial del servicio',
  '2': 'Anulación del documento equivalente electrónico',
  '3': 'Rebaja o descuento parcial o total',
  '4': 'Ajuste de precio',
  '5': 'Otros',
} as const;

/** Backwards-compatible alias for electronic-invoice Credit Note concepts. */
export const DIAN_NC_CORRECTION_CONCEPTS = DIAN_FEV_NC_CORRECTION_CONCEPTS;

/**
 * Official DIAN Anexo Técnico FE 1.9 — Debit Note (`ND`, TypeCode `92`)
 * correction concepts.
 */
export const DIAN_ND_CORRECTION_CONCEPTS = {
  '1': 'Intereses',
  '2': 'Gastos por cobrar',
  '3': 'Cambio del valor',
  '4': 'Otros',
} as const;

/**
 * Official DIAN Anexo Técnico Documento Soporte v1.1 (Res. 000167/2021) —
 * Adjustment Note (`NADS`, TypeCode `95`) correction concepts.
 */
export const DIAN_NADS_CORRECTION_CONCEPTS = {
  '1': 'Devolución parcial de los bienes y/o no aceptación parcial del servicio',
  '2': 'Anulación del documento soporte en adquisiciones efectuadas a sujetos no obligados a expedir factura de venta o documento equivalente',
  '3': 'Rebaja o descuento parcial o total',
  '4': 'Ajuste de precio',
  '5': 'Otros',
} as const;

export type DianFevNcCorrectionConceptCode = keyof typeof DIAN_FEV_NC_CORRECTION_CONCEPTS;
export type DianDeeNcCorrectionConceptCode = keyof typeof DIAN_DEE_NC_CORRECTION_CONCEPTS;
export type DianNadsCorrectionConceptCode = keyof typeof DIAN_NADS_CORRECTION_CONCEPTS;
export type DianNcCorrectionConceptCode =
  DianFevNcCorrectionConceptCode | DianDeeNcCorrectionConceptCode | DianNadsCorrectionConceptCode;
export type DianNdCorrectionConceptCode = keyof typeof DIAN_ND_CORRECTION_CONCEPTS;
export type DianCorrectionConceptCode = DianNcCorrectionConceptCode | DianNdCorrectionConceptCode;

export interface FiscalAdapterTaxComponent {
  componentKey: string;
  taxKind: TaxKind;
  taxRate: number;
  taxableAmount: number;
  taxAmount: number;
  taxCategoryCode: string;
  position: number;
}

/** Line on the fiscal document — already includes snapshots. */
export interface FiscalAdapterLine {
  lineNumber: number;
  productName: string;
  productSku: string | null;
  unitMeasureCode: string;
  quantity: number;
  unitPrice: number;
  discountAmount: number;
  taxRate: number;
  taxAmount: number;
  taxComponents?: FiscalAdapterTaxComponent[] | undefined;
  taxCategoryCode: string;
  lineTotal: number;
}

/** What the customer or supplier record states; a pack falls back to the id type when absent. */
export interface FiscalBuyerProfile {
  personType?: 'natural' | 'legal' | undefined;
  vatResponsible?: boolean | undefined;
  isNonResident?: boolean | undefined;
  postalCode?: string | null | undefined;
  municipalityCode?: string | null | undefined;
  departmentCode?: string | null | undefined;
  countryCode?: string | null | undefined;
}

/** Frozen buyer identity for the emission. */
export interface FiscalAdapterBuyer extends FiscalBuyerProfile {
  taxId: string;
  taxIdTypeCode: string;
  name: string;
  email: string | null;
  address: string | null;
  city: string | null;
  department: string | null;
  country: string | null;
}

/** Consecutive / resolution data the orchestrator already resolved. */
export interface FiscalAdapterResolution {
  id: string;
  resolutionNumber: string;
  prefix: string;
  /** DIAN technical key; only the FEV range carries one. */
  technicalKey: string | null;
  consecutive: number;
  documentNumber: string;
  validFrom?: string | undefined;
  validUntil?: string | undefined;
  fromNumber?: number | undefined;
  toNumber?: number | undefined;
}

/** Drawer that rang a sale. */
export interface FiscalPosRegister {
  registerName: string;
  cashierName: string | null;
  siteName: string | null;
}

/** Full input shape for `issue()`. */
export interface FiscalAdapterIssueInput {
  tenantId: string;
  source: FiscalDocumentSource;
  sourceId: string;
  kind: FiscalDocumentKind;
  /** `YYYY-MM-DD` in the tenant's timezone. */
  issueDate: string;
  /** `HH:mm:ssZZ` in the tenant's timezone. */
  issueTime: string;
  environment: FiscalEnvironment;
  issuerNit: string;
  /** Legal issuer name; Mexico writes it to `cfdi:Emisor.Nombre`. */
  // Explicit `| undefined` lets callers
  // pass `field: undefined` (typical when destructuring a parent ctx)
  // without violating `exactOptionalPropertyTypes`.
  issuerName?: string | undefined;
  currencyCode: string;
  localeCode: string;
  /**
   * Dominant sale tender from `sales.paymentMethod`. Country packs use
   * this to map to their fiscal payment catalog (MX c_FormaPago, etc.).
   */
  paymentMethod?: string | undefined;
  /** Every tender of the sale, credit included; absent on payloads frozen before it existed. */
  paymentMethods?: string[] | undefined;
  /**
   * `YYYY-MM-DD` agreed for the credit part, as the receivable has it; absent without a
   * credit term or on older payloads. `declaredDueDate` gives the date in the XML.
   */
  creditDueDate?: string | undefined;
  resolution: FiscalAdapterResolution;
  buyer: FiscalAdapterBuyer;
  /** Drawer that rang the sale; the Colombian POS document must name it and its cashier. */
  posRegister?: FiscalPosRegister | undefined;
  /** An earlier attempt may have arrived, so this one must not take another number. */
  submissionUnconfirmed?: boolean | undefined;
  /** An outage another document already proved: sign in contingency without trying the network. */
  knownOutage?:
    { cause: DianContingencyCause; reasonCode: string; startedAtIso: string } | undefined;
  /** Header totals — already computed by the orchestrator. */
  subtotal: number;
  ivaAmount: number;
  incAmount: number;
  icaAmount: number;
  discountAmount: number;
  /** Optional header-level tip charge (`cac:AllowanceCharge` with `ChargeIndicator=true`). */
  tipAmount?: number | undefined;
  /** Optional header-level service charge (`cac:AllowanceCharge` with `ChargeIndicator=true`). */
  serviceChargeAmount?: number | undefined;
  totalAmount: number;
  lines: FiscalAdapterLine[];
  /** Set when `source` is 'void' or 'return'. */
  originalCufe?: string | undefined;
  /** Kind of the sale document a note corrects; selects the note's DIAN type code. */
  originalKind?: FiscalDocumentKind | undefined;
  /** Number of the document a note corrects, for the note's billing reference. */
  originalDocumentNumber?: string | undefined;
  /** Issue date (`YYYY-MM-DD`) of the document a note corrects. */
  originalIssueDate?: string | undefined;
  /** The corrected document left under contingency type 03, so its code is a CUDE. */
  originalIsIssuerContingency?: boolean | undefined;
  /** Coded DIAN correction concept (`1`..`5` for NC, `1`..`4` for ND). */
  correctionConceptCode?: string | undefined;
  /** Human-readable correction description (falls back to official concept label when omitted). */
  correctionDescription?: string | undefined;
  /** Legacy free-text reason / country-specific reference reason (used by Chile DTE10). */
  reasonCode?: string | undefined;
  /**
   * Raw `tenants.settings` blob so country packs (MX, CL, ...) can
   * read their pack-specific settings (`fiscal.mx.*`, `fiscal.cl.*`)
   * without coupling the adapter to the DB. `ColombiaMockAdapter`
   * ignores it.
   */
  tenantSettings?: Record<string, unknown> | undefined;
  /** Optional per-call clock-skew telemetry callback bound to the active tenant. */
  onClockSkewMeasured?: ((sample: DianClockSkewSample) => void) | undefined;
  /**
   * Pre-allocated Chile CAF folio. The orchestrator
   * detects `adapter.countryCode === 'CL'`, runs the CAF allocator
   * inside its write transaction, and embeds the result here so the
   * `ChileSIIAdapter` can serialize the DTE without re-reading the
   * DB. The allocator's atomic cursor advance commits with the rest
   * of the orchestrator's work — if the orchestrator's tx rolls back
   * (dedup hit, downstream insert failure), the folio is NOT burned.
   *
   * Mexico + Colombia adapters ignore this field. The shape is
   * declared as a plain JSON-serializable record so it survives the
   * `fiscal_outbox.payload` round-trip; the actual `ChileFolioAllocation`
   * type lives in `services/fiscal/packs/cl/caf-allocator.ts`.
   */
  chileAllocation?:
    | {
        cafId: string;
        folio: number;
        tipoDte: string;
        rutEmisor: string;
        rawCafXml: string;
        rangeRemaining: number;
      }
    | undefined;
}

/** Result the orchestrator persists into `fiscal_documents`. */
export interface FiscalAdapterIssueResult {
  cufe: string;
  status: FiscalDocumentStatus;
  providerId: string;
  /** Provider-supplied response payload for observability. */
  providerResponse: Record<string, unknown> | null;
  /**
   * Raw XML or a provider storage reference. Non-certified packs may expose
   * an explicitly unsigned local draft; null means no XML evidence exists.
   */
  xmlRef: string | null;
}

export interface FiscalAdapterVoidInput {
  tenantId: string;
  cufe: string;
  reasonCode: string;
}

export interface FiscalAdapterCapabilities {
  supportsVoid: boolean;
  supportsDebitNote: boolean;
  supportsFetchStatus: boolean;
  /** `issue` reaches the authority. Without it there is no outage and no verdict to wait for. */
  transmits?: boolean;
}

/**
 * Fiscal pack maturity is orthogonal to a
 * document's lifecycle status. Tells the UI how real a pack's emission is:
 *   - `mock`      — computes a deterministic CUFE but NEVER signs or
 *                   transmits (Colombia today; the real Proveedor
 *                   Tecnologico integration remains unavailable).
 *   - `draft`     — emits structurally-valid but UNSIGNED, untransmitted
 *                   XML (Mexico CFDI / Chile DTE today; signing +
 *                   transmission remain unavailable).
 *   - `certified` — signs and transmits to the real tax authority. NO pack
 *                   ships this yet; reserved so a surface can read as
 *                   production-ready only when a pack genuinely is.
 * A non-`certified` pack must never be presented as production / accepted.
 */
export type FiscalAdapterMaturity = 'mock' | 'draft' | 'certified';

/**
 * `validateConfig` issue codes. Stable string union so
 * future packs can add new codes without breaking the rest of the
 * matrix. The web layer maps each to a localized hint.
 */
export type FiscalValidationIssueCode =
  | 'PACK_NOT_AVAILABLE'
  | 'MISSING_NIT'
  | 'MISSING_RFC'
  | 'MISSING_RUT'
  | 'MISSING_RESOLUTION'
  | 'MISSING_RANGE'
  | 'MISSING_SOFTWARE'
  | 'MISSING_CERTIFICATE'
  | 'MISSING_ORGANIZATION_TYPE'
  | 'MISSING_TAX_LEVEL_CODE'
  | 'MISSING_ISSUER_ADDRESS'
  | 'INVALID_ENVIRONMENT';

export interface FiscalAdapterValidationIssue {
  code: FiscalValidationIssueCode;
  /** Operator-facing message; localized at the web layer. */
  message: string;
  /** Tenant settings field path the admin must fix, e.g. `fiscal.co.nit`. */
  field: string;
}

export interface FiscalAdapterValidationResult {
  ok: boolean;
  issues: FiscalAdapterValidationIssue[];
}

export interface FiscalAdapterConfig {
  tenantId: string;
  /** ISO 3166-1 alpha-2 country code from `tenantLocaleSettings`. */
  countryCode: string;
  /** Pass-through of `tenants.settings` so the adapter can probe pack-specific fields. */
  settings: Record<string, unknown>;
}

/** What the provider recorded at issue time, so a status poll targets the right service. */
export interface FiscalStatusContext {
  environment?: FiscalEnvironment | undefined;
  providerResponse?: Record<string, unknown> | null | undefined;
  onClockSkewMeasured?: ((sample: DianClockSkewSample) => void) | undefined;
}

/**
 * Implement this interface to plug a new fiscal provider. The
 * orchestrator invokes methods inside the sale transaction, so every
 * implementation MUST be synchronous-friendly (can return `Promise`
 * but must not hold the tx open on network calls — use a queue for
 * real-PT round trips).
 */
export interface FiscalAdapter {
  readonly providerId: string;
  /** ISO 3166-1 alpha-2 country code this adapter serves. */
  readonly countryCode: string;
  readonly capabilities: FiscalAdapterCapabilities;
  /**
   * production-readiness truth marker (see
   * `FiscalAdapterMaturity`). The registry + UI use it to label demo /
   * draft packs honestly; nothing below `certified` may be shown as
   * production-ready, and unsupported countries never reach an adapter.
   */
  readonly maturity: FiscalAdapterMaturity;
  /**
   * Pre-flight readiness check. Adapters probe the settings emission
   * needs (NIT + DIAN software for CO, RFC, RUT, certificate,
   * resolution, environment) and report missing fields; a failure
   * leaves the intent `blocked` with those issues.
   */
  validateConfig(input: FiscalAdapterConfig): Promise<FiscalAdapterValidationResult>;
  issue(input: FiscalAdapterIssueInput): Promise<FiscalAdapterIssueResult>;
  voidDocument(input: FiscalAdapterVoidInput): Promise<FiscalAdapterIssueResult>;
  fetchStatus(cufe: string, context?: FiscalStatusContext): Promise<FiscalDocumentStatus>;

  /**
   * Optional: retransmit an already-signed contingency XML document once the
   * authority is reachable again, preserving the original signed XML and CUFE
   * instead of issuing a second document under an ordinary consecutive.
   */
  transmitSignedContingencyXml?(input: {
    signedXml: string;
    cufe: string;
    environment: FiscalEnvironment;
    kind: FiscalDocumentKind;
    issuerNit: string;
    consecutive: number;
    previousProviderResponse?: Record<string, unknown> | null | undefined;
    onClockSkewMeasured?: ((sample: DianClockSkewSample) => void) | undefined;
  }): Promise<FiscalAdapterIssueResult>;
}
