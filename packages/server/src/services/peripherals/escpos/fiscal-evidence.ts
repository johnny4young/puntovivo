/**
 * Shared fiscal evidence formatter for direct ESC/POS and template receipt rendering.
 */
import { dianIdentifierName } from '@puntovivo/shared/dian-identifier';
import type { FiscalDocumentKind } from '../../../db/schema.js';
import type { FiscalAdapterMaturity } from '../../fiscal/adapter.js';
import { safeScannerValue } from '../../receipt-renderer/scanner-urls.js';

export type FiscalEvidenceLanguage = 'es' | 'en';

export interface FiscalEvidenceInput {
  countryCode: string;
  kind: FiscalDocumentKind;
  contingencyType: string | null;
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

function fiscalAuthorityLabel(countryCode: string): string {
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

function fiscalAuthorityIdentifierLabel({
  countryCode,
  kind,
  contingencyType,
}: FiscalEvidenceInput): string {
  switch (countryCode.toUpperCase()) {
    case 'MX':
      return 'Folio fiscal UUID';
    case 'CL':
      return 'TED';
    default:
      return dianIdentifierName(kind, contingencyType);
  }
}

export function buildFiscalEvidence(
  input: FiscalEvidenceInput,
  language: FiscalEvidenceLanguage = 'es'
): ResolvedFiscalEvidence {
  const isCertified = input.maturity === 'certified';
  const authority = fiscalAuthorityLabel(input.countryCode);
  const identifierLabel = isCertified
    ? fiscalAuthorityIdentifierLabel(input)
    : language === 'es'
      ? 'Identificador fiscal local'
      : 'Local fiscal identifier';
  const trimmedIdentifier = input.identifier.trim();
  const identifierValue =
    trimmedIdentifier.length > 0 && !trimmedIdentifier.startsWith('pending-')
      ? trimmedIdentifier
      : null;
  const qrPayload = (isCertified && safeScannerValue(input.qrPayload ?? '').trim()) || null;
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
