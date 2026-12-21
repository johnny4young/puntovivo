/**
 * Formats a fiscal document number from its resolution prefix and consecutive.
 *
 * Colombia (DIAN Anexo Técnico 1.9) forbids arbitrary leading-zero padding in
 * `cbc:ID`, so CO documents concatenate prefix and consecutive verbatim
 * (`FE1`, `SETP990000001`). Other packs keep 10-digit zero padding.
 */
export function formatFiscalDocumentNumber(
  prefix: string,
  consecutive: number,
  countryCode: string
): string {
  if (countryCode.trim().toUpperCase() === 'CO') {
    return `${prefix}${consecutive}`;
  }
  return `${prefix}${consecutive.toString().padStart(10, '0')}`;
}
