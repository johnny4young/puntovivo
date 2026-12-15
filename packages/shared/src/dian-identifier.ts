/**
 * Name DIAN gives the code of a document. Only the sales invoice carries a
 * CUFE; a type 03 contingency invoice is hashed with the software PIN, so it
 * carries a CUDE like equivalent documents and notes.
 */
export function dianIdentifierName(
  kind: string | null | undefined,
  contingencyType: string | null | undefined
): 'CUFE' | 'CUDE' {
  return kind === 'FEV' && contingencyType !== '03' ? 'CUFE' : 'CUDE';
}
