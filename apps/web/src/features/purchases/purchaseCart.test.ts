import { describe, expect, it } from 'vitest';
import { createMockProduct } from '@/test/utils';
import type { ProductSearchSelection } from '@/types';
import {
  buildPurchaseCartItem,
  buildPurchaseCartItemsFromSupplierXml,
  getPurchaseCartSummary,
  hasCompletePurchaseSerials,
  updatePurchaseCartSerialNumbers,
} from './purchaseCart';

function serializedSelection(): ProductSearchSelection {
  return {
    product: createMockProduct({ tracksSerials: true, stock: 0 }),
    unit: {
      id: 'assignment-1',
      unitId: 'unit-1',
      unitName: 'Unit',
      unitAbbreviation: 'EA',
      equivalence: 1,
      price: 100,
      isBase: true,
    },
    price: 100,
  };
}

describe('serialized purchase cart', () => {
  it('derives received quantity from normalized exact identities', () => {
    const initial = buildPurchaseCartItem(serializedSelection());
    const updated = updatePurchaseCartSerialNumbers(initial, ' sn-001\nＳＮ－００２ ');

    expect(updated.quantity).toBe(2);
    expect(updated.serialNumbers).toContain('ＳＮ－００２');
    expect(hasCompletePurchaseSerials([updated])).toBe(true);
  });

  it('keeps finalize blocked until a serialized line has at least one identity', () => {
    expect(hasCompletePurchaseSerials([buildPurchaseCartItem(serializedSelection())])).toBe(false);
  });

  it('keeps finalize blocked when normalized serial identities are duplicated', () => {
    const item = updatePurchaseCartSerialNumbers(
      buildPurchaseCartItem(serializedSelection()),
      'sn-001\nＳＮ－００１'
    );

    expect(item.quantity).toBe(1);
    expect(hasCompletePurchaseSerials([item])).toBe(false);
  });

  it('derives selected-unit quantity from physical serial count', () => {
    const selection = serializedSelection();
    const initial = buildPurchaseCartItem({
      ...selection,
      unit: { ...selection.unit, equivalence: 2 },
    });
    const updated = updatePurchaseCartSerialNumbers(initial, 'SN-001\nSN-002');

    expect(updated.quantity).toBe(1);
    expect(updated.quantity * updated.unitEquivalence).toBe(2);
  });
});

describe('carrito de compras desde XML de proveedor', () => {
  it('conserva equivalencia, lotes y series, y mantiene totales exactos cuando un SKU se repite con precios distintos', () => {
    const items = buildPurchaseCartItemsFromSupplierXml([
      {
        lineNumber: 1,
        quantity: 2,
        netUnitPrice: 10000,
        matchedProduct: {
          id: 'prod-lot',
          name: 'Leche UHT',
          sku: 'LEC-1',
          tracksLots: true,
          tracksSerials: false,
        },
        matchedUnit: { id: 'unit-box', name: 'Caja x12', abbreviation: 'BX12', equivalence: 12 },
      },
      {
        lineNumber: 2,
        quantity: 3,
        netUnitPrice: 10000,
        matchedProduct: {
          id: 'prod-lot',
          name: 'Leche UHT',
          sku: 'LEC-1',
          tracksLots: true,
          tracksSerials: false,
        },
        matchedUnit: { id: 'unit-box', name: 'Caja x12', abbreviation: 'BX12', equivalence: 12 },
      },
      {
        lineNumber: 3,
        quantity: 1,
        netUnitPrice: 15000,
        matchedProduct: {
          id: 'prod-lot',
          name: 'Leche UHT',
          sku: 'LEC-1',
          tracksLots: true,
          tracksSerials: false,
        },
        matchedUnit: { id: 'unit-box', name: 'Caja x12', abbreviation: 'BX12', equivalence: 12 },
      },
      {
        lineNumber: 4,
        quantity: 1,
        netUnitPrice: 500000,
        matchedProduct: {
          id: 'prod-serial',
          name: 'Impresora Térmica',
          sku: 'IMP-1',
          tracksLots: false,
          tracksSerials: true,
        },
        matchedUnit: { id: 'unit-ea', name: 'Unidad', abbreviation: 'UND', equivalence: 1 },
      },
    ]);

    expect(items).toHaveLength(3);
    expect(items[0]).toMatchObject({
      key: 'prod-lot:unit-box',
      quantity: 5,
      costPerUnit: 10000,
      unitEquivalence: 12,
      tracksLots: true,
      tracksSerials: false,
    });
    expect(items[1]).toMatchObject({
      key: 'prod-lot:unit-box#2',
      quantity: 1,
      costPerUnit: 15000,
      unitEquivalence: 12,
      tracksLots: true,
    });
    expect(items[2]).toMatchObject({
      key: 'prod-serial:unit-ea',
      tracksSerials: true,
      tracksLots: false,
    });

    const summary = getPurchaseCartSummary(items);
    expect(summary.total).toBe(5 * 10000 + 1 * 15000 + 500000);
    expect(summary.normalizedUnits).toBe(6 * 12 + 1);
  });

  it('redondea cantidades decimales al combinar líneas repetidas para evitar deriva IEEE-754', () => {
    const items = buildPurchaseCartItemsFromSupplierXml([
      {
        lineNumber: 1,
        quantity: 0.1,
        netUnitPrice: 2000,
        matchedProduct: {
          id: 'prod-kg',
          name: 'Harina',
          sku: 'HAR-1',
          tracksLots: false,
          tracksSerials: false,
        },
        matchedUnit: { id: 'unit-kg', name: 'Kilogramo', abbreviation: 'kg', equivalence: 1 },
      },
      {
        lineNumber: 2,
        quantity: 0.2,
        netUnitPrice: 2000,
        matchedProduct: {
          id: 'prod-kg',
          name: 'Harina',
          sku: 'HAR-1',
          tracksLots: false,
          tracksSerials: false,
        },
        matchedUnit: { id: 'unit-kg', name: 'Kilogramo', abbreviation: 'kg', equivalence: 1 },
      },
    ]);

    expect(items).toHaveLength(1);
    expect(items[0]?.quantity).toBe(0.3);
  });
});
