import { splitLineTax } from '@puntovivo/shared/tax-split';
import { roundMoney } from '@/lib/money';

/** One product as `vatRates.productUsage` returns it. */
export interface VatRateUsageProduct {
  id: string;
  name: string;
  sku: string;
  price: number;
  isActive: boolean;
  categoryName: string | null;
  taxRate: number;
  componentRate: number;
}

export interface VatRateImpact {
  taxBefore: number;
  taxAfter: number;
  customerBefore: number;
  customerAfter: number;
  netBefore: number;
  netAfter: number;
  /** Catalog price that would leave the shop with what it keeps today. */
  priceToKeepNet: number;
}

/** What one unit costs the customer and leaves to the shop, before and after. */
export function vatRateImpact(
  product: Pick<VatRateUsageProduct, 'price' | 'taxRate' | 'componentRate'>,
  nextRate: number,
  priceIncludesTax: boolean
): VatRateImpact {
  const taxAfter = roundMoney(product.taxRate - product.componentRate + nextRate);
  const split = (taxRate: number) =>
    splitLineTax({
      unitPrice: product.price,
      quantity: 1,
      discountPercent: 0,
      taxRate,
      priceIncludesTax,
    });
  const before = split(product.taxRate);
  const after = split(taxAfter);
  return {
    taxBefore: product.taxRate,
    taxAfter,
    customerBefore: before.lineTotal,
    customerAfter: after.lineTotal,
    netBefore: before.lineBase,
    netAfter: after.lineBase,
    priceToKeepNet: priceIncludesTax
      ? roundMoney(before.lineBase * (1 + taxAfter / 100))
      : product.price,
  };
}
