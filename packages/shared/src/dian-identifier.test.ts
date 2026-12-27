import assert from 'node:assert/strict';
import test from 'node:test';
import { dianIdentifierName } from './dian-identifier.ts';

test('only an invoice outside the issuer contingency carries a CUFE', () => {
  assert.equal(dianIdentifierName('FEV', null), 'CUFE');
  assert.equal(dianIdentifierName('FEV', '04'), 'CUFE');
  assert.equal(dianIdentifierName('FEV', '03'), 'CUDE');
  for (const kind of ['DEE', 'NC', 'ND']) assert.equal(dianIdentifierName(kind, null), 'CUDE');
});

test('el documento soporte y su nota de ajuste llevan CUDS', () => {
  assert.equal(dianIdentifierName('DSE', null), 'CUDS');
  assert.equal(dianIdentifierName('NADS', null), 'CUDS');
  assert.equal(dianIdentifierName('DSE', '03'), 'CUDS');
});
