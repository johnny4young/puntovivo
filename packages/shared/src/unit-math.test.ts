import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { snapQuantityToStep } from './unit-math.ts';

describe('snapQuantityToStep', () => {
  it('ajusta pesos convertidos al paso fraccionario más cercano sin deriva flotante', () => {
    assert.equal(snapQuantityToStep(1000 / 453.59237, 0.001), 2.205);
    assert.equal(snapQuantityToStep(1000 / 500, 0.001), 2);
    assert.equal(snapQuantityToStep(500 / 300, 0.001), 1.667);
    assert.equal(snapQuantityToStep(125 / 500, 0.25), 0.25);
    assert.equal(snapQuantityToStep(0.0004, 0.001), 0);
  });

  it('conserva mayor precisión para pasos inferiores a 1e-6', () => {
    assert.equal(snapQuantityToStep(0.0000014, 0.0000005), 0.0000015);
  });
});
