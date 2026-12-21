import { dianIdentifierName } from '@puntovivo/shared/dian-identifier';

/**
 * i18n key (in the `receipts` namespace) naming a certified fiscal
 * document's authority identifier.
 */
export function fiscalIdentifierLabelKey(
  countryCode: string,
  kind: string,
  contingencyType: string | null
): string {
  switch (countryCode.toUpperCase()) {
    case 'MX':
      return 'receipts:fiscal.uuidLabel';
    case 'CL':
      return 'receipts:fiscal.tedLabel';
    default:
      return dianIdentifierName(kind, contingencyType) === 'CUFE'
        ? 'receipts:fiscal.cufeLabel'
        : 'receipts:fiscal.cudeLabel';
  }
}
