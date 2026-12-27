import { describe, expect, it } from 'vitest';
import { fiscalIdentifierLabelKey } from './identifierLabel';

describe('fiscalIdentifierLabelKey', () => {
  it('keeps CUFE for the Colombian sales invoice only', () => {
    expect(fiscalIdentifierLabelKey('co', 'FEV', null)).toBe('receipts:fiscal.cufeLabel');
    expect(fiscalIdentifierLabelKey('CO', 'FEV', '04')).toBe('receipts:fiscal.cufeLabel');
    for (const kind of ['DEE', 'NC', 'ND']) {
      expect(fiscalIdentifierLabelKey('CO', kind, null)).toBe('receipts:fiscal.cudeLabel');
    }
  });

  it('names the type 03 contingency invoice by the CUDE it is signed with', () => {
    expect(fiscalIdentifierLabelKey('CO', 'FEV', '03')).toBe('receipts:fiscal.cudeLabel');
  });

  it('uses the Mexican and Chilean identifiers regardless of kind', () => {
    expect(fiscalIdentifierLabelKey('MX', 'DEE', null)).toBe('receipts:fiscal.uuidLabel');
    expect(fiscalIdentifierLabelKey('CL', 'FEV', null)).toBe('receipts:fiscal.tedLabel');
  });

  it('asigna CUDS al documento soporte y su nota de ajuste en Colombia', () => {
    expect(fiscalIdentifierLabelKey('CO', 'DSE', null)).toBe('receipts:fiscal.cudsLabel');
    expect(fiscalIdentifierLabelKey('CO', 'NADS', null)).toBe('receipts:fiscal.cudsLabel');
  });
});
