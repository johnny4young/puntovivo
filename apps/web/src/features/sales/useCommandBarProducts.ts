import { useCallback } from 'react';
import { keepPreviousData } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import type { PriceTier } from '@puntovivo/shared/price-tier';
import { useToast } from '@/components/feedback/ToastProvider';
import { listedPrice } from '@/features/sales/catalogView';
import { productTile, useQuickTileSelection } from '@/features/sales/siteQuickKeys';
import { useDebouncedValue } from '@/hooks/useDebouncedValue';
import { trpc } from '@/lib/trpc';
import type { ProductSearchItem, ProductSearchSelection } from '@/types';

const RESULT_LIMIT = 7;
const MIN_QUERY = 2;

export interface CommandBarProduct {
  id: string;
  name: string;
  sku: string;
  price: number;
  /** Unit the price is per, only for products sold by weight or measure. */
  perUnit: string | null;
  /** Units at this site; null when the product holds no stock. */
  stock: number | null;
  pick: () => void;
}

/** Catalog matches for plain text in the bar; Enter before they settle still opens the full search. */
export function useCommandBarProducts(
  query: string,
  siteId: string,
  enabled: boolean,
  priceTier: PriceTier,
  onSelect: (selection: ProductSearchSelection) => void
): CommandBarProduct[] {
  const { t } = useTranslation('sales');
  const toast = useToast();
  const resolveSelection = useQuickTileSelection(siteId);
  const trimmed = query.trim();
  const debounced = useDebouncedValue(trimmed, 200);
  const canSearch = enabled && siteId.length > 0 && debounced.length >= MIN_QUERY;
  const search = trpc.products.search.useQuery(
    { q: debounced, limit: RESULT_LIMIT, isActive: true, siteId },
    { enabled: canSearch, placeholderData: keepPreviousData, staleTime: 15_000 }
  );
  const add = useCallback(
    async (product: ProductSearchItem) => {
      try {
        const selection = await resolveSelection(
          productTile({ ...product, categoryId: product.categoryId ?? null })
        );
        if (selection) onSelect(selection);
        else toast.error({ title: t('scanner.noBaseUnit') });
      } catch {
        toast.error({ title: t('scanner.lookupFailed') });
      }
    },
    [onSelect, resolveSelection, t, toast]
  );

  // Matches for older text must not be pickable while the typed text is still settling.
  if (!canSearch || debounced !== trimmed || search.isPlaceholderData) return [];
  return ((search.data?.items ?? []) as ProductSearchItem[]).map(product => ({
    id: product.id,
    name: product.name,
    sku: product.sku,
    price: listedPrice(product, product.baseUnitPrice ?? product.price, priceTier),
    perUnit: product.sellByFraction ? (product.baseUnitAbbreviation ?? null) : null,
    stock: product.tracksStock === false ? null : (product.siteStock ?? product.stock),
    pick: () => void add(product),
  }));
}
