import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { keepPreviousData } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { Link } from 'react-router';
import i18next from '@/i18n';
import { AlertTriangle, FileUp, Plus, Search, Sparkles, TrendingUp } from 'lucide-react';
import { isProductTemplateVerticalId } from '@puntovivo/shared/vertical-presets';
import { ConfirmModal, Modal } from '@/components/form-controls/Modal';
import { QueryErrorState } from '@/components/feedback/QueryErrorState';
import { useToast } from '@/components/feedback/ToastProvider';
import { DataTable } from '@/components/tables/DataTable';
import { TablePagination } from '@/components/tables/TablePagination';
import { TableErrorState } from '@/components/tables/TableErrorState';
import { TableLoadingState } from '@/components/tables/TableLoadingState';
import { TableExportActions } from '@/components/tables/TableExportActions';
import { StatusStrip } from '@/components/ui';
import { cn } from '@/lib/utils';
import {
  ProductFormModal,
  type LookupOption,
  type ProductFormValues,
  type UnitLookupOption,
  type VatRateOption,
} from '@/features/products/ProductFormModal';
import { ProductDetailsDrawer } from '@/features/products/ProductDetailsDrawer';
import { EmbeddingDriftBanner } from '@/features/products/EmbeddingDriftBanner';
import { EmptyStateReadinessNudge } from '@/components/feedback/EmptyStateReadinessNudge';
import { productExportColumns } from '@/features/products/productExport';
import { productsColumns, type DisplayProduct } from '@/features/products/productsColumns';
import { useProductsSemanticSearch } from '@/features/products/useProductsSemanticSearch';
import { buildProductPayload, shouldSendStock } from '@/features/products/productPayload';
import { useAuth } from '@/features/auth/AuthProvider';
import { onErrorToast } from '@/lib/mutationHelpers';
import { translateServerError, extractServerErrorCode } from '@/lib/translateServerError';
import { trpc } from '@/lib/trpc';
import { useTaskMeasurementController } from '@/lib/taskMeasurement';
import type { Product, UserRole } from '@/types';
import { ProductBulkBar } from './ProductBulkBar';
import { LOW_MARGIN_PERCENT, NO_PRODUCT_FILTERS } from './productFilters';
import { ProductListFilters } from './ProductListFilters';

const VariantMatrixModal = lazy(() =>
  import('./VariantMatrixModal').then(module => ({ default: module.VariantMatrixModal }))
);
const ShelfLabelsModal = lazy(() =>
  import('./ShelfLabelsModal').then(module => ({ default: module.ShelfLabelsModal }))
);

function canManageProducts(role: UserRole | undefined): boolean {
  return role === 'admin' || role === 'manager';
}

const MARGIN_STALE_MS = 5 * 60_000;

/** Last 30 days, rounded up so reopening the column within the stale time hits the cache. */
function createMarginWindow() {
  const to = new Date(Math.ceil(Date.now() / MARGIN_STALE_MS) * MARGIN_STALE_MS);
  const from = new Date(to.getTime() - 30 * 24 * 60 * 60 * 1000);
  return { fromDate: from.toISOString(), toDate: to.toISOString(), limit: 500 };
}

const PRODUCTS_PAGE_SIZE = 50;
const getProductRowId = (product: DisplayProduct) => product.id;

export function ProductsPage() {
  // `semanticSearch` is referenced via bare `i18next.t('semanticSearch:…')`
  // in the match column; declare it here so the lazy namespace loads (and the page
  // suspends) before those tooltips render, instead of showing a raw key.
  const { t } = useTranslation([
    'products',
    'pharmacy',
    'pharmacyErrors',
    'errors',
    'semanticSearch',
  ]);
  const { user, tenant } = useAuth();
  const toast = useToast();
  const utils = trpc.useUtils();
  const canManage = canManageProducts(user?.role);
  const canDelete = user?.role === 'admin';
  const isAdmin = user?.role === 'admin';
  const createProductMeasurement = useTaskMeasurementController();
  // Head start for the editor's namespace so the first open rarely suspends.
  useEffect(() => {
    void i18next.loadNamespaces('productQuickCreate').catch(() => {});
  }, []);
  const templateVertical = isProductTemplateVerticalId(tenant?.settings.businessType)
    ? tenant.settings.businessType
    : null;
  const pharmacyMode = tenant?.settings.businessType === 'pharmacy';

  // Realized 30-day gross margin per product is loaded on demand so opening
  // Products does not trigger a full 30-day margin scan on the server thread.
  const [showMarginColumn, setShowMarginColumn] = useState(false);
  const [marginWindow, setMarginWindow] = useState(createMarginWindow);
  const marginQuery = trpc.reports.profit.margin.useQuery(marginWindow, {
    enabled: isAdmin && showMarginColumn,
    staleTime: MARGIN_STALE_MS,
  });
  const marginByProduct = useMemo(() => {
    if (!isAdmin || !showMarginColumn || !marginQuery.data) return null;
    const { products, losingProducts } = marginQuery.data;
    return new Map(
      [...products, ...losingProducts].map(row => [row.productId, row.grossMarginPct])
    );
  }, [isAdmin, showMarginColumn, marginQuery.data]);

  // the semantic-search toggle/state machine + module gate lives in
  // its own hook; the page keeps the literal `products.list` query (fed by the
  // hook's debounced `literalFallbackSearch`) and the trivial displayProducts merge.
  const semantic = useProductsSemanticSearch({ canManage });
  const search = semantic.literalFallbackSearch ?? '';
  const mode = semantic.semanticIsActive
    ? 'semantic'
    : semantic.semanticModeEnabled
      ? 'fallback'
      : 'literal';
  const [filters, setFilters] = useState(NO_PRODUCT_FILTERS);
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(new Set());
  const [pageSelection, setPageSelection] = useState({ search, mode, page: 1 });
  const contextChanged = pageSelection.search !== search || pageSelection.mode !== mode;
  if (contextChanged) {
    setPageSelection({ search, mode, page: 1 });
    setSelectedIds(new Set());
  }
  const page = contextChanged ? 1 : pageSelection.page;

  const productsQuery = trpc.products.list.useQuery(
    {
      page,
      perPage: PRODUCTS_PAGE_SIZE,
      search: semantic.literalFallbackSearch,
      includeVariantParents: true,
      ...(filters.categoryId ? { categoryId: filters.categoryId } : {}),
      ...(filters.status === 'all' ? {} : { isActive: filters.status === 'active' }),
      ...(filters.lowStock ? { lowStock: true } : {}),
      ...(filters.lowMargin ? { maxMarginPercent: LOW_MARGIN_PERCENT } : {}),
    },
    // Keep the rows mounted while a debounced search refetches, so an open
    // dialog's opener survives the request.
    { placeholderData: keepPreviousData }
  );
  const totalPages = productsQuery.data?.totalPages ?? 1;
  const totalItems = productsQuery.data?.totalItems ?? 0;
  const lastPage = Math.max(1, totalPages);
  if (
    productsQuery.isSuccess &&
    !productsQuery.isFetching &&
    !productsQuery.isPlaceholderData &&
    page > lastPage
  ) {
    setPageSelection({ search, mode, page: lastPage });
    setSelectedIds(new Set());
  }

  const categoriesQuery = trpc.categories.tree.useQuery();
  const providersQuery = trpc.providers.list.useQuery({ page: 1, perPage: 200 });
  const locationsQuery = trpc.locations.list.useQuery({ page: 1, perPage: 200 });
  const unitsQuery = trpc.units.list.useQuery({ page: 1, perPage: 200 });
  const vatRatesQuery = trpc.vatRates.list.useQuery({ page: 1, perPage: 200 });

  const [editingProduct, setEditingProduct] = useState<Product | null>(null);
  const [editingProductSnapshot, setEditingProductSnapshot] = useState<Product | null>(null);
  const [editingProductLoadError, setEditingProductLoadError] = useState<unknown>(null);
  const [editAbortController, setEditAbortController] = useState<AbortController | null>(null);
  const [isModalOpen, setIsModalOpen] = useState(false);
  const [modalInstanceKey, setModalInstanceKey] = useState(0);
  const [productToDelete, setProductToDelete] = useState<Product | null>(null);
  const [deleteOpener, setDeleteOpener] = useState<HTMLButtonElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const headingRef = useRef<HTMLHeadingElement>(null);
  // row-detail Drawer for the columns trimmed off the default
  // table (provider / location / tier-2 / tier-3 prices, SKU, min stock).
  const [detailsProduct, setDetailsProduct] = useState<Product | null>(null);
  const [matrixProduct, setMatrixProduct] = useState<Product | null>(null);
  const [labelsProducts, setLabelsProducts] = useState<Product[] | null>(null);
  useEffect(() => {
    if (isModalOpen && editingProduct === null) {
      createProductMeasurement.markUsableControl();
    }
  }, [createProductMeasurement, editingProduct, isModalOpen]);

  const matrixQuery = trpc.products.getVariantMatrix.useQuery(
    { parentProductId: matrixProduct?.id ?? '' },
    { enabled: matrixProduct?.catalogType === 'variant_parent' }
  );

  const createMutation = trpc.products.create.useMutation({
    onSuccess: async () => {
      await Promise.all([
        utils.products.list.invalidate(),
        utils.setupReadiness.firstSale.invalidate(),
        utils.setupReadiness.get.invalidate(),
      ]);
      createProductMeasurement.finish('success');
      handleCloseModal();
      toast.success({ title: t('toast.created') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'products:toast.createError' }),
  });
  const updateMutation = trpc.products.update.useMutation({
    onSuccess: async (_product, variables) => {
      await Promise.all([
        utils.products.list.invalidate(),
        utils.products.getById.invalidate({ id: variables.id }),
        utils.setupReadiness.get.invalidate(),
      ]);
      handleCloseModal();
      toast.success({ title: t('toast.updated') });
    },
    // on a STALE_VERSION conflict refresh the cached row so the
    // next time the operator opens the form they edit the latest version.
    onError: onErrorToast(toast, t, {
      titleKey: 'products:toast.updateError',
      extra: (_description, error) => {
        if (extractServerErrorCode(error) === 'STALE_VERSION') {
          void utils.products.list.invalidate();
          void utils.products.getById.invalidate();
        }
      },
    }),
  });
  const deleteMutation = trpc.products.delete.useMutation({
    onSuccess: async (_result, { id }) => {
      // Deactivation advances the version; a cached detail would reopen the
      // editor with a stale one.
      await Promise.all([
        utils.products.list.invalidate(),
        utils.products.getById.invalidate({ id }),
      ]);
      setSelectedIds(current => {
        if (!current.has(id)) return current;
        const next = new Set(current);
        next.delete(id);
        return next;
      });
      setProductToDelete(null);
      toast.success({ title: t('toast.deactivated') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'products:toast.deactivateError' }),
  });
  const createVariantMatrixMutation = trpc.products.createVariantMatrix.useMutation({
    onSuccess: async result => {
      await Promise.all([
        utils.products.list.invalidate(),
        utils.products.getById.invalidate({ id: result.parentProductId }),
        utils.products.getVariantMatrix.invalidate({ parentProductId: result.parentProductId }),
      ]);
      setMatrixProduct(null);
      toast.success({
        title: t('variants.toastCreated', { count: result.variants.length }),
      });
    },
    onError: onErrorToast(toast, t, { titleKey: 'products:variants.toastError' }),
  });

  const products: Product[] = (productsQuery.data?.items ?? []).map(product => ({
    ...product,
    isActive: product.isActive ?? false,
    syncStatus: product.syncStatus ?? undefined,
    syncVersion: product.syncVersion ?? undefined,
  }));

  // when semantic mode is active and the server returned results, the
  // hook hands back the ranked + normalized rows; otherwise render the literal list.
  const displayProducts: DisplayProduct[] = semantic.semanticIsActive
    ? semantic.semanticResults
    : products;
  const categories: LookupOption[] = (categoriesQuery.data?.items ?? []).map(category => ({
    id: category.id,
    name: category.name,
  }));
  const providers: LookupOption[] = (providersQuery.data?.items ?? []).map(provider => ({
    id: provider.id,
    name: provider.name,
  }));
  const locations: LookupOption[] = (locationsQuery.data?.items ?? [])
    .filter(location => location.isActive !== false)
    .map(location => ({
      id: location.id,
      name: `${location.code} · ${location.name}`,
    }));
  const units: UnitLookupOption[] = (unitsQuery.data?.items ?? []).map(unit => ({
    id: unit.id,
    name: unit.name,
    abbreviation: unit.abbreviation,
    isActive: unit.isActive !== false,
    dimension: unit.dimension,
    referenceFactor: unit.referenceFactor,
  }));
  const vatRates: VatRateOption[] = (vatRatesQuery.data?.items ?? []).map(vatRate => ({
    id: vatRate.id,
    name: vatRate.name,
    rate: vatRate.rate,
    kind: vatRate.kind,
  }));
  const handleCloseModal = () => {
    if (!editingProduct) {
      createProductMeasurement.recordBacktrack();
    }
    createProductMeasurement.recordInteraction();
    createProductMeasurement.finish('abandoned');
    editAbortController?.abort();
    setEditAbortController(null);
    setIsModalOpen(false);
    setEditingProduct(null);
    setEditingProductSnapshot(null);
    setEditingProductLoadError(null);
    createMutation.reset();
    updateMutation.reset();
  };

  const handleOpenCreate = () => {
    createProductMeasurement.start('create_product');
    createProductMeasurement.recordInteraction();
    editAbortController?.abort();
    setEditAbortController(null);
    setEditingProduct(null);
    setEditingProductSnapshot(null);
    setEditingProductLoadError(null);
    setModalInstanceKey(current => current + 1);
    setIsModalOpen(true);
  };

  const loadEditingProduct = useCallback(
    async (product: Product, controller: AbortController) => {
      setEditingProductLoadError(null);
      setEditingProductSnapshot(null);

      try {
        const detail = await utils.products.getById.fetch({ id: product.id });
        if (controller.signal.aborted) {
          return;
        }

        // Capture one complete immutable snapshot for the form lifetime. Cache
        // refreshes cannot erase operator input or silently advance the version
        // used by the optimistic update.
        setEditingProductSnapshot({
          ...detail,
          isActive: detail.isActive ?? false,
          syncStatus: detail.syncStatus ?? undefined,
          syncVersion: detail.syncVersion ?? undefined,
          unitAssignments: (detail.unitAssignments ?? []).map(assignment => ({
            ...assignment,
            isBase: assignment.isBase ?? false,
          })),
          providerAssignments: detail.providerAssignments ?? [],
        });
      } catch (error) {
        if (!controller.signal.aborted) {
          setEditingProductLoadError(error);
        }
      }
    },
    [utils]
  );

  // shared edit entry point used by the table (Pencil button +
  // onRowActivate, ) AND the row-detail Drawer's Edit footer.
  const handleOpenEdit = useCallback(
    (product: Product) => {
      editAbortController?.abort();
      const controller = new AbortController();
      setEditAbortController(controller);
      setEditingProduct(product);
      setModalInstanceKey(current => current + 1);
      setIsModalOpen(true);
      void loadEditingProduct(product, controller);
    },
    [editAbortController, loadEditingProduct]
  );

  // read-only product detail Drawer (holds the trimmed columns).
  const handleOpenDetails = useCallback((product: Product) => setDetailsProduct(product), []);
  const handleRequestDelete = useCallback((product: Product, opener: HTMLButtonElement) => {
    setDeleteOpener(opener);
    setProductToDelete(product);
  }, []);
  const isSelectionBusy = !semantic.semanticIsActive && Boolean(productsQuery.isPlaceholderData);
  const toggleSelected = useCallback(
    (id: string) => {
      if (isSelectionBusy) return;
      setSelectedIds(current => {
        const next = new Set(current);
        if (!next.delete(id)) next.add(id);
        return next;
      });
    },
    [isSelectionBusy]
  );
  const selectableProducts = useMemo(
    () => products.filter(product => product.catalogType !== 'variant_parent'),
    [products]
  );
  const selectedProducts = useMemo(
    () =>
      displayProducts.filter(
        product => product.catalogType !== 'variant_parent' && selectedIds.has(product.id)
      ),
    [displayProducts, selectedIds]
  );
  const selectedSelectableCount = useMemo(
    () => selectableProducts.filter(product => selectedIds.has(product.id)).length,
    [selectableProducts, selectedIds]
  );
  const allPageSelected =
    selectableProducts.length > 0 && selectedSelectableCount === selectableProducts.length;
  const somePageSelected = selectedSelectableCount > 0 && !allPageSelected;
  const toggleAllPage = useCallback(() => {
    if (isSelectionBusy) return;
    setSelectedIds(current => {
      const next = new Set(current);
      if (allPageSelected) {
        for (const product of selectableProducts) {
          next.delete(product.id);
        }
      } else {
        for (const product of selectableProducts) {
          next.add(product.id);
        }
      }
      return next;
    });
  }, [allPageSelected, isSelectionBusy, selectableProducts]);
  const columns = useMemo(
    () =>
      productsColumns(
        handleOpenDetails,
        handleOpenEdit,
        handleRequestDelete,
        canManage,
        canDelete,
        semantic.semanticIsActive,
        marginByProduct,
        canManage
          ? {
              selectedIds,
              onToggle: toggleSelected,
              selectionDisabled: isSelectionBusy,
              ...(semantic.semanticIsActive
                ? {}
                : {
                    allPageSelected,
                    somePageSelected,
                    selectAllDisabled: isSelectionBusy || selectableProducts.length === 0,
                    onToggleAllPage: toggleAllPage,
                  }),
            }
          : null
      ),
    [
      handleOpenDetails,
      handleOpenEdit,
      handleRequestDelete,
      canManage,
      canDelete,
      semantic.semanticIsActive,
      marginByProduct,
      selectedIds,
      toggleSelected,
      isSelectionBusy,
      allPageSelected,
      somePageSelected,
      selectableProducts.length,
      toggleAllPage,
    ]
  );
  const handleCloseDetails = () => setDetailsProduct(null);
  const handleEditFromDetails = (product: Product) => {
    setDetailsProduct(null);
    handleOpenEdit(product);
  };
  const handleManageVariants = (product: Product) => {
    setDetailsProduct(null);
    createVariantMatrixMutation.reset();
    setMatrixProduct(product);
  };

  const handleSubmit = async (values: ProductFormValues) => {
    if (!editingProduct) {
      createProductMeasurement.recordInteraction();
    }

    const payload = await buildProductPayload(values, {
      // The form was filled from the snapshot, so that is the baseline for "changed".
      includeStock: shouldSendStock(values, editingProductSnapshot ?? editingProduct),
    });

    if (editingProduct) {
      try {
        await updateMutation.mutateAsync({
          id: editingProduct.id,
          // round-trip the version the form was loaded with so a
          // concurrent edit from another tab is rejected with STALE_VERSION.
          version: editingProductSnapshot?.version ?? editingProduct.version,
          ...payload,
        });
      } catch {
        // The mutation owns and renders this failure through its error state
        // and toast. Returning void is the explicit handled-error contract.
      }
      return;
    }

    try {
      await createMutation.mutateAsync(payload);
    } catch {
      // The mutation owns and renders this failure through its error state
      // and toast. Returning void is the explicit handled-error contract.
    }
  };

  return (
    <div className="space-y-6">
      <div className="flex items-center justify-between">
        <h1
          data-shell-title
          ref={headingRef}
          tabIndex={-1}
          className="text-2xl font-bold text-secondary-900"
        >
          {t('page.title')}
        </h1>
        <div className="flex items-center gap-2">
          {isAdmin && (
            <Link to="/data-import" className="btn-outline flex items-center gap-2">
              <FileUp className="h-5 w-5" />
              {t('page.import')}
            </Link>
          )}
          <button
            className="btn-primary flex items-center gap-2"
            onClick={handleOpenCreate}
            disabled={!canManage}
          >
            <Plus className="h-5 w-5" />
            {t('page.add')}
          </button>
        </div>
      </div>

      {!canManage && (
        <div className="rounded-xl border border-warning-200 bg-warning-50 px-4 py-3 text-sm text-warning-700">
          {t('page.permissionNote')}
        </div>
      )}

      {semantic.canUseSemantic && <EmbeddingDriftBanner data={semantic.embeddingHealthData} />}

      {/* when the tenant has no products yet, surface a
          nudge toward the readiness checklist for admins. */}
      {!productsQuery.isLoading &&
        !productsQuery.error &&
        !productsQuery.isPlaceholderData &&
        !semantic.hasActiveSearch &&
        products.length === 0 && <EmptyStateReadinessNudge scope="products" />}

      <div className="card p-6">
        {productsQuery.isLoading && <TableLoadingState message={t('table.loading')} />}
        {productsQuery.error && (
          <TableErrorState
            title={t('table.error')}
            message={productsQuery.error.message}
            onRetry={() => {
              void productsQuery.refetch();
            }}
          />
        )}
        {!productsQuery.isLoading && !productsQuery.error && (
          <div className="space-y-4">
            {!semantic.semanticIsActive && (
              <ProductListFilters
                filters={filters}
                categories={categoriesQuery.data?.items ?? []}
                canSeeMargin={canManage}
                onChange={next => {
                  setFilters(next);
                  setSelectedIds(new Set());
                  setPageSelection({ search, mode, page: 1 });
                }}
              />
            )}
            {canManage && !isSelectionBusy && selectedProducts.length > 0 && (
              <ProductBulkBar
                selected={selectedProducts}
                categories={categoriesQuery.data?.items ?? []}
                canArchive={canDelete}
                onPrintLabels={() => setLabelsProducts(selectedProducts)}
                onDone={() => setSelectedIds(new Set())}
              />
            )}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <TableExportActions
                data={products}
                columns={productExportColumns}
                filename="products"
                title={t('page.title')}
              />
              {isAdmin && (
                <button
                  type="button"
                  onClick={() => {
                    if (!showMarginColumn) setMarginWindow(createMarginWindow());
                    setShowMarginColumn(!showMarginColumn);
                  }}
                  data-testid="toggle-product-margin-column"
                  className={cn(
                    'inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition-colors',
                    showMarginColumn
                      ? 'border-primary-200 bg-primary-50 text-primary-700'
                      : 'border-line bg-card text-secondary-700 hover:bg-secondary-50'
                  )}
                >
                  <TrendingUp className="h-3.5 w-3.5" aria-hidden="true" />
                  <span>
                    {showMarginColumn
                      ? marginQuery.isFetching
                        ? t('table.marginLoading')
                        : t('table.hideMargin')
                      : t('table.showMargin')}
                  </span>
                </button>
              )}
            </div>

            {isAdmin && showMarginColumn && marginQuery.error && (
              <StatusStrip
                tone="warning"
                icon={AlertTriangle}
                title={translateServerError(marginQuery.error, t, t('table.marginUnavailable'))}
                action={
                  <button
                    type="button"
                    className="btn-outline text-xs"
                    onClick={() => void marginQuery.refetch()}
                  >
                    {t('errors:boundary.retry')}
                  </button>
                }
                role="alert"
              />
            )}

            {semantic.canUseSemantic && (
              <>
                {/* semantic toolbar: toggle and dedicated input */}
                <div className="flex flex-wrap items-center gap-3">
                  <button
                    type="button"
                    role="switch"
                    aria-checked={semantic.semanticEnabled}
                    aria-label={t('semantic.toggleLabel')}
                    title={t('semantic.toggleHint')}
                    onClick={() => semantic.setSemanticEnabled(current => !current)}
                    className={cn(
                      'flex items-center gap-2 rounded-full border px-3 py-1.5 text-xs font-semibold transition-colors',
                      semantic.semanticEnabled
                        ? 'border-primary-200 bg-primary-50 text-primary-700'
                        : 'border-line bg-card text-secondary-600 hover:bg-secondary-50'
                    )}
                  >
                    <Sparkles className="h-3.5 w-3.5" />
                    {t('semantic.toggleLabel')}
                  </button>

                  {semantic.semanticModeEnabled && (
                    <div className="relative min-w-0 flex-1">
                      <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-secondary-400" />
                      <input
                        type="text"
                        className="input pl-10"
                        placeholder={t('table.searchSemantic')}
                        ref={searchInputRef}
                        value={semantic.semanticQuery}
                        onChange={event => semantic.setSemanticQuery(event.target.value)}
                        aria-label={t('table.searchSemantic')}
                      />
                    </div>
                  )}
                </div>

                {semantic.semanticModeEnabled && (
                  <p className="text-xs text-secondary-500">
                    {semantic.semanticUnavailable
                      ? t('semantic.unavailable')
                      : semantic.semanticIsActive
                        ? t('semantic.modeBadge')
                        : t('semantic.toggleHint')}
                  </p>
                )}

                {semantic.semanticModeEnabled && semantic.isSearching && (
                  <p className="text-xs text-secondary-500">{t('semantic.searching')}</p>
                )}
              </>
            )}

            <DataTable
              variant="dense"
              columns={columns}
              data={displayProducts}
              getRowId={getProductRowId}
              busy={productsQuery.isPlaceholderData}
              searchInputRef={searchInputRef}
              searchValue={semantic.semanticModeEnabled ? undefined : semantic.literalQuery}
              onSearchChange={semantic.semanticModeEnabled ? undefined : semantic.setLiteralQuery}
              searchPlaceholder={t('table.search')}
              pageSize={10}
              clientPagination={semantic.semanticIsActive}
              scrollResetKey={page}
              // keyboard row-activate mirrors the Pencil (edit)
              // action for manager / admin; viewer / cashier have no
              // editable row so it stays a no-op.  added a separate
              // Details affordance (Eye button, all roles) that is focusable
              // in tab order, so this keyboard edit parity is unchanged.
              onRowActivate={
                canManage
                  ? product =>
                      product.catalogType === 'variant_parent'
                        ? handleOpenDetails(product)
                        : handleOpenEdit(product)
                  : undefined
              }
            />

            {/* Navigation follows the requested page, never a placeholder
                response that may belong to the previous search. */}
            {!semantic.semanticIsActive && totalPages > 1 && (
              <TablePagination
                page={page - 1}
                pageCount={totalPages}
                total={totalItems}
                rangeStart={(page - 1) * PRODUCTS_PAGE_SIZE + 1}
                rangeEnd={Math.min(page * PRODUCTS_PAGE_SIZE, totalItems)}
                onPageChange={nextPage => {
                  setSelectedIds(new Set());
                  setPageSelection({ search, mode, page: nextPage + 1 });
                }}
              />
            )}
            {!semantic.semanticIsActive && totalPages <= 1 && totalItems > 0 && (
              <p className="text-[13px] text-fg3">
                {t('common:pagination.showing', {
                  rangeStart: 1,
                  rangeEnd: totalItems,
                  total: totalItems,
                })}
              </p>
            )}

            {semantic.semanticIsActive && displayProducts.length === 0 && !semantic.isSearching && (
              <p className="text-sm text-secondary-500">{t('semantic.noResults')}</p>
            )}
          </div>
        )}
      </div>

      <Modal
        isOpen={isModalOpen && !!editingProduct && !editingProductSnapshot}
        onClose={handleCloseModal}
        title={t('form.editTitle')}
        size="xl"
      >
        {editingProductLoadError ? (
          <QueryErrorState
            title={t('form.loadErrorTitle')}
            message={translateServerError(
              editingProductLoadError,
              t,
              t('form.loadErrorDescription')
            )}
            onRetry={() => {
              if (editingProduct) {
                handleOpenEdit(editingProduct);
              }
            }}
          />
        ) : (
          <div
            className="space-y-6"
            role="status"
            aria-live="polite"
            data-testid="product-edit-loading"
          >
            <div className="flex items-center gap-3 text-sm font-medium text-secondary-700">
              <span
                className="h-5 w-5 animate-spin rounded-full border-2 border-secondary-200 border-t-primary-600"
                aria-hidden="true"
              />
              {t('form.loadingDetails')}
            </div>
            <div className="grid animate-pulse gap-4 md:grid-cols-2" aria-hidden="true">
              {Array.from({ length: 6 }, (_, index) => (
                <div key={index} className="space-y-2">
                  <div className="h-3 w-24 rounded-full bg-secondary-100" />
                  <div className="h-11 rounded-xl bg-secondary-100" />
                </div>
              ))}
            </div>
          </div>
        )}
      </Modal>

      {isModalOpen && (!editingProduct || editingProductSnapshot) && (
        // The editor mounts on open; its own namespace may still be loading, so
        // suspend here instead of replacing the whole page with the route fallback.
        <Suspense fallback={null}>
          <div
            className="contents"
            onChangeCapture={() => {
              if (!editingProduct) {
                createProductMeasurement.recordInteraction();
                createProductMeasurement.markFirstProgress();
              }
            }}
          >
            <ProductFormModal
              key={`${editingProduct?.id ?? 'new-product'}-${modalInstanceKey}`}
              mode={editingProduct ? 'edit' : 'create'}
              isOpen
              product={editingProduct ? editingProductSnapshot : null}
              categories={categories}
              locations={locations}
              providers={providers}
              units={units}
              vatRates={vatRates}
              isSaving={createMutation.isPending || updateMutation.isPending}
              error={
                createMutation.error
                  ? translateServerError(createMutation.error, t, t('errors:server.unknown'))
                  : updateMutation.error
                    ? translateServerError(updateMutation.error, t, t('errors:server.unknown'))
                    : null
              }
              onClose={handleCloseModal}
              onSubmit={handleSubmit}
              initialExperience={editingProduct || pharmacyMode ? 'advanced' : 'quick'}
              origin="catalog"
              templateVertical={templateVertical}
              pharmacyMode={pharmacyMode}
              onInvalid={
                editingProduct ? undefined : () => createProductMeasurement.recordValidationError()
              }
            />
          </div>
        </Suspense>
      )}

      <ConfirmModal
        isOpen={!!productToDelete}
        title={t('deactivate.title')}
        message={t('deactivate.description')}
        confirmText={
          deleteMutation.isPending ? t('deactivate.submitting') : t('deactivate.confirm')
        }
        onClose={() => setProductToDelete(null)}
        // The opener, or the search or heading when its row is gone.
        restoreFocusTo={() =>
          deleteOpener?.isConnected ? deleteOpener : (searchInputRef.current ?? headingRef.current)
        }
        onConfirm={() => {
          if (productToDelete) {
            deleteMutation.mutate({ id: productToDelete.id });
          }
        }}
        loading={deleteMutation.isPending}
        variant="danger"
      />

      <ProductDetailsDrawer
        product={detailsProduct}
        onClose={handleCloseDetails}
        onEdit={canManage ? handleEditFromDetails : undefined}
        onManageVariants={canManage ? handleManageVariants : undefined}
      />

      {matrixProduct && (
        <Suspense fallback={null}>
          <VariantMatrixModal
            key={matrixProduct.id}
            isOpen
            product={matrixProduct}
            matrix={
              matrixQuery.data
                ? {
                    axes: matrixQuery.data.axes,
                    variants: matrixQuery.data.variants.map(variant => ({
                      ...variant,
                      isActive: variant.isActive ?? false,
                    })),
                  }
                : null
            }
            isLoading={matrixProduct.catalogType === 'variant_parent' && matrixQuery.isLoading}
            isSaving={createVariantMatrixMutation.isPending}
            error={
              createVariantMatrixMutation.error
                ? translateServerError(
                    createVariantMatrixMutation.error,
                    t,
                    t('errors:server.unknown')
                  )
                : matrixQuery.error
                  ? translateServerError(matrixQuery.error, t, t('errors:server.unknown'))
                  : null
            }
            onClose={() => {
              setMatrixProduct(null);
              createVariantMatrixMutation.reset();
            }}
            onSubmit={async axes => {
              await createVariantMatrixMutation.mutateAsync({
                parentProductId: matrixProduct.id,
                axes,
              });
            }}
          />
        </Suspense>
      )}
      {labelsProducts && (
        <Suspense fallback={null}>
          <ShelfLabelsModal
            isOpen
            products={labelsProducts.map(item => ({
              id: item.id,
              name: item.name,
              sku: item.sku,
              barcode: item.barcode,
              price: item.price,
              taxRate: item.taxRate,
              taxComponents: item.taxComponents,
            }))}
            onClose={() => setLabelsProducts(null)}
          />
        </Suspense>
      )}
    </div>
  );
}
