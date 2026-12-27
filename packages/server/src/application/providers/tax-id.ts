/**
 * Provider tax ID normalization and canonical comparison.
 *
 * Strips trailing `-DV` ONLY when `taxIdTypeCode === '31'` (Colombian NIT),
 * while computing/validating the verification digit. Canonical comparison
 * lets migration, OCR, and XML matchers match legacy `900.123.456-7` rows
 * against normalized `900123456` rows.
 *
 * @module application/providers/tax-id
 */
import { throwServerError } from '../../lib/errorCodes.js';
import { computeNitVerificationDigit, validateNit } from '../../services/fiscal/packs/co/nit.js';

const DIAN_NIT_CODE = '31';

export interface NormalizedProviderTaxId {
  taxId: string | null | undefined;
  taxIdCheckDigit: string | null | undefined;
}

export function normalizeProviderTaxIdOnSave(input: {
  taxId?: string | null | undefined;
  taxIdTypeCode?: string | null | undefined;
  taxIdCheckDigit?: string | null | undefined;
}): NormalizedProviderTaxId {
  if (input.taxId === undefined) {
    return { taxId: undefined, taxIdCheckDigit: input.taxIdCheckDigit };
  }
  if (input.taxId === null) {
    return { taxId: null, taxIdCheckDigit: null };
  }
  const trimmed = input.taxId.trim();
  if (!trimmed) {
    return { taxId: null, taxIdCheckDigit: null };
  }

  if (input.taxIdTypeCode !== DIAN_NIT_CODE) {
    return {
      taxId: trimmed,
      taxIdCheckDigit:
        input.taxIdCheckDigit === undefined ? undefined : input.taxIdCheckDigit?.trim() || null,
    };
  }

  // Only for DIAN NIT ('31'): strip formatting and optional trailing -DV.
  const dvMatch = /^([\d.\s]+)-\s*(\d)$/.exec(trimmed);
  const rawBase = dvMatch ? dvMatch[1]! : trimmed;
  const embeddedDv = dvMatch ? dvMatch[2]! : null;
  const baseDigits = rawBase.replace(/\D/g, '');
  if (!baseDigits || baseDigits.length < 5 || baseDigits.length > 15) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
      message: 'Provider NIT must contain between 5 and 15 digits',
      details: { taxId: trimmed },
    });
  }

  const expectedDv = String(computeNitVerificationDigit(baseDigits));
  const explicitDv = input.taxIdCheckDigit?.trim() || embeddedDv;
  if (explicitDv && explicitDv !== expectedDv) {
    throwServerError({
      trpcCode: 'BAD_REQUEST',
      errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
      message: `Provider NIT verification digit mismatch (expected ${expectedDv})`,
      details: { taxId: baseDigits, suppliedDv: explicitDv, expectedDv },
    });
  }

  // Validate against DIAN NIT helper when within standard NIT length.
  if (baseDigits.length >= 6 && baseDigits.length <= 10) {
    const check = validateNit(`${baseDigits}-${expectedDv}`);
    if (!check.valid) {
      throwServerError({
        trpcCode: 'BAD_REQUEST',
        errorCode: 'PURCHASE_PROVIDER_TAX_ID_INVALID',
        message: 'Provider NIT is invalid',
        details: { taxId: baseDigits },
      });
    }
  }

  return {
    taxId: baseDigits,
    taxIdCheckDigit: expectedDv,
  };
}

/**
 * Canonical form for comparing two provider tax IDs across legacy rows
 * (`900.123.456-7`) and normalized rows (`900123456`).
 */
export function canonicalProviderTaxId(
  value: string | null | undefined,
  taxIdTypeCode?: string | null
): string {
  const trimmed = (value ?? '').trim();
  if (!trimmed) return '';
  const shouldStripDv =
    taxIdTypeCode === DIAN_NIT_CODE || (!taxIdTypeCode && /^[\d.\s]{5,15}-\s*\d$/.test(trimmed));
  const base = shouldStripDv ? trimmed.replace(/\s*-\s*\d$/, '') : trimmed;
  return base.replace(/[.\s-]/g, '').toLowerCase();
}
