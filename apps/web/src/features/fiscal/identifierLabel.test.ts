import { describe, expect, it } from 'vitest';
import { fiscalIdentifierLabelKey } from './identifierLabel';

describe('fiscalIdentifierLabelKey', () => {
  it('labels ordinary Colombian invoices as CUFE', () => {
    expect(fiscalIdentifierLabelKey('co', 'FEV', null)).toBe('receipts:fiscal.cufeLabel');
    expect(fiscalIdentifierLabelKey('CO', 'FEV', '04')).toBe('receipts:fiscal.cufeLabel');
  });

  it('labels Colombian equivalent documents, notes and type 03 contingency as CUDE', () => {
    for (const kind of ['DEE', 'NC', 'ND']) {
      expect(fiscalIdentifierLabelKey('CO', kind, null)).toBe('receipts:fiscal.cudeLabel');
    }
    expect(fiscalIdentifierLabelKey('CO', 'FEV', '03')).toBe('receipts:fiscal.cudeLabel');
  });

  it('prioritizes persisted hashKind when provided, including CUDS', () => {
    expect(fiscalIdentifierLabelKey('CO', 'FEV', null, 'CUDE')).toBe('receipts:fiscal.cudeLabel');
    expect(fiscalIdentifierLabelKey('CO', 'DEE', null, 'CUDS')).toBe('receipts:fiscal.cudsLabel');
    expect(fiscalIdentifierLabelKey('CO', 'FEV', null, 'CUFE')).toBe('receipts:fiscal.cufeLabel');
  });

  it('keeps Mexico and Chile labels', () => {
    expect(fiscalIdentifierLabelKey('MX', 'DEE', null)).toBe('receipts:fiscal.uuidLabel');
    expect(fiscalIdentifierLabelKey('CL', 'FEV', null)).toBe('receipts:fiscal.tedLabel');
  });
});
