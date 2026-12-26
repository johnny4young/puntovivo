import { describe, expect, it } from 'vitest';
import {
  assertFiscalTaxHeaderParity,
  sumTaxTotals,
  toAdapterLines,
  toDocumentItemValues,
  toFiscalLineUnitValues,
} from './tax-lines.js';
import type { ResolvedLine } from './types.js';

function line(taxKind: 'iva' | 'inc', taxAmount: number): ResolvedLine {
  return {
    lineNumber: 1,
    productId: 'product-1',
    productName: 'Product',
    productSku: 'SKU-1',
    unitStandardCode: 'H87',
    quantity: 1,
    unitPrice: 100,
    discountAmount: 0,
    taxRate: taxAmount,
    taxKind,
    taxAmount,
    lineTotal: 100 + taxAmount,
  };
}

describe('fiscal header tax parity', () => {
  it('rounds and reconciles IVA plus INC against the compatibility header', () => {
    const totals = sumTaxTotals([line('iva', 19.004), line('inc', 8.004)]);
    expect(totals).toEqual({ ivaAmount: 19, incAmount: 8 });
    expect(() => assertFiscalTaxHeaderParity(27, totals)).not.toThrow();
  });

  it('buckets IVA and INC from two frozen components on one line', () => {
    const mixed = line('iva', 27);
    mixed.taxRate = 27;
    mixed.taxComponents = [
      {
        componentKey: 'vat:iva',
        vatRateId: 'iva',
        taxKind: 'iva',
        taxRate: 19,
        taxableAmount: 100,
        taxAmount: 19,
        position: 0,
      },
      {
        componentKey: 'vat:inc',
        vatRateId: 'inc',
        taxKind: 'inc',
        taxRate: 8,
        taxableAmount: 100,
        taxAmount: 8,
        position: 1,
      },
    ];
    const totals = sumTaxTotals([mixed]);
    expect(totals).toEqual({ ivaAmount: 19, incAmount: 8 });
    expect(() => assertFiscalTaxHeaderParity(27, totals)).not.toThrow();
  });

  it('treats an empty component array as a legacy line instead of dropping its tax', () => {
    const legacy = line('inc', 8);
    legacy.taxComponents = [];
    expect(sumTaxTotals([legacy])).toEqual({ ivaAmount: 0, incAmount: 8 });
  });

  it('rejects a stale header instead of emitting inconsistent evidence', () => {
    try {
      assertFiscalTaxHeaderParity(19, { ivaAmount: 19, incAmount: 8 });
      throw new Error('Expected fiscal parity to fail');
    } catch (error) {
      expect((error as { cause?: { errorCode?: string } }).cause?.errorCode).toBe(
        'FISCAL_TAX_TOTAL_MISMATCH'
      );
    }
  });

  it('escala cantidad y precio unitario con unitFiscalFactor en toAdapterLines y toDocumentItemValues sin alterar totales', () => {
    const poundLine: ResolvedLine = {
      lineNumber: 1,
      productId: 'prod-carne',
      productName: 'Carne de res',
      productSku: 'CARNE-1',
      unitStandardCode: 'KGM',
      unitFiscalFactor: 0.5,
      quantity: 1.5,
      unitPrice: 15000,
      discountAmount: 2250,
      taxRate: 19,
      taxKind: 'iva',
      taxAmount: 3233.19,
      lineTotal: 20250,
    };

    expect(toFiscalLineUnitValues(poundLine)).toEqual({
      unitMeasureCode: 'KGM',
      quantity: 0.75,
      unitPrice: 30000,
    });

    const [adapterLine] = toAdapterLines([poundLine]);
    expect(adapterLine).toMatchObject({
      unitMeasureCode: 'KGM',
      quantity: 0.75,
      unitPrice: 30000,
      discountAmount: 2250,
      taxAmount: 3233.19,
      lineTotal: 20250,
    });

    const docItem = toDocumentItemValues('doc-1', poundLine);
    expect(docItem).toMatchObject({
      unitMeasureCode: 'KGM',
      quantity: 0.75,
      unitPrice: 30000,
      discountAmount: 2250,
      taxAmount: 3233.19,
      lineTotal: 20250,
    });
  });

  it('lanza FISCAL_LINE_QUANTITY_UNDERFLOW si la cantidad escalada se redondea a cero o el precio escalado queda inválido', () => {
    const tinyLine: ResolvedLine = {
      lineNumber: 1,
      productId: 'prod-tiny',
      productName: 'Especia',
      productSku: 'ESP-1',
      unitStandardCode: 'KGM',
      unitFiscalFactor: 0.0001,
      quantity: 0.001,
      unitPrice: 100,
      discountAmount: 0,
      taxRate: 0,
      taxKind: 'iva',
      taxAmount: 0,
      lineTotal: 0.1,
    };

    try {
      toFiscalLineUnitValues(tinyLine);
      throw new Error('Expected underflow to throw');
    } catch (error) {
      expect((error as { cause?: { errorCode?: string } }).cause?.errorCode).toBe(
        'FISCAL_LINE_QUANTITY_UNDERFLOW'
      );
    }

    const hugeFactorLine: ResolvedLine = {
      ...tinyLine,
      quantity: 1,
      unitFiscalFactor: 1e6,
      unitPrice: 1000,
      lineTotal: 1000,
    };
    try {
      toFiscalLineUnitValues(hugeFactorLine);
      throw new Error('Expected zeroed unitPrice to throw');
    } catch (error) {
      expect((error as { cause?: { errorCode?: string } }).cause?.errorCode).toBe(
        'FISCAL_LINE_QUANTITY_UNDERFLOW'
      );
    }
  });

  it('conserva precisión de 6 decimales en unitPrice del adaptador para factores periódicos y 2 decimales en fiscal_document_items', () => {
    const custom300gLine: ResolvedLine = {
      lineNumber: 1,
      productId: 'prod-300g',
      productName: 'Queso 300 g',
      productSku: 'Q300',
      unitStandardCode: 'KGM',
      unitFiscalFactor: 0.3,
      quantity: 1000,
      unitPrice: 1000,
      discountAmount: 0,
      taxRate: 0,
      taxKind: 'iva',
      taxAmount: 0,
      lineTotal: 1000000,
    };

    const fiscalUnit = toFiscalLineUnitValues(custom300gLine);
    expect(fiscalUnit).toEqual({
      unitMeasureCode: 'KGM',
      quantity: 300,
      unitPrice: 3333.333333,
    });
    expect(Math.abs(fiscalUnit.quantity * fiscalUnit.unitPrice - 1000000)).toBeLessThan(0.01);

    const [adapterLine] = toAdapterLines([custom300gLine]);
    expect(adapterLine?.unitPrice).toBe(3333.333333);

    const docItem = toDocumentItemValues('doc-1', custom300gLine);
    expect(docItem.unitPrice).toBe(3333.33);
  });
});
