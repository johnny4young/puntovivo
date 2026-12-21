import assert from 'node:assert/strict';
import test from 'node:test';
import { formatFiscalDocumentNumber } from './fiscal-numbering.ts';

test('Colombia formats fiscal document numbers without arbitrary zero padding', () => {
  assert.equal(formatFiscalDocumentNumber('FE', 1, 'CO'), 'FE1');
  assert.equal(formatFiscalDocumentNumber('SETP', 990000001, 'co'), 'SETP990000001');
  assert.equal(formatFiscalDocumentNumber('POS', 42, ' CO '), 'POS42');
});

test('non-Colombia packs preserve 10-digit zero-padded consecutive formatting', () => {
  assert.equal(formatFiscalDocumentNumber('F', 1, 'MX'), 'F0000000001');
  assert.equal(formatFiscalDocumentNumber('B', 42, 'CL'), 'B0000000042');
});
