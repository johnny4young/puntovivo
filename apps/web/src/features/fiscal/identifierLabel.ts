import { dianIdentifierName, type FiscalHashKind } from '@puntovivo/shared/dian-identifier';

/**
 * i18n key (in the `receipts` namespace) naming a certified fiscal
 * document's authority identifier. Prioritizes persisted `hashKind` when set.
 */
export function fiscalIdentifierLabelKey(
  countryCode: string,
  kind: string,
  contingencyType: string | null,
  hashKind?: FiscalHashKind | null
): string {
  switch (countryCode.toUpperCase()) {
    case 'MX':
      return 'receipts:fiscal.uuidLabel';
    case 'CL':
      return 'receipts:fiscal.tedLabel';
    default: {
      const resolved: FiscalHashKind = hashKind ?? dianIdentifierName(kind, contingencyType);
      switch (resolved) {
        case 'CUFE':
          return 'receipts:fiscal.cufeLabel';
        case 'CUDS':
          return 'receipts:fiscal.cudsLabel';
        case 'CUDE':
          return 'receipts:fiscal.cudeLabel';
      }
    }
  }
}
