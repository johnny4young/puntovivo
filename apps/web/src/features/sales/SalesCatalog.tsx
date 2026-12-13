import { keepPreviousData } from '@tanstack/react-query';
import type { PriceTier } from '@puntovivo/shared/price-tier';
import { ChevronLeft, ChevronRight, LoaderCircle, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { productTile, type QuickTile } from '@/features/sales/siteQuickKeys';
import { listedPrice, type CatalogView } from '@/features/sales/catalogView';
import { trpc } from '@/lib/trpc';
import { formatCurrency } from '@/lib/utils';

const PAGE_SIZE = 12;

interface SalesCatalogProps {
  siteId: string;
  view: CatalogView;
  priceTier: PriceTier;
  onViewChange: (view: CatalogView) => void;
  /** Mid-sale the catalog covers the ticket, so it can be put away. */
  closable: boolean;
  loadingKey: string | null;
  onPick: (tile: QuickTile) => void;
}

/** The whole catalog by category, in pages that keep every product in its place. */
export function SalesCatalog({
  siteId,
  view,
  priceTier,
  onViewChange,
  closable,
  loadingKey,
  onPick,
}: SalesCatalogProps) {
  const { t } = useTranslation(['salesQuickAccess', 'sales', 'common']);
  const categoriesQuery = trpc.categories.tree.useQuery(undefined, { staleTime: 60_000 });
  const productsQuery = trpc.products.list.useQuery(
    {
      page: view.page,
      perPage: PAGE_SIZE,
      isActive: true,
      siteId,
      categoryId: view.categoryId ?? undefined,
    },
    { staleTime: 60_000, placeholderData: keepPreviousData }
  );
  const products = productsQuery.data?.items ?? [];
  const totalPages = Math.max(1, productsQuery.data?.totalPages ?? 1);
  const show = (categoryId: string | null) => onViewChange({ ...view, categoryId, page: 1 });
  const turn = (step: number) => onViewChange({ ...view, page: view.page + step });

  return (
    <div className="sales-catalog" data-testid="sales-catalog">
      <div className="flex items-center gap-2">
        <div className="sales-catalog-tabs" role="group" aria-label={t('categories')}>
          {[{ id: null, name: t('allCategories') }, ...(categoriesQuery.data?.items ?? [])].map(
            category => (
              <button
                key={category.id ?? 'all'}
                type="button"
                className="sales-catalog-tab"
                aria-pressed={view.categoryId === category.id}
                onClick={() => show(category.id)}
              >
                {category.name}
              </button>
            )
          )}
        </div>
        {closable && (
          <button
            type="button"
            className="btn-outline min-h-11 shrink-0 gap-1.5 px-3"
            onClick={() => onViewChange({ ...view, open: false })}
            data-testid="sales-catalog-close"
          >
            <X className="h-4 w-4" aria-hidden="true" />
            {t('sales:catalog.close')}
          </button>
        )}
      </div>

      {productsQuery.isError ? (
        <div className="rounded-xl border border-line p-3 text-sm" role="alert">
          <p>{t('sales:catalog.loadError')}</p>
          <button
            type="button"
            className="btn-outline mt-2"
            onClick={() => productsQuery.refetch()}
          >
            {t('common:actions.retry')}
          </button>
        </div>
      ) : productsQuery.isLoading ? (
        <div className="sales-quick-keys-loading" role="status">
          <LoaderCircle className="h-5 w-5 motion-safe:animate-spin text-fg3" aria-hidden="true" />
          <span className="sr-only">{t('common:actions.loading')}</span>
        </div>
      ) : products.length === 0 ? (
        <p className="sales-quick-keys-loading border border-dashed border-line text-sm text-fg2">
          {t('sales:catalog.empty')}
        </p>
      ) : (
        <div className="sales-catalog-grid" aria-busy={productsQuery.isPlaceholderData}>
          {products.map(product => {
            const soldOut = product.tracksStock && (product.siteStock ?? 0) <= 0;
            return (
              <button
                key={product.id}
                type="button"
                className="sales-quick-key"
                // Tiles of the page being left must not be tapped for the next one.
                disabled={loadingKey === product.id || productsQuery.isPlaceholderData}
                onClick={() => onPick(productTile(product))}
                aria-label={t('addProduct', { name: product.name })}
                aria-describedby={soldOut ? `catalog-sold-out-${product.id}` : undefined}
                data-testid={`sales-catalog-product-${product.sku}`}
              >
                <span className="line-clamp-2 text-sm font-semibold leading-tight text-fg1">
                  {product.name}
                </span>
                <span className="flex items-end justify-between gap-2">
                  <span className="font-numeric text-base font-bold text-fg1">
                    {formatCurrency(listedPrice(product, product.price, priceTier))}
                  </span>
                  {soldOut && (
                    <span
                      id={`catalog-sold-out-${product.id}`}
                      className="sales-tag bg-danger-50 text-danger-700"
                    >
                      {t('sales:catalog.soldOut')}
                    </span>
                  )}
                </span>
              </button>
            );
          })}
        </div>
      )}

      <nav className="sales-catalog-pager" aria-label={t('sales:catalog.pages')}>
        <button
          type="button"
          className="btn-outline min-h-11 gap-1.5 px-4"
          disabled={view.page <= 1}
          onClick={() => turn(-1)}
          data-testid="sales-catalog-previous"
        >
          <ChevronLeft className="h-4 w-4" aria-hidden="true" />
          {t('sales:catalog.previous')}
        </button>
        <p className="text-sm tabular-nums text-fg2" aria-live="polite">
          {t('sales:catalog.position', {
            page: view.page,
            pages: totalPages,
            count: productsQuery.data?.totalItems ?? 0,
          })}
        </p>
        <button
          type="button"
          className="btn-outline min-h-11 gap-1.5 px-4"
          disabled={view.page >= totalPages}
          onClick={() => turn(1)}
          data-testid="sales-catalog-next"
        >
          {t('sales:catalog.next')}
          <ChevronRight className="h-4 w-4" aria-hidden="true" />
        </button>
      </nav>
    </div>
  );
}
