import { formatFiscalDocumentNumber } from '@puntovivo/shared/fiscal-numbering';

/** Number the server prints for a Colombian numbering resolution. */
export function numberingDocumentNumber(prefix: string, consecutive: number): string {
  return formatFiscalDocumentNumber(prefix, consecutive, 'CO');
}
