export const FISCAL_HASH_KINDS = ['CUFE', 'CUDE', 'CUDS'] as const;
export type FiscalHashKind = (typeof FISCAL_HASH_KINDS)[number];

/**
 * Name DIAN gives the code of a document. Sales invoices outside issuer
 * contingency carry a CUFE; support documents (DSE) carry a CUDS; type 03
 * contingency invoices, equivalent documents (DEE), and notes carry a CUDE.
 */
export function dianIdentifierName(
  kind: string | null | undefined,
  contingencyType: string | null | undefined
): FiscalHashKind {
  if (kind === 'DSE') return 'CUDS';
  return kind === 'FEV' && contingencyType !== '03' ? 'CUFE' : 'CUDE';
}
