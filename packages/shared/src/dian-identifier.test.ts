import assert from 'node:assert/strict';
import test from 'node:test';
import { FISCAL_HASH_KINDS, dianIdentifierName } from './dian-identifier.ts';

test('only an invoice outside the issuer contingency carries a CUFE', () => {
  assert.deepEqual(FISCAL_HASH_KINDS, ['CUFE', 'CUDE', 'CUDS']);
  assert.equal(dianIdentifierName('FEV', null), 'CUFE');
  assert.equal(dianIdentifierName('FEV', '04'), 'CUFE');
  assert.equal(dianIdentifierName('FEV', '03'), 'CUDE');
  assert.equal(dianIdentifierName('DSE', null), 'CUDS');
  for (const kind of ['DEE', 'NC', 'ND']) assert.equal(dianIdentifierName(kind, null), 'CUDE');
});
