import { resolveTierUnitPrice, type PriceTier } from '@puntovivo/shared/price-tier';

/** Where the register's catalog is: kept by the screen so weighing a product does not lose the page. */
export interface CatalogView {
  open: boolean;
  categoryId: string | null;
  page: number;
}

export const CLOSED_CATALOG: CatalogView = { open: false, categoryId: null, page: 1 };

/** The base-unit price a product sells at on this ticket, so lists quote what the line will charge. */
export function listedPrice(
  product: { price: number; price2?: number | null; price3?: number | null },
  basePrice: number,
  tier: PriceTier
): number {
  return resolveTierUnitPrice({
    tier,
    assignmentPrice: basePrice,
    isBaseUnit: true,
    productPrices: {
      price: product.price,
      price2: product.price2 ?? 0,
      price3: product.price3 ?? 0,
    },
  });
}
