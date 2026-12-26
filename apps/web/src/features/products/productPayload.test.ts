import { describe, expect, it } from 'vitest';

import { createDefaultValues } from './productForm.helpers';
import { buildProductPayload, shouldSendStock } from './productPayload';

describe('buildProductPayload', () => {
  it('omits derived stock from tracked product updates', async () => {
    const values = { ...createDefaultValues(), stock: 8, tracksLots: true };

    expect(await buildProductPayload(values, { includeStock: false })).not.toHaveProperty('stock');
    expect(await buildProductPayload(values)).toHaveProperty('stock', 8);
  });

  it('never sends stock for a service item, whatever includeStock says', async () => {
    const values = { ...createDefaultValues(), stock: 8, tracksStock: false };

    expect(await buildProductPayload(values)).not.toHaveProperty('stock');
    expect(await buildProductPayload(values, { includeStock: true })).not.toHaveProperty('stock');
    expect(await buildProductPayload(values)).toHaveProperty('tracksStock', false);
  });

  it('sends stock again once the item is back to physical', async () => {
    const values = { ...createDefaultValues(), stock: 8, tracksStock: true };

    expect(await buildProductPayload(values)).toHaveProperty('stock', 8);
    expect(await buildProductPayload(values)).toHaveProperty('tracksStock', true);
  });

  it('omits the optional unit assignment collection when no unit was selected', async () => {
    expect(await buildProductPayload(createDefaultValues())).not.toHaveProperty('unitAssignments');
  });

  it('carries a packaging barcode and collapses an empty one to null', async () => {
    const withCode = {
      ...createDefaultValues(),
      unitAssignments: [
        {
          unitId: 'unit-case',
          barcode: '  7701234567890  ',
          equivalence: 12,
          price: 12000,
          price2: 0,
          price3: 0,
          isBase: false,
        },
      ],
    };
    expect(await buildProductPayload(withCode)).toHaveProperty(
      'unitAssignments.0.barcode',
      '7701234567890'
    );

    const withoutCode = {
      ...createDefaultValues(),
      unitAssignments: [
        {
          unitId: 'unit-case',
          barcode: '',
          equivalence: 12,
          price: 12000,
          price2: 0,
          price3: 0,
          isBase: false,
        },
      ],
    };
    expect(await buildProductPayload(withoutCode)).toHaveProperty(
      'unitAssignments.0.barcode',
      null
    );
  });

  it('includes complete unit assignments', async () => {
    const values = {
      ...createDefaultValues(),
      unitAssignments: [
        {
          unitId: 'unit-each',
          barcode: '',
          equivalence: 1,
          price: 7000,
          price2: 6500,
          price3: 6000,
          isBase: true,
        },
      ],
    };

    expect(await buildProductPayload(values)).toHaveProperty('unitAssignments', [
      {
        unitId: 'unit-each',
        barcode: null,
        equivalence: 1,
        price: 7000,
        price2: 6500,
        price3: 6000,
        isBase: true,
      },
    ]);
  });

  it('serializes ordered normalized tax components only when selected', async () => {
    expect(await buildProductPayload(createDefaultValues())).not.toHaveProperty('taxComponents');

    const values = {
      ...createDefaultValues(),
      vatRateId: 'iva-19',
      taxRate: 19,
      taxComponentVatRateIds: ['iva-19', 'inc-8'],
    };
    expect(await buildProductPayload(values)).toHaveProperty('taxComponents', [
      { vatRateId: 'iva-19' },
      { vatRateId: 'inc-8' },
    ]);
  });

  it('normalizes the optional pharmacy profile without leaking blank strings', async () => {
    const values = createDefaultValues(true);
    values.pharmacy.activeIngredient = '  Acetaminophen  ';
    values.pharmacy.sanitaryRegistration = ' INVIMA 2026M-001 ';
    values.pharmacy.classification = 'prescription';
    values.pharmacy.requiresColdChain = true;

    expect(await buildProductPayload(values)).toHaveProperty('pharmacy', {
      activeIngredient: 'Acetaminophen',
      genericName: null,
      concentration: null,
      dosageForm: null,
      administrationRoute: null,
      presentation: null,
      dosesPerPack: null,
      cumCode: null,
      manufacturer: null,
      authorizationHolder: null,
      sanitaryRegistration: 'INVIMA 2026M-001',
      registrationExpiresAt: null,
      classification: 'prescription',
      storageConditions: null,
      requiresColdChain: true,
    });
  });

  it('removes the pharmacy profile explicitly when medicine management is disabled', async () => {
    expect(await buildProductPayload(createDefaultValues())).toHaveProperty('pharmacy', null);
  });
});

describe('shouldSendStock', () => {
  const physical = { ...createDefaultValues(), tracksStock: true, stock: 10 };

  it('always sends the opening stock of a new product', () => {
    expect(shouldSendStock(physical, null)).toBe(true);
  });

  it('leaves stock out of an edit that did not touch the field', () => {
    // A sale between opening the modal and saving must not be undone.
    expect(shouldSendStock(physical, { stock: 10 })).toBe(false);
  });

  it('sends stock when the operator changed it', () => {
    expect(shouldSendStock({ ...physical, stock: 12 }, { stock: 10 })).toBe(true);
  });

  it('never sends it for tracked or variant-parent products', () => {
    const changed = { ...physical, stock: 12 };
    expect(shouldSendStock({ ...changed, tracksLots: true }, { stock: 10 })).toBe(false);
    expect(shouldSendStock({ ...changed, tracksSerials: true }, { stock: 10 })).toBe(false);
    expect(shouldSendStock(changed, { stock: 10, catalogType: 'variant_parent' })).toBe(false);
  });

  it('envía zeroCostConfirmed solo cuando el costo normalizado es cero', async () => {
    const zeroConfirmed = { ...createDefaultValues(), cost: 0, zeroCostConfirmed: true } as never;
    expect(await buildProductPayload(zeroConfirmed)).toHaveProperty('zeroCostConfirmed', true);

    const positiveCost = { ...createDefaultValues(), cost: 500, zeroCostConfirmed: true } as never;
    expect(await buildProductPayload(positiveCost)).toHaveProperty('zeroCostConfirmed', false);
  });
});
