import { lazy, Suspense, useState } from 'react';
import { keepPreviousData } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { type TFunction } from 'i18next';
import { useSearchParams } from 'react-router';
import { ProductSearchDialog } from '@/components/dialogs/ProductSearchDialog';
import { useToast } from '@/components/feedback/ToastProvider';
import { useAuth } from '@/features/auth/AuthProvider';
import { useTenant } from '@/features/tenant/TenantProvider';
import {
  InventoryAdjustmentModal,
  type InventoryAdjustmentFormValues,
  type InventoryAdjustmentProduct,
} from '@/features/inventory/InventoryAdjustmentModal';
import type { InventoryEntryFormValues } from '@/features/inventory/InventoryEntryModal';
import { parseSerialNumbers } from '@/features/inventory/serialNumbers';
import { InventoryBalancesPanel } from '@/features/inventory/InventoryBalancesPanel';
import { InventoryStockDetailsDrawer } from '@/features/inventory/InventoryStockDetailsDrawer';
import { InventoryMovementDetailsDrawer } from '@/features/inventory/InventoryMovementDetailsDrawer';
import { InventoryEntryDetailsDrawer } from '@/features/inventory/InventoryEntryDetailsDrawer';
import { InventoryHeader } from '@/features/inventory/InventoryHeader';
import { InventorySummaryCards } from '@/features/inventory/InventorySummaryCards';
import { InventoryDataPanel } from '@/features/inventory/InventoryDataPanel';
import {
  INVENTORY_TABPANEL_ID,
  inventoryViewTabId,
  resolveAllowedInventoryView,
  viewKeys,
  type InventoryView,
} from '@/features/inventory/inventoryViews';
import { getMovementDelta } from '@/features/inventory/inventoryMovementDelta';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { onErrorToast } from '@/lib/mutationHelpers';
import { cn } from '@/lib/utils';
import { useDebouncedValue } from '@/hooks/useDebouncedValue';
import type {
  Category,
  InitialInventoryEntry,
  InventoryMovement,
  InventoryStockItem,
  ProductSearchSelection,
  UserRole,
} from '@/types';

type SearchMode = 'adjustment' | 'entry';

function isInventoryView(value: string | null): value is InventoryView {
  return value !== null && Object.hasOwn(viewKeys, value);
}

// keep the infrequently opened expiry view out of the default
// inventory shell. The tab boundary is a natural, accessible loading point.
const ExpiryRadarPanel = lazy(() =>
  import('@/features/inventory/ExpiryRadarPanel').then(module => ({
    default: module.ExpiryRadarPanel,
  }))
);

// the entry flow now includes lot and expiry controls. Keep that
// form out of the default inventory shell until an operator selects a product.
const InventoryEntryModal = lazy(() =>
  import('@/features/inventory/InventoryEntryModal').then(module => ({
    default: module.InventoryEntryModal,
  }))
);

// warranty traceability is a self-contained secondary panel. Keep
// its query + presentation code out of the already budget-sensitive inventory
// route chunk and stream it immediately after the primary inventory shell.
const SerialWarrantyLookup = lazy(() =>
  import('@/features/inventory/SerialWarrantyLookup').then(module => ({
    default: module.SerialWarrantyLookup,
  }))
);

const InventoryControlPanel = lazy(() =>
  import('@/features/inventory/InventoryControlPanel').then(module => ({
    default: module.InventoryControlPanel,
  }))
);

const InventoryTransformationsPanel = lazy(() =>
  import('@/features/inventory/InventoryTransformationsPanel').then(module => ({
    default: module.InventoryTransformationsPanel,
  }))
);

const PharmacyOperationsPanel = lazy(() =>
  import('@/features/inventory/PharmacyOperationsPanel').then(module => ({
    default: module.PharmacyOperationsPanel,
  }))
);

function canManageInventory(role: UserRole | undefined): boolean {
  return role === 'admin' || role === 'manager';
}

function mapStockItemToAdjustmentProduct(product: InventoryStockItem): InventoryAdjustmentProduct {
  return {
    id: product.id,
    name: product.name,
    sku: product.sku,
    stock: product.stock,
    minStock: product.minStock,
    tracksLots: product.tracksLots,
    tracksSerials: product.tracksSerials,
    categoryName: product.categoryName,
  };
}

function mapSearchSelectionToAdjustmentProduct(
  selection: ProductSearchSelection,
  stock: number
): InventoryAdjustmentProduct {
  return {
    id: selection.product.id,
    name: selection.product.name,
    sku: selection.product.sku,
    stock,
    minStock: selection.product.minStock,
    tracksLots: selection.product.tracksLots,
    tracksSerials: selection.product.tracksSerials,
    categoryName: selection.product.categoryName,
  };
}

function getSearchDialogCopy(
  mode: SearchMode | null,
  t: TFunction,
  currentSiteName?: string | null
): { title: string; confirmLabel: string } {
  if (mode === 'entry') {
    return {
      title: currentSiteName
        ? t('dialogs.selectProductEntryForSite', { site: currentSiteName })
        : t('dialogs.selectProductEntry'),
      confirmLabel: t('dialogs.recordEntry'),
    };
  }

  return {
    title: currentSiteName
      ? t('dialogs.selectProductAdjustForSite', { site: currentSiteName })
      : t('dialogs.selectProductAdjust'),
    confirmLabel: t('dialogs.adjustProduct'),
  };
}

export function InventoryPage() {
  const { t } = useTranslation(['inventory', 'errors']);
  const { user, tenant } = useAuth();
  const { currentSite } = useTenant();
  const toast = useToast();
  const utils = trpc.useUtils();
  const canManage = canManageInventory(user?.role);
  const pharmacyMode = tenant?.settings.businessType === 'pharmacy';
  const pharmacyContextQuery = trpc.pharmacy.context.useQuery(undefined, {
    enabled: canManage && !pharmacyMode,
    staleTime: 0,
    refetchOnMount: 'always',
  });
  // An unavailable relevance projection is not proof that regulated records
  // are absent. Keep the recovery entry point visible on an explicit query
  // failure; the panel will surface the retryable context error itself.
  const showPharmacy =
    pharmacyMode ||
    pharmacyContextQuery.data?.hasOperationalData === true ||
    (canManage && pharmacyContextQuery.error !== null && pharmacyContextQuery.error !== undefined);

  const [searchParams, setSearchParams] = useSearchParams();
  const requestedView = searchParams.get('view');
  const selectedView = isInventoryView(requestedView) ? requestedView : 'movements';
  // Derive rather than store. Both visibility rules can change under an open
  // page - a role handover on a shared workstation, or the pharmacy context
  // resolving after first paint - and a URL the actor cannot use would leave a
  // panel mounted anyway. One rule decides what the header renders and what
  // stays selected, so a deep link can never open a view the actor lacks.
  const activeView = resolveAllowedInventoryView(selectedView, { canManage, showPharmacy });
  const handleViewChange = (view: InventoryView): void => {
    setSearchParams(
      previous => {
        const next = new URLSearchParams(previous);
        if (view === 'movements') next.delete('view');
        else next.set('view', view);
        return next;
      },
      { replace: true }
    );
  };
  const [showAllMovementSites, setShowAllMovementSites] = useState(false);
  const [stockCategoryId, setStockCategoryId] = useState('');
  const [lowStockOnly, setLowStockOnly] = useState(false);
  const [stockSearch, setStockSearch] = useState('');
  const stockSearchTerm = useDebouncedValue(stockSearch.trim(), 250);
  const stockSearchPending = stockSearch.trim() !== stockSearchTerm;
  const [searchMode, setSearchMode] = useState<SearchMode | null>(null);
  const [isSearchOpen, setIsSearchOpen] = useState(false);
  const [isAdjustmentModalOpen, setIsAdjustmentModalOpen] = useState(false);
  const [adjustmentModalKey, setAdjustmentModalKey] = useState(0);
  const [entryModalKey, setEntryModalKey] = useState(0);
  const [selectedProduct, setSelectedProduct] = useState<InventoryAdjustmentProduct | null>(null);
  // row-detail Drawer for the Stock columns trimmed off the
  // default table (min stock, sell price, valuation, updated date).
  const [detailsStockItem, setDetailsStockItem] = useState<InventoryStockItem | null>(null);
  // row-detail Drawers for the Movements / Entries columns trimmed
  // off their default tables (stock-after, reference, notes / unit, normalized,
  // cost, stock-after, notes).
  const [detailsMovement, setDetailsMovement] = useState<InventoryMovement | null>(null);
  const [detailsEntry, setDetailsEntry] = useState<InitialInventoryEntry | null>(null);
  const [entrySelection, setEntrySelection] = useState<ProductSearchSelection | null>(null);
  const queryAllMovementSites = showAllMovementSites || !currentSite?.id;

  const categoriesQuery = trpc.categories.tree.useQuery();
  const sitesQuery = trpc.sites.list.useQuery(undefined, {
    // Only hit the network when the balances tab is actually opened.
    enabled: activeView === 'balances',
  });
  const movementsQuery = trpc.inventory.listMovements.useQuery(
    {
      page: 1,
      perPage: 50,
      siteId: queryAllMovementSites ? undefined : currentSite?.id,
    },
    {
      enabled: true,
    }
  );
  const stockQuery = trpc.inventory.listStock.useQuery(
    {
      page: 1,
      perPage: 100,
      search: stockSearchTerm || undefined,
      categoryId: stockCategoryId || undefined,
      lowStockOnly,
    },
    { placeholderData: keepPreviousData }
  );
  const stockRefreshing = stockQuery.isPlaceholderData || stockSearchPending;
  const serialCatalogQuery = trpc.productSerials.hasTrackedProducts.useQuery(undefined, {
    staleTime: 0,
    refetchOnMount: 'always',
  });
  const entriesQuery = trpc.inventory.listEntries.useQuery({
    page: 1,
    perPage: 50,
  });

  const adjustStockMutation = useCriticalMutation('inventory.adjustStock', {
    onSuccess: async () => {
      await Promise.all([
        utils.inventory.listMovements.invalidate(),
        utils.inventory.listStock.invalidate(),
        utils.inventory.listBalancesBySite.invalidate(),
        utils.products.list.invalidate(),
        utils.products.search.invalidate(),
      ]);
      setIsAdjustmentModalOpen(false);
      setSelectedProduct(null);
      toast.success({ title: t('toast.adjustSuccess') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'inventory:toast.adjustError' }),
  });

  const recordEntryMutation = trpc.inventory.recordEntry.useMutation({
    onSuccess: async () => {
      await Promise.all([
        utils.inventory.listEntries.invalidate(),
        utils.inventory.listMovements.invalidate(),
        utils.inventory.listStock.invalidate(),
        utils.inventory.listBalancesBySite.invalidate(),
        utils.products.list.invalidate(),
        utils.products.search.invalidate(),
      ]);
      setEntrySelection(null);
      setIsSearchOpen(false);
      toast.success({ title: t('toast.entrySuccess') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'inventory:toast.entryError' }),
  });

  const receiveLotMutation = useCriticalMutation('inventoryLots.receive', {
    onSuccess: async () => {
      await Promise.all([
        utils.inventoryLots.list.invalidate(),
        utils.inventoryLots.expiring.invalidate(),
        utils.inventory.listMovements.invalidate(),
        utils.inventory.listStock.invalidate(),
        utils.inventory.listBalancesBySite.invalidate(),
        utils.products.list.invalidate(),
        utils.products.search.invalidate(),
      ]);
      setEntrySelection(null);
      setIsSearchOpen(false);
      toast.success({ title: t('toast.lotSuccess') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'inventory:toast.lotError' }),
  });

  const receiveSerialsMutation = trpc.productSerials.receive.useMutation({
    onSuccess: async () => {
      await Promise.all([
        utils.productSerials.list.invalidate(),
        utils.productSerials.lookup.invalidate(),
        utils.inventoryLots.list.invalidate(),
        utils.inventoryLots.expiring.invalidate(),
        utils.inventory.listMovements.invalidate(),
        utils.inventory.listStock.invalidate(),
        utils.inventory.listBalancesBySite.invalidate(),
        utils.products.list.invalidate(),
        utils.products.search.invalidate(),
      ]);
      setEntrySelection(null);
      setIsSearchOpen(false);
      toast.success({ title: t('toast.serialSuccess') });
    },
    onError: onErrorToast(toast, t, { titleKey: 'inventory:toast.serialError' }),
  });

  const categories = (categoriesQuery.data?.items ?? []) as Category[];
  const movements = (movementsQuery.data?.items ?? []) as InventoryMovement[];
  const stockItems = (stockQuery.data?.items ?? []) as InventoryStockItem[];
  const entries = (entriesQuery.data?.items ?? []) as InitialInventoryEntry[];
  const stockSummary = stockQuery.data?.summary;
  const recentInbound = movements
    .map(getMovementDelta)
    .filter(delta => delta > 0)
    .reduce((sum, delta) => sum + delta, 0);
  const recentOutbound = movements
    .map(getMovementDelta)
    .filter(delta => delta < 0)
    .reduce((sum, delta) => sum + Math.abs(delta), 0);

  const openSearchDialog = (mode: SearchMode) => {
    setSearchMode(mode);
    setIsSearchOpen(true);
  };

  const openAdjustmentModal = (product: InventoryAdjustmentProduct) => {
    setSelectedProduct(product);
    setAdjustmentModalKey(current => current + 1);
    setIsAdjustmentModalOpen(true);
  };

  // The catalog shows the business total; an adjustment starts from the stock this terminal sees.
  const openAdjustmentFromSearch = async (selection: ProductSearchSelection) => {
    try {
      const { stock } = await utils.inventory.productStock.fetch(
        { productId: selection.product.id },
        { staleTime: 0 }
      );
      openAdjustmentModal(mapSearchSelectionToAdjustmentProduct(selection, stock));
    } catch (stockError) {
      onErrorToast(toast, t, { titleKey: 'inventory:toast.adjustError' })(stockError);
    }
  };

  const openEntryModal = (selection: ProductSearchSelection) => {
    recordEntryMutation.reset();
    receiveLotMutation.reset();
    receiveSerialsMutation.reset();
    setEntrySelection(selection);
    setEntryModalKey(current => current + 1);
  };

  const closeEntryModal = () => {
    setEntrySelection(null);
    recordEntryMutation.reset();
    receiveLotMutation.reset();
    receiveSerialsMutation.reset();
  };

  const handleAdjustmentSubmit = async (values: InventoryAdjustmentFormValues) => {
    if (!selectedProduct) {
      return;
    }

    await adjustStockMutation.mutateAsync({
      productId: selectedProduct.id,
      newStock: values.newStock,
      notes: values.notes.trim(),
    });
  };

  const handleEntrySubmit = async (values: InventoryEntryFormValues) => {
    if (!entrySelection) {
      return;
    }

    if (entrySelection.product.tracksSerials) {
      if (!currentSite?.id) return;
      try {
        await receiveSerialsMutation.mutateAsync({
          siteId: currentSite.id,
          productId: entrySelection.product.id,
          serialNumbers: parseSerialNumbers(values.serialNumbers),
          unitCost: values.cost,
          warrantyExpiresAt: values.warrantyExpiresAt || null,
          notes: values.notes || undefined,
        });
      } catch {
        // Error surfaced via onErrorToast and InventoryEntryModal error prop.
      }
      return;
    }

    if (entrySelection.product.tracksLots) {
      if (!currentSite?.id) return;
      await receiveLotMutation.mutateAsync({
        siteId: currentSite.id,
        productId: entrySelection.product.id,
        lotNumber: values.lotNumber,
        expiresAt: values.expiresAt || null,
        quantity: values.quantity * entrySelection.unit.equivalence,
        unitCost: values.cost,
        notes: values.notes || undefined,
      });
      return;
    }

    await recordEntryMutation.mutateAsync({
      productId: entrySelection.product.id,
      unitId: entrySelection.unit.unitId,
      mode: values.mode,
      quantity: values.quantity,
      cost: values.cost,
      notes: values.notes || undefined,
    });
    setEntrySelection(null);
  };

  const searchDialogCopy = getSearchDialogCopy(searchMode, t, currentSite?.name);

  // Rediseño §10 — los filtros de la vista de stock se renderizan dentro de su
  // propio card (vía InventoryDataPanel) en lugar de flotar como un card aparte.
  const stockFilters = (
    <div className="flex flex-col gap-4 md:flex-row md:items-end">
      <div className="pv-field md:min-w-64">
        <label htmlFor="inventory-stock-category" className="label">
          {t('stock.category')}
        </label>
        <select
          id="inventory-stock-category"
          className="pv-input"
          value={stockCategoryId}
          onChange={event => setStockCategoryId(event.target.value)}
        >
          <option value="">{t('stock.allCategories')}</option>
          {categories.map(category => (
            <option key={category.id} value={category.id}>
              {category.name}
            </option>
          ))}
        </select>
      </div>

      <button
        type="button"
        role="switch"
        aria-checked={lowStockOnly}
        onClick={() => setLowStockOnly(current => !current)}
        className="inline-flex min-h-[44px] items-center gap-3 rounded-xl px-1 text-sm text-secondary-700 md:pb-2.5"
      >
        <span className={cn('pv-switch', lowStockOnly && 'on')} aria-hidden="true" />
        {t('stock.lowStockOnly')}
      </button>
    </div>
  );

  const movementFilters = (
    <div className="pv-field max-w-sm">
      <label htmlFor="inventory-movement-site-scope" className="label">
        {t('movements.siteScope')}
      </label>
      <select
        id="inventory-movement-site-scope"
        className="pv-input"
        value={queryAllMovementSites ? 'all' : 'current'}
        onChange={event => setShowAllMovementSites(event.target.value === 'all')}
      >
        <option value="current" disabled={!currentSite?.id}>
          {currentSite?.name
            ? t('movements.currentSite', { site: currentSite.name })
            : t('movements.currentSiteUnavailable')}
        </option>
        <option value="all">{t('movements.allSites')}</option>
      </select>
    </div>
  );

  return (
    <div className="space-y-6">
      <InventoryHeader
        activeView={activeView}
        canManage={canManage}
        showPharmacy={showPharmacy}
        onViewChange={handleViewChange}
        onNewEntry={() => openSearchDialog('entry')}
        onNewAdjustment={() => openSearchDialog('adjustment')}
      />

      <InventorySummaryCards
        isLoading={stockQuery.isLoading || stockRefreshing}
        totalUnits={stockSummary?.totalUnits ?? 0}
        totalValue={stockSummary?.totalValue ?? 0}
        lowStockCount={stockSummary?.lowStockCount ?? 0}
        recentInbound={recentInbound}
        recentOutbound={recentOutbound}
      />

      {serialCatalogQuery.data?.hasTrackedProducts === true && (
        <Suspense fallback={null}>
          <SerialWarrantyLookup />
        </Suspense>
      )}

      <div
        id={INVENTORY_TABPANEL_ID}
        role="tabpanel"
        aria-labelledby={inventoryViewTabId(activeView)}
      >
        {activeView === 'balances' && (
          <InventoryBalancesPanel
            sites={sitesQuery.data?.items ?? []}
            sitesLoading={sitesQuery.isLoading}
          />
        )}

        {/* expiry radar; self-contained queries fire on mount. */}
        {activeView === 'expiry' && (
          <Suspense
            fallback={
              <div className="card p-6 text-sm text-secondary-600" role="status">
                {t('expiry.loading')}
              </div>
            }
          >
            <ExpiryRadarPanel />
          </Suspense>
        )}

        {activeView === 'controls' && (
          <Suspense
            fallback={
              <div className="card p-6 text-sm text-secondary-600" role="status">
                {t('controls.loading')}
              </div>
            }
          >
            <InventoryControlPanel currentSite={currentSite} />
          </Suspense>
        )}

        {activeView === 'transformations' && (
          <Suspense
            fallback={
              <div className="card p-6 text-sm text-secondary-600" role="status">
                {t('transformations.loading')}
              </div>
            }
          >
            <InventoryTransformationsPanel siteId={currentSite?.id ?? null} />
          </Suspense>
        )}

        {activeView === 'pharmacy' && showPharmacy && (
          <Suspense
            fallback={
              <div className="card p-6 text-sm text-secondary-600" role="status">
                {t('pharmacy.loading')}
              </div>
            }
          >
            <PharmacyOperationsPanel />
          </Suspense>
        )}

        {activeView !== 'balances' &&
          activeView !== 'controls' &&
          activeView !== 'expiry' &&
          activeView !== 'transformations' &&
          activeView !== 'pharmacy' && (
            <InventoryDataPanel
              activeView={activeView}
              entriesLoading={entriesQuery.isLoading}
              movementsLoading={movementsQuery.isLoading}
              movementsError={movementsQuery.error?.message ?? null}
              onRetryMovements={() => {
                void movementsQuery.refetch();
              }}
              stockLoading={stockQuery.isLoading}
              stockError={stockQuery.error?.message ?? null}
              onRetryStock={() => {
                void stockQuery.refetch();
              }}
              entriesError={entriesQuery.error?.message ?? null}
              onRetryEntries={() => {
                void entriesQuery.refetch();
              }}
              movements={movements}
              stockItems={stockItems}
              stockSearch={stockSearch}
              onStockSearchChange={setStockSearch}
              stockBusy={stockRefreshing}
              entries={entries}
              canManage={canManage}
              onAdjust={product => openAdjustmentModal(mapStockItemToAdjustmentProduct(product))}
              onViewStockDetails={setDetailsStockItem}
              onViewMovementDetails={setDetailsMovement}
              onViewEntryDetails={setDetailsEntry}
              movementFilters={movementFilters}
              stockFilters={stockFilters}
            />
          )}
      </div>

      <ProductSearchDialog
        isOpen={isSearchOpen}
        onClose={() => {
          setIsSearchOpen(false);
          setSearchMode(null);
        }}
        categories={categories}
        title={searchDialogCopy.title}
        confirmLabel={searchDialogCopy.confirmLabel}
        stockTrackedOnly
        onSelect={selection => {
          setIsSearchOpen(false);

          if (searchMode === 'entry') {
            openEntryModal(selection);
            return;
          }

          void openAdjustmentFromSearch(selection);
        }}
      />

      <InventoryAdjustmentModal
        key={`${selectedProduct?.id ?? 'inventory-adjustment'}-${adjustmentModalKey}`}
        isOpen={isAdjustmentModalOpen}
        product={selectedProduct}
        siteName={currentSite?.name}
        isSaving={adjustStockMutation.isPending}
        error={adjustStockMutation.error?.message ?? null}
        onClose={() => {
          setIsAdjustmentModalOpen(false);
          setSelectedProduct(null);
        }}
        onSubmit={handleAdjustmentSubmit}
      />

      <InventoryStockDetailsDrawer
        item={detailsStockItem}
        onClose={() => setDetailsStockItem(null)}
        onAdjust={
          canManage
            ? item => {
                setDetailsStockItem(null);
                openAdjustmentModal(mapStockItemToAdjustmentProduct(item));
              }
            : undefined
        }
      />

      <InventoryMovementDetailsDrawer
        item={detailsMovement}
        onClose={() => setDetailsMovement(null)}
      />

      <InventoryEntryDetailsDrawer item={detailsEntry} onClose={() => setDetailsEntry(null)} />

      {entrySelection && (
        <Suspense fallback={null}>
          <InventoryEntryModal
            key={`${entrySelection.product.id}-${entryModalKey}`}
            isOpen
            selection={entrySelection}
            siteId={currentSite?.id}
            siteName={currentSite?.name}
            isSaving={
              recordEntryMutation.isPending ||
              receiveLotMutation.isPending ||
              receiveSerialsMutation.isPending
            }
            error={
              entrySelection.product.tracksSerials
                ? receiveSerialsMutation.error
                  ? translateServerError(receiveSerialsMutation.error, t, t('toast.serialError'))
                  : null
                : entrySelection.product.tracksLots
                  ? (receiveLotMutation.error?.message ?? null)
                  : (recordEntryMutation.error?.message ?? null)
            }
            onClose={closeEntryModal}
            onSubmit={handleEntrySubmit}
          />
        </Suspense>
      )}

      {/* Rediseño §10 — un único callout discreto al pie consolida las notas:
          el aviso de permisos (solo cuando el rol no puede gestionar) y la nota
          de sincronización de totales, en vez de dos paneles separados. */}
      <div className="surface-panel-muted space-y-2 text-sm text-secondary-600">
        {!canManage && <p className="font-medium text-warning-700">{t('page.permissionNote')}</p>}
        <p>{t('page.stockNote')}</p>
      </div>
    </div>
  );
}
