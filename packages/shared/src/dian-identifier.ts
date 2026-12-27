/**
 * Name DIAN gives the code of a document. Support documents and their
 * adjustment notes carry a CUDS; only the sales invoice outside issuer
 * contingency carries a CUFE; equivalent documents, sales notes and type 03
 * contingency invoices carry a CUDE.
 */
export function dianIdentifierName(
  kind: string | null | undefined,
  contingencyType: string | null | undefined
): 'CUFE' | 'CUDE' | 'CUDS' {
  if (kind === 'DSE' || kind === 'NADS') return 'CUDS';
  return kind === 'FEV' && contingencyType !== '03' ? 'CUFE' : 'CUDE';
}
