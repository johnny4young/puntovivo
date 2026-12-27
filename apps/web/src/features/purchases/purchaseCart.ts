import { roundQuantity } from '@puntovivo/shared/unit-math';
import { roundMoney } from '@/lib/money';
import type { ProductSearchSelection } from '@/types';
import {
  getSerializedQuantity,
  hasDuplicateSerialNumbers,
  parseSerialNumbers,
} from '@/features/inventory/serialNumbers';

export interface PurchaseCartItem {
  key: string;
  productId: string;
  productName: string;
  productSku: string;
  unitId: string;
  unitName: string;
  unitEquivalence: number;
  quantity: number;
  costPerUnit: number;
  currentStock: number;
  tracksLots: boolean;
  tracksSerials: boolean;
  serialNumbers: string;
}

export interface PurchaseCartSummary {
  itemCount: number;
  normalizedUnits: number;
  total: number;
}

export function getPurchaseCartKey(productId: string, unitId: string) {
  return `${productId}:${unitId}`;
}

export function buildPurchaseCartItem(selection: ProductSearchSelection): PurchaseCartItem {
  const unitName =
    selection.unit.unitName ??
    selection.unit.unitAbbreviation ??
    selection.product.baseUnitAbbreviation ??
    selection.unit.unitId;
  const costPerUnit = roundMoney((selection.product.cost ?? 0) * selection.unit.equivalence);

  return {
    key: getPurchaseCartKey(selection.product.id, selection.unit.unitId),
    productId: selection.product.id,
    productName: selection.product.name,
    productSku: selection.product.sku,
    unitId: selection.unit.unitId,
    unitName,
    unitEquivalence: selection.unit.equivalence,
    quantity: 1,
    costPerUnit,
    currentStock: selection.product.stock,
    tracksLots: selection.product.tracksLots === true,
    tracksSerials: selection.product.tracksSerials === true,
    serialNumbers: '',
  };
}

export function mergePurchaseCartItem(
  items: PurchaseCartItem[],
  selection: ProductSearchSelection
) {
  const nextItem = buildPurchaseCartItem(selection);
  const existingIndex = items.findIndex(item => item.key === nextItem.key);

  if (existingIndex === -1) {
    return [...items, nextItem];
  }

  if (nextItem.tracksSerials) {
    return items;
  }

  return items.map((item, index) =>
    index === existingIndex ? { ...item, quantity: item.quantity + 1 } : item
  );
}

export function updatePurchaseCartItem(
  item: PurchaseCartItem,
  updates: Partial<Pick<PurchaseCartItem, 'quantity' | 'costPerUnit'>>
): PurchaseCartItem {
  return {
    ...item,
    ...updates,
  };
}

export function updatePurchaseCartSerialNumbers(
  item: PurchaseCartItem,
  serialNumbers: string
): PurchaseCartItem {
  return {
    ...item,
    serialNumbers,
    quantity: getSerializedQuantity(parseSerialNumbers(serialNumbers).length, item.unitEquivalence),
  };
}

export function hasCompletePurchaseSerials(items: PurchaseCartItem[]): boolean {
  return items.every(
    item =>
      !item.tracksSerials ||
      (parseSerialNumbers(item.serialNumbers).length > 0 &&
        !hasDuplicateSerialNumbers(item.serialNumbers))
  );
}

export function getPurchaseLineTotal(item: PurchaseCartItem) {
  return roundMoney(item.costPerUnit * item.quantity);
}

export function getPurchaseNormalizedQuantity(item: PurchaseCartItem) {
  return item.quantity * item.unitEquivalence;
}

export function getPurchaseCartSummary(items: PurchaseCartItem[]): PurchaseCartSummary {
  return items.reduce<PurchaseCartSummary>(
    (summary, item) => ({
      itemCount: summary.itemCount + item.quantity,
      normalizedUnits: summary.normalizedUnits + getPurchaseNormalizedQuantity(item),
      total: roundMoney(summary.total + getPurchaseLineTotal(item)),
    }),
    {
      itemCount: 0,
      normalizedUnits: 0,
      total: 0,
    }
  );
}

export interface SupplierXmlCartLineInput {
  lineNumber: number;
  quantity: number;
  netUnitPrice: number;
  matchedProduct: {
    id: string;
    name: string;
    sku: string | null;
    tracksLots: boolean;
    tracksSerials: boolean;
  } | null;
  matchedUnit: {
    id: string;
    name: string;
    abbreviation: string;
    equivalence: number;
  } | null;
}

/**
 * Convert parsed supplier XML lines into purchase cart items.
 * Merges duplicate product+unit lines only when their net unit cost matches;
 * different prices stay on separate lines so line totals remain exact.
 */
export function buildPurchaseCartItemsFromSupplierXml(
  lines: readonly SupplierXmlCartLineInput[]
): PurchaseCartItem[] {
  const result: PurchaseCartItem[] = [];
  const indexByProductUnitPrice = new Map<string, number>();
  const keyCounts = new Map<string, number>();

  for (const line of lines) {
    if (!line.matchedProduct || !line.matchedUnit) continue;
    const baseKey = getPurchaseCartKey(line.matchedProduct.id, line.matchedUnit.id);
    const priceKey = `${baseKey}:${line.netUnitPrice}`;
    const existingIndex = indexByProductUnitPrice.get(priceKey);

    if (existingIndex !== undefined) {
      const existing = result[existingIndex]!;
      result[existingIndex] = {
        ...existing,
        quantity: roundQuantity(existing.quantity + line.quantity),
      };
      continue;
    }

    const occurrence = keyCounts.get(baseKey) ?? 0;
    keyCounts.set(baseKey, occurrence + 1);
    const key = occurrence === 0 ? baseKey : `${baseKey}#${occurrence + 1}`;

    indexByProductUnitPrice.set(priceKey, result.length);
    result.push({
      key,
      productId: line.matchedProduct.id,
      productName: line.matchedProduct.name,
      productSku: line.matchedProduct.sku ?? '',
      unitId: line.matchedUnit.id,
      unitName: line.matchedUnit.abbreviation || line.matchedUnit.name,
      unitEquivalence: line.matchedUnit.equivalence,
      quantity: line.quantity,
      costPerUnit: line.netUnitPrice,
      currentStock: 0,
      tracksLots: line.matchedProduct.tracksLots,
      tracksSerials: line.matchedProduct.tracksSerials,
      serialNumbers: '',
    });
  }

  return result;
}
