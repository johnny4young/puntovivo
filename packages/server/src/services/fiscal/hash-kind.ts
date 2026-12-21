import { dianIdentifierName, type FiscalHashKind } from '@puntovivo/shared/dian-identifier';

/** Providers whose documents carry a DIAN CUFE/CUDE/CUDS hash discriminator. */
export const COLOMBIA_HASH_KIND_PROVIDERS = new Set(['dian-co-direct', 'mock-co', 'mock']);

function extractContingencyType(providerResponse: unknown): string | null {
  if (
    !providerResponse ||
    typeof providerResponse !== 'object' ||
    Array.isArray(providerResponse)
  ) {
    return null;
  }
  const value = (providerResponse as Record<string, unknown>).contingencyType;
  return typeof value === 'string' && value.length > 0 ? value : null;
}

/**
 * Resolves the persisted `fiscal_documents.hash_kind` value for a fiscal row.
 * Returns `null` for non-Colombia providers (MX CFDI UUID / CL SII TED).
 */
export function resolveFiscalDocumentHashKind(args: {
  providerId: string;
  kind: string;
  providerResponse?: unknown;
}): FiscalHashKind | null {
  if (!COLOMBIA_HASH_KIND_PROVIDERS.has(args.providerId)) return null;
  return dianIdentifierName(args.kind, extractContingencyType(args.providerResponse));
}
