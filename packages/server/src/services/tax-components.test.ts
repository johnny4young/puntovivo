import { describe, expect, it } from 'vitest';
import {
  assertTaxComponentsRepresentable,
  calculateTaxComponentSnapshots,
  legacyComponent,
  summarizeTaxComponents,
  type TaxComponentDefinition,
} from './tax-components.js';

const components: TaxComponentDefinition[] = [
  {
    componentKey: 'vat:iva-19',
    vatRateId: 'iva-19',
    taxKind: 'iva',
    taxRate: 19,
    position: 0,
  },
  {
    componentKey: 'vat:inc-8',
    vatRateId: 'inc-8',
    taxKind: 'inc',
    taxRate: 8,
    position: 1,
  },
];

describe('normalized tax components', () => {
  it('splits one inclusive line into frozen IVA and INC without changing the header', () => {
    const result = calculateTaxComponentSnapshots({
      components,
      unitPrice: 127,
      quantity: 1,
      discountPercent: 0,
      priceIncludesTax: true,
    });

    expect(result).toMatchObject({ lineBase: 100, lineTax: 27, lineTotal: 127 });
    expect(result.components).toEqual([
      expect.objectContaining({ taxKind: 'iva', taxableAmount: 100, taxAmount: 19 }),
      expect.objectContaining({ taxKind: 'inc', taxableAmount: 100, taxAmount: 8 }),
    ]);
    expect(result.components.reduce((sum, component) => sum + component.taxAmount, 0)).toBe(
      result.lineTax
    );
    expect(summarizeTaxComponents(result.components)).toMatchObject({
      taxKind: 'iva',
      taxRate: 27,
    });
  });

  it('keeps the same component amounts in exclusive mode and adds them to the base', () => {
    const result = calculateTaxComponentSnapshots({
      components,
      unitPrice: 100,
      quantity: 1,
      discountPercent: 0,
      priceIncludesTax: false,
    });
    expect(result).toMatchObject({ lineBase: 100, lineTax: 27, lineTotal: 127 });
  });

  it('builds one normalized component for a legacy summary', () => {
    expect(legacyComponent({ vatRateId: null, taxKind: 'iva', taxRate: 19 })).toEqual({
      componentKey: 'legacy:iva:19.000000',
      vatRateId: null,
      taxKind: 'iva',
      taxRate: 19,
      position: 0,
    });
  });

  it('allows mixed components for Colombia and rejects lossy MX/CL serialization', () => {
    expect(() => assertTaxComponentsRepresentable('CO', components)).not.toThrow();
    for (const countryCode of ['MX', 'CL']) {
      try {
        assertTaxComponentsRepresentable(countryCode, components);
        throw new Error('Expected country policy to reject the combination');
      } catch (error) {
        expect((error as { cause?: { errorCode?: string } }).cause?.errorCode).toBe(
          'TAX_COMPONENTS_UNREPRESENTABLE'
        );
      }
    }
  });

  it('rejects duplicates and more than four components', () => {
    expect(() => summarizeTaxComponents([...components, components[0]!])).toThrow();
    expect(() =>
      summarizeTaxComponents(
        Array.from({ length: 5 }, (_, position) => ({
          ...components[0]!,
          componentKey: `vat:${position}`,
          vatRateId: String(position),
          position,
        }))
      )
    ).toThrow();
  });

  it('distribuye remanentes negativos de 1 centavo sin generar componentes negativos en calculateTaxComponentSnapshots', () => {
    const tripleHalfPct: TaxComponentDefinition[] = [0, 1, 2].map(position => ({
      componentKey: `vat:iva-05-${position}`,
      vatRateId: `iva-05-${position}`,
      taxKind: 'iva',
      taxRate: 0.5,
      position,
    }));

    // 1.01 con 3x0.5% IVA => lineBase=1.00, lineTax=0.01; cada componente redondea a 0.01 (remanente -0.02).
    const baseline = calculateTaxComponentSnapshots({
      components: tripleHalfPct,
      unitPrice: 1.01,
      quantity: 1,
      discountPercent: 0,
      priceIncludesTax: true,
    });
    expect(baseline).toMatchObject({ lineBase: 1.0, lineTax: 0.01, lineTotal: 1.01 });
    expect(baseline.components.every(component => component.taxAmount >= 0)).toBe(true);
    expect(
      Number(
        baseline.components.reduce((sum, component) => sum + component.taxAmount, 0).toFixed(2)
      )
    ).toBe(0.01);

    // 10.10 con 90% de descuento => mismo lineTotal=1.01, lineTax=0.01, sin componentes negativos.
    const discounted90 = calculateTaxComponentSnapshots({
      components: tripleHalfPct,
      unitPrice: 10.1,
      quantity: 1,
      discountPercent: 90,
      priceIncludesTax: true,
    });
    expect(discounted90).toMatchObject({ lineBase: 1.0, lineTax: 0.01, lineTotal: 1.01 });
    expect(discounted90.components.every(component => component.taxAmount >= 0)).toBe(true);
    expect(
      Number(
        discounted90.components.reduce((sum, component) => sum + component.taxAmount, 0).toFixed(2)
      )
    ).toBe(0.01);
  });
});
