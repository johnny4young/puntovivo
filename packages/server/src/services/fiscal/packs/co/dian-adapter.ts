/**
 * Direct Colombia DIAN software-propio adapter (FE 1.9 + DEE POS 1.0 + NC/ND + Contingencia 03/04/08).
 *
 * Signs UBL 2.1 XML via XAdES-EPES and submits through WS-Security SOAP 1.2 (`SendBillSync`,
 * `SendTestSetAsync`, `GetStatus`). Keeps `maturity = 'draft'` until live `vpfe-hab`
 * certification evidence is verified.
 *
 * @module services/fiscal/packs/co/dian-adapter
 */

import { createPrivateKey, X509Certificate } from 'node:crypto';
import { formatFiscalDocumentNumber } from '@puntovivo/shared/fiscal-numbering';
import type { FiscalDocumentStatus } from '../../../../db/schema.js';
import { roundMoney } from '../../../../lib/money.js';
import type {
  FiscalAdapter,
  FiscalAdapterCapabilities,
  FiscalAdapterConfig,
  FiscalAdapterIssueInput,
  FiscalAdapterIssueResult,
  FiscalAdapterValidationIssue,
  FiscalAdapterValidationResult,
  FiscalAdapterVoidInput,
  FiscalStatusContext,
} from '../../adapter.js';
import { computeCude } from '../../cude.js';
import { computeCuds } from '../../cuds.js';
import { computeCufe, type DianDocumentHashFields, type FiscalEnvironment } from '../../cufe.js';
import { FiscalProviderError } from '../../errors.js';
import { resolveFiscalIssuerTaxId } from '../../issuer-context.js';
import { splitIssueTimestamp } from '../../orchestrator/helpers.js';
import {
  DianSoapClient,
  type DianSoapCredentials,
  type DianSoapResponse,
} from './dian-soap-client.js';
import {
  clockSkewBlockDetails,
  evaluateCoClockSkew,
  type DianClockSkewSample,
} from './clock-skew.js';
import { validateNit } from './nit.js';
import {
  readCoFiscalSettings,
  validateCoEmissionConfig,
  validateCoIssuerProfile,
  type CoFiscalSettings,
  type DianContingencyCause,
  type DianContingencyTypeCode,
} from './settings.js';
import {
  buildColombiaUbl21DraftXml,
  colombiaTaxSchemeTotals,
  resolveDianDiscrepancyResponse,
  validateColombiaMonetaryTotals,
} from './ubl21-xml.js';
import { inspectX509Certificate, signDianUblXml } from './xades-signer.js';

function certificateMatchesKey(credentials: DianSoapCredentials): boolean {
  try {
    return new X509Certificate(credentials.certificatePem).checkPrivateKey(
      createPrivateKey(credentials.privateKeyPem)
    );
  } catch {
    return false;
  }
}

export const COLOMBIA_DIAN_DIRECT_PROVIDER_ID = 'dian-co-direct';
export const DIAN_CONTINGENCY_WINDOW_MS = 48 * 60 * 60 * 1000;
const NIT_ID_TYPE_CODE = '31';

export interface DianContingencyDeadline {
  deadlineAtIso: string | null;
  deadlineBasis: 'service_restored' | 'contingency_started';
}

/**
 * Per DIAN Res. 000165/2023 Art. 31 / Anexo Técnico FE 1.9, the 48-hour
 * transmission deadline runs from the moment the technical inconvenience is
 * overcome (`serviceRestoredAtIso`). Before restoration is recorded, we expose
 * a provisional 48-hour window anchored to `startedAtIso`. Invalid timestamps
 * never silently drift to `Date.now()`.
 */
export function computeDianContingencyDeadline(
  startedAtIso: string,
  serviceRestoredAtIso?: string | null
): DianContingencyDeadline {
  const restoredMs = serviceRestoredAtIso ? Date.parse(serviceRestoredAtIso) : Number.NaN;
  if (Number.isFinite(restoredMs)) {
    return {
      deadlineAtIso: new Date(restoredMs + DIAN_CONTINGENCY_WINDOW_MS).toISOString(),
      deadlineBasis: 'service_restored',
    };
  }
  const startedMs = Date.parse(startedAtIso);
  return {
    deadlineAtIso: Number.isFinite(startedMs)
      ? new Date(startedMs + DIAN_CONTINGENCY_WINDOW_MS).toISOString()
      : null,
    deadlineBasis: 'contingency_started',
  };
}

/** DIAN defines no contingency for notes: they wait and leave under their own number. */
function contingencyTypeFor(
  kind: FiscalAdapterIssueInput['kind'],
  cause: DianContingencyCause
): DianContingencyTypeCode | null {
  if (cause === 'issuer_outage') return kind === 'FEV' ? '03' : null;
  if (kind === 'FEV') return '04';
  return kind === 'DEE' ? '08' : null;
}

/** The connection was never opened, so DIAN cannot hold the document. */
function neverReachedDian(error: unknown): boolean {
  const cause = error instanceof Error ? (error.cause as { code?: unknown } | undefined) : null;
  const text = `${error instanceof Error ? error.message : ''} ${String(cause?.code ?? '')}`;
  return /ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ENETUNREACH|EHOSTUNREACH|ENETDOWN/.test(text);
}

/** DIAN rule 90: the number was already received, so an earlier attempt got through. */
function wasAlreadyReceived(response: DianSoapResponse): boolean {
  return !response.isValid && response.errorMessages.some(text => /\bRegla:\s*90\b/i.test(text));
}

export interface ColombiaDianAdapterOptions {
  /** Certificate + RSA private key PEM material (supplied from secret store or test fixture). */
  credentials?: DianSoapCredentials | undefined;
  /** DIAN habilitación TestSetId; when provided in environment '2', uses SendTestSetAsync. */
  testSetId?: string | undefined;
  /** Override SOAP endpoint URL (used by mock SOAP integration tests). */
  endpointOverride?: string | undefined;
  /** HTTP timeout in ms (default 20_000). */
  timeoutMs?: number | undefined;
  /** Custom fetch implementation for tests. */
  fetchImpl?: typeof fetch | undefined;
  /**
   * How to surface a transient DIAN/network outage:
   * - 'contingency' (default): signs the document with its DIAN contingency type
   * - 'throw': throws recoverable FiscalProviderError('PROVIDER_5XX') for outbox retry
   */
  outageBehavior?: 'contingency' | 'throw' | undefined;
  /** Clock override for deterministic tests. */
  now?: (() => Date) | undefined;
}

const CAPABILITIES: FiscalAdapterCapabilities = {
  supportsVoid: false,
  supportsDebitNote: true,
  supportsFetchStatus: true,
  transmits: true,
};

function normalizeBuyerId(taxIdTypeCode: string, taxId: string): string {
  const base = taxIdTypeCode === NIT_ID_TYPE_CODE ? taxId.trim().replace(/\s*-\s*\d$/, '') : taxId;
  return base.replace(/[.\s-]/g, '');
}

function xmlFileNameFor(
  kind: FiscalAdapterIssueInput['kind'],
  consecutive: number,
  issuerNit: string,
  issueDate?: string
): string {
  const nitPadded = issuerNit.replace(/\D/g, '').padStart(10, '0');
  if (kind === 'DSE' || kind === 'NADS') {
    const prefix = kind === 'DSE' ? 'ds' : 'nas';
    const yy = (issueDate ?? '').slice(2, 4).replace(/\D/g, '').padStart(2, '0');
    const seqHex = Math.max(0, consecutive).toString(16).padStart(8, '0');
    return `${prefix}${nitPadded}000${yy}${seqHex}.xml`;
  }
  const prefixMap = { FEV: 'fv', DEE: 'de', NC: 'nc', ND: 'nd' } as const;
  const seqPadded = String(consecutive).padStart(8, '0');
  return `${prefixMap[kind]}${nitPadded}${seqPadded}.xml`;
}

function isTransientHttpStatus(status: number): boolean {
  return status === 408 || status === 429 || status >= 500;
}

type TransportOutcome =
  | { kind: 'ok' }
  | {
      kind: 'outage';
      reasonCode: string;
      detail: string;
    }
  | { kind: 'error'; error: FiscalProviderError };

/** Separate a DIAN outage from a request DIAN refused at the transport or SOAP layer. */
function classifyTransport(response: DianSoapResponse): TransportOutcome {
  const fault = response.fault;
  if (fault) {
    const code = fault.code.split(':').pop() ?? fault.code;
    const detail = `${fault.code}${fault.subcode ? `/${fault.subcode}` : ''}: ${fault.reason}`;
    if (code === 'Receiver' || code === 'Server') {
      return {
        kind: 'outage',
        reasonCode: 'DIAN_SOAP_RECEIVER_FAULT',
        detail,
      };
    }
    const securityFault = /security|authenticat|token|signature/i.test(
      `${fault.subcode ?? ''} ${fault.reason}`
    );
    return {
      kind: 'error',
      error: new FiscalProviderError(securityFault ? 'AUTH_FAILED' : 'MALFORMED_REQUEST', {
        message: `DIAN SOAP fault ${detail}`,
        providerCode: fault.subcode ?? code,
        details: { httpStatus: response.httpStatus, faultCode: fault.code },
      }),
    };
  }
  if (response.httpStatus === 401 || response.httpStatus === 403) {
    return {
      kind: 'error',
      error: new FiscalProviderError('AUTH_FAILED', {
        message: `DIAN refused the client credentials (HTTP ${response.httpStatus})`,
        providerCode: `HTTP_${response.httpStatus}`,
        details: { httpStatus: response.httpStatus },
      }),
    };
  }
  if (isTransientHttpStatus(response.httpStatus)) {
    return {
      kind: 'outage',
      reasonCode: `DIAN_HTTP_${response.httpStatus}`,
      detail: `DIAN HTTP ${response.httpStatus}`,
    };
  }
  if (response.httpStatus >= 400) {
    return {
      kind: 'error',
      error: new FiscalProviderError('PROVIDER_4XX', {
        message: `DIAN HTTP ${response.httpStatus}`,
        providerCode: `HTTP_${response.httpStatus}`,
        details: { httpStatus: response.httpStatus },
      }),
    };
  }
  return { kind: 'ok' };
}

function statusFromResponse(response: DianSoapResponse): FiscalDocumentStatus {
  if (response.isValid) return 'accepted';
  if (response.statusCode === '99' || response.errorMessages.length > 0) return 'rejected';
  return 'sent';
}

function rejectionError(response: DianSoapResponse): FiscalProviderError {
  return new FiscalProviderError('PROVIDER_REJECTED', {
    message:
      response.errorMessages.join('; ') ||
      response.statusMessage ||
      response.statusDescription ||
      'DIAN rejected document',
    providerCode: response.statusCode ?? 'DIAN_REJECTED',
    details: { httpStatus: response.httpStatus, errorMessages: response.errorMessages },
  });
}

function readEnvironment(value: unknown): FiscalEnvironment | null {
  return value === '1' || value === '2' ? value : null;
}

const TAX_SCHEME_HEADER: ReadonlyArray<[string, 'ivaAmount' | 'incAmount' | 'icaAmount']> = [
  ['01', 'ivaAmount'],
  ['04', 'incAmount'],
  ['03', 'icaAmount'],
];

/** The XML TaxTotal per scheme must equal the header amounts hashed into the CUFE. */
function assertTaxSchemesMatchHashedTotals(input: FiscalAdapterIssueInput): void {
  const xmlTotals = colombiaTaxSchemeTotals(input);
  for (const [schemeCode, field] of TAX_SCHEME_HEADER) {
    const xmlTotal = xmlTotals.get(schemeCode) ?? 0;
    if (xmlTotal !== roundMoney(input[field])) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: `DIAN tax scheme ${schemeCode} totals ${xmlTotal} but the CUFE hashes ${input[field]}`,
        providerCode: 'TAX_TOTAL_MISMATCH',
        details: { schemeCode, xmlTotal, hashedTotal: input[field] },
      });
    }
  }
}

/** The XML LegalMonetaryTotal PayableAmount must equal the CUFE/CUDE ValTot (`input.totalAmount`). */
function assertLegalMonetaryTotalsMatchTotalAmount(input: FiscalAdapterIssueInput): void {
  const result = validateColombiaMonetaryTotals(input);
  if (!result.ok) {
    throw new FiscalProviderError('MALFORMED_REQUEST', {
      message: result.message,
      providerCode: 'MONETARY_TOTAL_MISMATCH',
      details: result.details,
    });
  }
}

export class ColombiaDianAdapter implements FiscalAdapter {
  readonly providerId = COLOMBIA_DIAN_DIRECT_PROVIDER_ID;
  readonly countryCode = 'CO';
  readonly capabilities = CAPABILITIES;
  // Stays 'draft' until live vpfe-hab certification evidence is verified.
  readonly maturity = 'draft' as const;

  private readonly now: () => Date;

  constructor(private readonly options: ColombiaDianAdapterOptions = {}) {
    this.now = options.now ?? (() => new Date());
  }

  async validateConfig(input: FiscalAdapterConfig): Promise<FiscalAdapterValidationResult> {
    const base = validateCoEmissionConfig(readCoFiscalSettings(input.settings));
    const issues: FiscalAdapterValidationIssue[] = [...base.issues];

    if (!this.options.credentials?.certificatePem || !this.options.credentials?.privateKeyPem) {
      issues.push({
        code: 'MISSING_CERTIFICATE',
        message: 'DIAN X.509 signing certificate or private key is missing',
        field: 'fiscal.co.certificate',
      });
    } else {
      try {
        const summary = inspectX509Certificate(this.options.credentials.certificatePem, this.now());
        if (!summary.valid) {
          issues.push({
            code: 'MISSING_CERTIFICATE',
            message: summary.expired
              ? 'DIAN X.509 signing certificate is expired'
              : 'DIAN X.509 signing certificate is not yet valid',
            field: 'fiscal.co.certificate',
          });
        }
      } catch {
        issues.push({
          code: 'MISSING_CERTIFICATE',
          message: 'DIAN X.509 signing certificate is malformed',
          field: 'fiscal.co.certificate',
        });
      }
      if (!certificateMatchesKey(this.options.credentials)) {
        issues.push({
          code: 'MISSING_CERTIFICATE',
          message: 'DIAN private key does not match the signing certificate',
          field: 'fiscal.co.certificate',
        });
      }
    }

    return { ok: issues.length === 0, issues };
  }

  async issue(input: FiscalAdapterIssueInput): Promise<FiscalAdapterIssueResult> {
    const credentials = this.options.credentials;
    if (!credentials?.certificatePem || !credentials?.privateKeyPem) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN X.509 signing credentials are not configured',
        providerCode: 'MISSING_CERTIFICATE',
      });
    }

    const settings = readCoFiscalSettings(input.tenantSettings);
    const environment: FiscalEnvironment = input.environment ?? '2';
    const issuerNit = resolveFiscalIssuerTaxId('CO', input.tenantSettings, input.issuerNit);
    const buyerIdNumber = normalizeBuyerId(input.buyer.taxIdTypeCode, input.buyer.taxId);
    const fields: DianDocumentHashFields = {
      documentNumber: input.resolution.documentNumber,
      issueDate: input.issueDate,
      issueTime: input.issueTime,
      subtotal: input.subtotal,
      ivaAmount: input.ivaAmount,
      incAmount: input.incAmount,
      icaAmount: input.icaAmount,
      totalAmount: input.totalAmount,
      issuerNit,
      buyerIdNumber,
      environment,
    };

    if (!settings.softwareId || !settings.softwarePin) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN software ID or PIN is missing',
        providerCode: 'MISSING_SOFTWARE',
      });
    }
    // Recoverable: the document already has its number, and the profile can still be completed.
    if (environment === '1') {
      const profileCheck = validateCoIssuerProfile(settings);
      if (!profileCheck.ok) {
        throw new FiscalProviderError('UNKNOWN', {
          message: `Incomplete DIAN issuer fiscal profile for production: ${profileCheck.issues.map(i => i.code).join(', ')}`,
          providerCode: 'INCOMPLETE_ISSUER_FISCAL_PROFILE',
          details: { issues: profileCheck.issues },
        });
      }
    }
    if (
      (input.kind === 'DSE' || input.kind === 'NADS') &&
      (roundMoney(input.incAmount) !== 0 || roundMoney(input.icaAmount) !== 0)
    ) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN DSE/NADS supports only tax scheme 01 (IVA); INC and ICA must be zero',
        providerCode: 'DSE_UNSUPPORTED_TAX',
        details: { incAmount: input.incAmount, icaAmount: input.icaAmount },
      });
    }
    if (
      (input.kind === 'NC' || input.kind === 'ND' || input.kind === 'NADS') &&
      (!input.originalCufe || !input.originalDocumentNumber)
    ) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN note is missing the CUFE or number of the document it corrects',
        providerCode: 'MISSING_BILLING_REFERENCE',
      });
    }
    if (input.kind === 'NC' || input.kind === 'ND' || input.kind === 'NADS') {
      const discrepancy = resolveDianDiscrepancyResponse(input);
      if (!discrepancy.ok) {
        throw new FiscalProviderError('MALFORMED_REQUEST', {
          message: discrepancy.reason,
          providerCode: 'INVALID_DISCREPANCY_RESPONSE',
        });
      }
    }

    let cufe: string;
    if (input.kind === 'DSE' || input.kind === 'NADS') {
      cufe = computeCuds({
        documentNumber: input.resolution.documentNumber,
        issueDate: input.issueDate,
        issueTime: input.issueTime,
        subtotal: input.subtotal,
        ivaAmount: input.ivaAmount,
        totalAmount: input.totalAmount,
        supplierIdNumber: buyerIdNumber,
        acquirerNit: issuerNit,
        softwarePin: settings.softwarePin,
        environment,
      });
    } else if (input.kind === 'FEV') {
      if (!input.resolution.technicalKey) {
        throw new FiscalProviderError('MALFORMED_REQUEST', {
          message: 'DIAN technical key is missing',
          providerCode: 'MISSING_TECHNICAL_KEY',
        });
      }
      cufe = computeCufe({ ...fields, technicalKey: input.resolution.technicalKey });
    } else {
      cufe = computeCude({ ...fields, softwarePin: settings.softwarePin });
    }

    const normalizedInput: FiscalAdapterIssueInput = {
      ...input,
      environment,
      issuerNit,
      buyer: { ...input.buyer, taxId: buyerIdNumber },
    };

    assertTaxSchemesMatchHashedTotals(normalizedInput);

    assertLegalMonetaryTotalsMatchTotalAmount(normalizedInput);

    // Defense-in-depth: refuse to sign if live telemetry already shows clock skew over threshold.
    const clockEval = evaluateCoClockSkew(settings, this.now().getTime());
    if (clockEval.state === 'blocked') {
      throw new FiscalProviderError('UNKNOWN', {
        message: 'Local clock skew exceeds DIAN threshold; synchronize system clock before signing',
        providerCode: 'FISCAL_CLOCK_SKEW_EXCEEDED',
        details: clockSkewBlockDetails(settings, clockEval),
      });
    }

    // A declared outage signs the contingency document without waiting for a SOAP timeout.
    if (settings.dianOutageDeclared) {
      return this.handleTransientOutage(normalizedInput, cufe, credentials, settings, {
        cause: 'dian_outage',
        reasonCode: 'DIAN_OUTAGE_DECLARED',
        detail: 'DIAN service outage declared by administrator',
        startedAtIso: settings.dianOutageStartedAt ?? undefined,
      });
    }

    if (input.knownOutage) {
      return this.handleTransientOutage(normalizedInput, cufe, credentials, settings, {
        ...input.knownOutage,
        detail: 'Outage already confirmed by another document',
      });
    }

    const signingInstant = this.now();
    const bogotaSigning = splitIssueTimestamp(signingInstant, 'America/Bogota');
    const signingTimeIso =
      input.kind === 'DSE'
        ? `${bogotaSigning.issueDate}T${bogotaSigning.issueTime}`
        : signingInstant.toISOString();
    const unsignedXml = buildColombiaUbl21DraftXml(normalizedInput, cufe, {
      mode: 'dian',
      ...(input.kind === 'DSE' ? { dsePeriodDate: bogotaSigning.issueDate } : {}),
    });
    const signed = signDianUblXml({
      xml: unsignedXml,
      certificatePem: credentials.certificatePem,
      privateKeyPem: credentials.privateKeyPem,
      signingTimeIso,
    });

    const client = this.createClient(environment, credentials, input.onClockSkewMeasured);
    const fileName = xmlFileNameFor(
      input.kind,
      input.resolution.consecutive,
      issuerNit,
      input.issueDate
    );
    const useTestSet = environment === '2' && Boolean(this.options.testSetId);

    let response: DianSoapResponse;
    try {
      response = useTestSet
        ? await client.sendTestSetAsync(fileName, signed.signedXml, this.options.testSetId!)
        : await client.sendBillSync(fileName, signed.signedXml);
    } catch (error) {
      const detail = error instanceof Error ? error.message : 'Issuer network connectivity error';
      // A timeout can land after DIAN processed the document: ask before re-signing it as contingency.
      if (!useTestSet) {
        const settled = await this.settleUnconfirmedSubmission(
          client,
          cufe,
          environment,
          signed.signedXml,
          { certificateFingerprintSha256: signed.certificateFingerprintSha256 }
        );
        if (settled.kind === 'settled') return settled.result;
        if (settled.kind === 'dian_outage') {
          return this.handleTransientOutage(normalizedInput, cufe, credentials, settings, {
            cause: 'dian_outage',
            reasonCode: settled.reasonCode,
            detail: settled.detail,
          });
        }
      }
      // Type 03 takes a new number: only safe when DIAN cannot already hold this sale.
      if (input.submissionUnconfirmed || !neverReachedDian(error)) {
        throw new FiscalProviderError('PROVIDER_5XX', {
          message: detail,
          providerCode: 'SUBMISSION_UNCONFIRMED',
        });
      }
      return this.handleTransientOutage(normalizedInput, cufe, credentials, settings, {
        cause: 'issuer_outage',
        reasonCode: 'ISSUER_NETWORK_UNAVAILABLE',
        detail,
      });
    }

    const transport = classifyTransport(response);
    if (transport.kind === 'outage') {
      return this.handleTransientOutage(normalizedInput, cufe, credentials, settings, {
        cause: 'dian_outage',
        reasonCode: transport.reasonCode,
        detail: transport.detail,
      });
    }
    if (transport.kind === 'error') throw transport.error;

    const baseResponse = {
      transport: 'dian-soap-1.2',
      environment,
      signed: true,
      transmitted: true,
      certified: false,
      statusCode: response.statusCode,
      statusDescription: response.statusDescription,
      certificateFingerprintSha256: signed.certificateFingerprintSha256,
    };

    if (useTestSet && response.zipKey) {
      return {
        cufe,
        status: 'sent',
        providerId: this.providerId,
        providerResponse: { ...baseResponse, action: 'SendTestSetAsync', zipKey: response.zipKey },
        xmlRef: signed.signedXml,
      };
    }

    if (response.isValid) {
      return {
        cufe,
        status: 'accepted',
        providerId: this.providerId,
        providerResponse: {
          ...baseResponse,
          action: 'SendBillSync',
          statusMessage: response.statusMessage,
        },
        xmlRef: signed.signedXml,
      };
    }

    if (wasAlreadyReceived(response)) {
      return this.confirmReceivedDocument(client, cufe, environment, signed.signedXml, {
        certificateFingerprintSha256: signed.certificateFingerprintSha256,
      });
    }
    throw rejectionError(response);
  }

  async voidDocument(_input: FiscalAdapterVoidInput): Promise<FiscalAdapterIssueResult> {
    // Voiding goes through a signed nota credito, not a transmitted cancellation.
    throw new FiscalProviderError('MALFORMED_REQUEST', {
      message: 'DIAN direct adapter cannot void; issue a credit note instead',
      providerCode: 'VOID_NOT_SUPPORTED',
    });
  }

  async fetchStatus(
    cufe: string,
    context: FiscalStatusContext = {}
  ): Promise<FiscalDocumentStatus> {
    const credentials = this.options.credentials;
    if (!credentials?.certificatePem || !credentials?.privateKeyPem) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN X.509 signing credentials are not configured',
        providerCode: 'MISSING_CERTIFICATE',
      });
    }
    const environment =
      readEnvironment(context.environment) ??
      readEnvironment(context.providerResponse?.environment);
    if (!environment) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN environment of the document is unknown',
        providerCode: 'MISSING_ENVIRONMENT',
      });
    }
    const zipKey = context.providerResponse?.zipKey;
    const client = this.createClient(environment, credentials, context.onClockSkewMeasured);
    let response: DianSoapResponse;
    try {
      response =
        typeof zipKey === 'string' && zipKey
          ? await client.getStatusZip(zipKey)
          : await client.getStatus(cufe);
    } catch (error) {
      throw new FiscalProviderError('PROVIDER_5XX', {
        message: error instanceof Error ? error.message : 'DIAN status lookup failed',
        providerCode: 'DIAN_STATUS_UNREACHABLE',
        details: neverReachedDian(error) ? { contingencyCause: 'issuer_outage' } : null,
      });
    }
    const transport = classifyTransport(response);
    if (transport.kind === 'outage') {
      throw new FiscalProviderError('PROVIDER_5XX', {
        message: `DIAN status lookup unavailable: ${transport.detail}`,
        providerCode: transport.reasonCode,
        details: { httpStatus: response.httpStatus, contingencyCause: 'dian_outage' },
      });
    }
    if (transport.kind === 'error') throw transport.error;
    return statusFromResponse(response);
  }

  /**
   * Retransmit an already-signed contingency XML document once DIAN is
   * reachable again, preserving the original signed XML, CUFE, and numbering.
   */
  async transmitSignedContingencyXml(input: {
    signedXml: string;
    cufe: string;
    environment: FiscalEnvironment;
    kind: FiscalAdapterIssueInput['kind'];
    issuerNit: string;
    consecutive: number;
    previousProviderResponse?: Record<string, unknown> | null | undefined;
    onClockSkewMeasured?: ((sample: DianClockSkewSample) => void) | undefined;
  }): Promise<FiscalAdapterIssueResult> {
    const credentials = this.options.credentials;
    if (!credentials?.certificatePem || !credentials?.privateKeyPem) {
      throw new FiscalProviderError('MALFORMED_REQUEST', {
        message: 'DIAN X.509 signing credentials are not configured',
        providerCode: 'MISSING_CERTIFICATE',
      });
    }
    const client = this.createClient(input.environment, credentials, input.onClockSkewMeasured);
    const nit = validateNit(input.issuerNit);
    const fileName = xmlFileNameFor(
      input.kind,
      input.consecutive,
      nit.valid ? nit.nit : input.issuerNit
    );
    const useTestSet = input.environment === '2' && Boolean(this.options.testSetId);

    const prev = input.previousProviderResponse ?? {};
    let response: DianSoapResponse;
    try {
      response = useTestSet
        ? await client.sendTestSetAsync(fileName, input.signedXml, this.options.testSetId!)
        : await client.sendBillSync(fileName, input.signedXml);
    } catch (error) {
      if (!useTestSet) {
        const settled = await this.settleUnconfirmedSubmission(
          client,
          input.cufe,
          input.environment,
          input.signedXml,
          prev
        );
        if (settled.kind === 'settled') return settled.result;
        if (settled.kind === 'dian_outage') {
          throw new FiscalProviderError('PROVIDER_5XX', {
            message: `DIAN unavailable during contingency retransmission: ${settled.detail}`,
            providerCode: settled.reasonCode,
            details: { contingencyCause: 'dian_outage' },
          });
        }
      }
      const offline = neverReachedDian(error);
      throw new FiscalProviderError('PROVIDER_5XX', {
        message: error instanceof Error ? error.message : 'Contingency retransmission failed',
        providerCode: offline ? 'ISSUER_NETWORK_UNAVAILABLE' : 'SUBMISSION_UNCONFIRMED',
        details: offline ? { contingencyCause: 'issuer_outage' } : null,
      });
    }
    const transport = classifyTransport(response);
    if (transport.kind === 'outage') {
      throw new FiscalProviderError('PROVIDER_5XX', {
        message: `DIAN unavailable during contingency retransmission: ${transport.detail}`,
        providerCode: transport.reasonCode,
        details: { httpStatus: response.httpStatus, contingencyCause: 'dian_outage' },
      });
    }
    if (transport.kind === 'error') throw transport.error;
    if (wasAlreadyReceived(response)) {
      return this.confirmReceivedDocument(
        client,
        input.cufe,
        input.environment,
        input.signedXml,
        prev
      );
    }

    const baseResponse = {
      ...prev,
      transport: 'dian-soap-1.2',
      environment: input.environment,
      signed: true,
      transmitted: true,
      retransmittedFromContingency: true,
      certified: false,
      statusCode: response.statusCode,
      statusDescription: response.statusDescription,
    };

    if (useTestSet && response.zipKey) {
      return {
        cufe: input.cufe,
        status: 'sent',
        providerId: this.providerId,
        providerResponse: { ...baseResponse, action: 'SendTestSetAsync', zipKey: response.zipKey },
        xmlRef: input.signedXml,
      };
    }

    if (response.isValid) {
      return {
        cufe: input.cufe,
        status: 'accepted',
        providerId: this.providerId,
        providerResponse: {
          ...baseResponse,
          action: 'SendBillSync',
          statusMessage: response.statusMessage,
        },
        xmlRef: input.signedXml,
      };
    }

    throw rejectionError(response);
  }

  /** Resolve a submission whose response never arrived, distinguishing a confirmed DIAN outage. */
  private async settleUnconfirmedSubmission(
    client: DianSoapClient,
    cufe: string,
    environment: FiscalEnvironment,
    signedXml: string,
    evidence: Record<string, unknown>
  ): Promise<
    | { kind: 'settled'; result: FiscalAdapterIssueResult }
    | { kind: 'dian_outage'; reasonCode: string; detail: string }
    | { kind: 'unresolved' }
  > {
    let response: DianSoapResponse;
    try {
      response = await client.getStatus(cufe);
    } catch {
      return { kind: 'unresolved' };
    }
    const transport = classifyTransport(response);
    if (transport.kind === 'outage') {
      return { kind: 'dian_outage', reasonCode: transport.reasonCode, detail: transport.detail };
    }
    if (transport.kind !== 'ok') return { kind: 'unresolved' };
    const status = statusFromResponse(response);
    if (status === 'rejected') throw rejectionError(response);
    if (status !== 'accepted') return { kind: 'unresolved' };
    return {
      kind: 'settled',
      result: {
        cufe,
        status: 'accepted',
        providerId: this.providerId,
        providerResponse: {
          ...evidence,
          transport: 'dian-soap-1.2',
          environment,
          action: 'GetStatus',
          signed: true,
          transmitted: true,
          certified: false,
          confirmedAfterTimeout: true,
          statusCode: response.statusCode,
          statusDescription: response.statusDescription,
        },
        xmlRef: signedXml,
      },
    };
  }

  /** Ask DIAN for the outcome of a number it already holds; a retry asks again if it is unknown. */
  private async confirmReceivedDocument(
    client: DianSoapClient,
    cufe: string,
    environment: FiscalEnvironment,
    signedXml: string,
    evidence: Record<string, unknown>
  ): Promise<FiscalAdapterIssueResult> {
    const settled = await this.settleUnconfirmedSubmission(
      client,
      cufe,
      environment,
      signedXml,
      evidence
    );
    if (settled.kind === 'settled') return settled.result;
    throw new FiscalProviderError('PROVIDER_5XX', {
      message: 'DIAN already received the document but did not confirm its status',
      providerCode: 'DIAN_STATUS_UNCONFIRMED',
    });
  }

  private createClient(
    environment: FiscalEnvironment,
    credentials: DianSoapCredentials,
    onClockSkewMeasured?: (sample: DianClockSkewSample) => void
  ): DianSoapClient {
    return new DianSoapClient({
      environment,
      credentials,
      endpointOverride: this.options.endpointOverride,
      timeoutMs: this.options.timeoutMs,
      fetchImpl: this.options.fetchImpl,
      now: this.now,
      onClockSkewMeasured,
    });
  }

  /** Take the next number of the authorized contingency range; null when there is none left. */
  private takeContingencyNumber(
    input: FiscalAdapterIssueInput,
    settings: CoFiscalSettings
  ): { input: FiscalAdapterIssueInput; cufe: string } | null {
    const {
      contingencyResolutionNumber: resolutionNumber,
      contingencyPrefix: prefix,
      contingencyRangeFrom: from,
      contingencyRangeTo: to,
      contingencyCurrentNumber: current,
    } = settings;
    if (!resolutionNumber || !prefix || from === null || to === null) return null;
    const consecutive = Math.max(from, (current ?? 0) + 1);
    if (consecutive > to) return null;

    const documentNumber = formatFiscalDocumentNumber(prefix, consecutive, 'CO');
    return {
      input: {
        ...input,
        resolution: {
          ...input.resolution,
          resolutionNumber,
          prefix,
          consecutive,
          documentNumber,
          technicalKey: null,
        },
      },
      cufe: computeCude({
        documentNumber,
        issueDate: input.issueDate,
        issueTime: input.issueTime,
        subtotal: input.subtotal,
        ivaAmount: input.ivaAmount,
        incAmount: input.incAmount,
        icaAmount: input.icaAmount,
        totalAmount: input.totalAmount,
        issuerNit: input.issuerNit,
        buyerIdNumber: input.buyer.taxId,
        environment: input.environment,
        softwarePin: settings.softwarePin ?? '',
      }),
    };
  }

  private handleTransientOutage(
    input: FiscalAdapterIssueInput,
    cufe: string,
    credentials: DianSoapCredentials,
    settings: CoFiscalSettings,
    outage: {
      cause: DianContingencyCause;
      reasonCode: string;
      detail: string;
      startedAtIso?: string | undefined;
    }
  ): FiscalAdapterIssueResult {
    const nowIso = this.now().toISOString();
    const startedAtIso = outage.startedAtIso ?? nowIso;
    const typeCode = contingencyTypeFor(input.kind, outage.cause);
    const numbered =
      typeCode === '03' ? this.takeContingencyNumber(input, settings) : { input, cufe };

    // Without a contingency that DIAN would accept, the document keeps its number and is retried.
    if (!typeCode || !numbered || this.options.outageBehavior === 'throw') {
      throw new FiscalProviderError('PROVIDER_5XX', {
        message: `DIAN unreachable: ${outage.detail}`,
        providerCode: typeCode && numbered ? `CONTINGENCY_${typeCode}` : outage.reasonCode,
        details: { contingencyCause: outage.cause, startedAtIso },
      });
    }
    const { deadlineAtIso, deadlineBasis } = computeDianContingencyDeadline(startedAtIso);

    const contingencyXml = buildColombiaUbl21DraftXml(numbered.input, numbered.cufe, {
      mode: 'dian',
      // The signed legal document carries a stable code, never raw transport text.
      contingency: { typeCode, cause: outage.cause, reason: outage.reasonCode },
    });
    const signedContingency = signDianUblXml({
      xml: contingencyXml,
      certificatePem: credentials.certificatePem,
      privateKeyPem: credentials.privateKeyPem,
      signingTimeIso: nowIso,
    });

    return {
      cufe: numbered.cufe,
      status: 'contingency',
      providerId: this.providerId,
      providerResponse: {
        transport: 'dian-soap-1.2',
        signed: true,
        transmitted: false,
        certified: false,
        environment: input.environment,
        contingencyType: typeCode,
        contingencyCause: outage.cause,
        contingencyReason: outage.reasonCode,
        contingencyDetail: outage.detail,
        contingencyStartedAt: startedAtIso,
        serviceRestoredAt: null,
        contingencyDeadlineAt: deadlineAtIso,
        contingencyDeadlineBasis: deadlineBasis,
        ...(typeCode === '03'
          ? {
              contingencyDocumentNumber: numbered.input.resolution.documentNumber,
              contingencyConsecutive: numbered.input.resolution.consecutive,
              contingencyResolutionNumber: numbered.input.resolution.resolutionNumber,
            }
          : {}),
        certificateFingerprintSha256: signedContingency.certificateFingerprintSha256,
      },
      xmlRef: signedContingency.signedXml,
    };
  }
}
