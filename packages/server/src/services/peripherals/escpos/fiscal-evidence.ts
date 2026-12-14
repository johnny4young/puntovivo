/**
 * Shared fiscal evidence formatter used by both direct ESC/POS printing
 * (`byte-builder.ts`) and template-based receipt rendering (`receipt-renderer`).
 *
 * Keeps identifier labels (CUFE/CUDE/UUID/TED vs local), QR payloads, and
 * authority verification legends consistent across every receipt output.
 *
 * @module services/peripherals/escpos/fiscal-evidence
 */
import type { FiscalDocumentKind } from '../../../db/schema.js';
import type { FiscalAdapterMaturity } from '../../fiscal/adapter.js';

export type FiscalEvidenceLanguage = 'es' | 'en';

export interface FiscalEvidenceInput {
  countryCode: string;
  kind: FiscalDocumentKind;
  maturity: FiscalAdapterMaturity;
  identifier: string;
  qrPayload?: string | null | undefined;
}

export interface ResolvedFiscalEvidence {
  authority: string;
  isCertified: boolean;
  identifierLabel: string;
  identifierValue: string | null;
  qrPayload: string | null;
  verificationLegend: string | null;
  nonCertifiedNotice: string | null;
}

export function fiscalAuthorityLabel(countryCode: string): string {
  switch (countryCode.toUpperCase()) {
    case 'CO':
      return 'DIAN';
    case 'MX':
      return 'SAT';
    case 'CL':
      return 'SII';
    default:
      return countryCode.toUpperCase();
  }
}

export function fiscalAuthorityIdentifierLabel(
  countryCode: string,
  kind: FiscalDocumentKind
): string {
  switch (countryCode.toUpperCase()) {
    case 'MX':
      return 'Folio fiscal UUID';
    case 'CL':
      return 'TED';
    default:
      // DIAN: only the sales invoice carries a CUFE; equivalent docs and notes use CUDE.
      return kind === 'FEV' ? 'CUFE' : 'CUDE';
  }
}

export function buildFiscalEvidence(
  input: FiscalEvidenceInput,
  language: FiscalEvidenceLanguage = 'es'
): ResolvedFiscalEvidence {
  const isCertified = input.maturity === 'certified';
  const authority = fiscalAuthorityLabel(input.countryCode);
  const identifierLabel = isCertified
    ? fiscalAuthorityIdentifierLabel(input.countryCode, input.kind)
    : language === 'es'
      ? 'Identificador fiscal local'
      : 'Local fiscal identifier';
  const trimmedIdentifier = input.identifier.trim();
  const identifierValue =
    trimmedIdentifier.length > 0 && !trimmedIdentifier.startsWith('pending-')
      ? trimmedIdentifier
      : null;
  const trimmedQr = input.qrPayload?.trim() ?? '';
  const qrPayload = isCertified && trimmedQr.length > 0 ? trimmedQr : null;
  const verificationLegend = qrPayload
    ? language === 'es'
      ? `Verifique en ${authority}`
      : `Verify with ${authority}`
    : null;

  let nonCertifiedNotice: string | null = null;
  if (!isCertified) {
    if (language === 'es') {
      nonCertifiedNotice =
        input.maturity === 'mock'
          ? `Solo demostración — este documento no se transmitió a ${authority} y no puede verificarse allí.`
          : `Borrador sin firma — este documento no se transmitió a ${authority} y no puede verificarse allí.`;
    } else {
      nonCertifiedNotice =
        input.maturity === 'mock'
          ? `Demo only — this document was not transmitted to ${authority} and cannot be verified there.`
          : `Unsigned draft — this document was not transmitted to ${authority} and cannot be verified there.`;
    }
  }

  return {
    authority,
    isCertified,
    identifierLabel,
    identifierValue,
    qrPayload,
    verificationLegend,
    nonCertifiedNotice,
  };
}
