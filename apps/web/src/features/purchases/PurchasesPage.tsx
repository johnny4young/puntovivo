import { lazy, Suspense, useEffect, useState } from 'react';
import { FileCode2, ScanLine, Search } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { ProductSearchDialog } from '@/components/dialogs/ProductSearchDialog';
import { useToast } from '@/components/feedback/ToastProvider';
import { useAuth } from '@/features/auth/AuthProvider';
import { InvoiceOcrDialog } from '@/features/ai-invoice-ocr';
import { useAiFeatureFlag } from '@/features/ai-shared';
import { PurchaseCartTable } from '@/features/purchases/PurchaseCartTable';
import { PurchasesCheckoutPanel } from '@/features/purchases/PurchasesCheckoutPanel';
import { PurchaseDetailsModal } from '@/features/purchases/PurchaseDetailsModal';
import {
  PurchaseFinalizeModal,
  type PurchaseFinalizeValues,
} from '@/features/purchases/PurchaseFinalizeModal';
import {
  PurchasesHistoryTable,
  type PurchaseFiscalStatusFilter,
} from '@/features/purchases/PurchasesHistoryTable';
import type { SupplierXmlImportResult } from '@/features/purchases/SupplierXmlImportModal';

const LazySupplierXmlImportModal = lazy(
  () => import('@/features/purchases/SupplierXmlImportModal')
);
import {
  getPurchaseCartSummary,
  hasCompletePurchaseSerials,
  mergePurchaseCartItem,
  updatePurchaseCartSerialNumbers,
  updatePurchaseCartItem,
  type PurchaseCartItem,
} from '@/features/purchases/purchaseCart';
import { useTenant } from '@/features/tenant/TenantProvider';
import { invalidateGroups } from '@/lib/invalidateGroups';
import { onErrorToast } from '@/lib/mutationHelpers';
import { sumBy } from '@/lib/numbers';
import { trpc } from '@/lib/trpc';
import { translateServerError } from '@/lib/translateServerError';
import { useCriticalMutation } from '@/lib/useCriticalMutation';
import { formatCurrency } from '@/lib/utils';
import { isTaskActivationKey, useTaskMeasurementController } from '@/lib/taskMeasurement';
import type { Category, Provider, Purchase } from '@/types';
import { parseSerialNumbers } from '@/features/inventory/serialNumbers';

interface PurchaseDialogState {
  purchaseId: string;
  initialMode: 'details' | 'return';
}

export function PurchasesPage() {
  const { t } = useTranslation(['purchases', 'errors', 'purchaseFiscal']);
  const utils = trpc.useUtils();
  const toast = useToast();
  const { user } = useAuth();
  const { currentSite } = useTenant();
  const stockReceiptMeasurement = useTaskMeasurementController();
  const [activeTab, setActiveTab] = useState<'history' | 'new'>('history');
  const [fiscalStatusFilter, setFiscalStatusFilter] = useState<PurchaseFiscalStatusFilter>('');
  const [cartItems, setCartItems] = useState<PurchaseCartItem[]>([]);
  const [isProductSearchOpen, setIsProductSearchOpen] = useState(false);
  const [isInvoiceOcrV2Open, setIsInvoiceOcrV2Open] = useState(false);
  const [isXmlImportOpen, setIsXmlImportOpen] = useState(false);
  const [attachedXml, setAttachedXml] = useState<{
    rawXml: string;
    invoiceNumber: string;
    providerId?: string | undefined;
  } | null>(null);
  const invoiceOcrV2 = useAiFeatureFlag('invoiceOcr');
  const [isFinalizeModalOpen, setIsFinalizeModalOpen] = useState(false);
  const [finalizeModalKey, setFinalizeModalKey] = useState(0);
  const [selectedPurchaseDialog, setSelectedPurchaseDialog] = useState<PurchaseDialogState | null>(
    null
  );
  const [purchaseError, setPurchaseError] = useState<string | null>(null);

  useEffect(() => {
    stockReceiptMeasurement.ensure('receive_stock');
    stockReceiptMeasurement.markUsableControl();
  }, [stockReceiptMeasurement]);

  const purchasesQuery = trpc.purchases.list.useQuery({
    page: 1,
    perPage: 50,
    ...(fiscalStatusFilter ? { fiscalStatus: fiscalStatusFilter } : {}),
  });
  const providersQuery = trpc.providers.list.useQuery({ page: 1, perPage: 100 });
  const categoriesQuery = trpc.categories.tree.useQuery();

  const createMutation = useCriticalMutation('purchases.create', {
    onSuccess: async (_data, variables) => {
      await invalidateGroups(utils, [
        u => u.purchases.list,
        u => u.inventory.listMovements,
        u => u.inventory.listBalancesBySite,
        u => u.inventory.listStock,
        u => u.products.list,
        u => u.products.search,
        u => u.productSerials.list,
        u => u.productSerials.lookup,
        u => u.inventoryLots.list,
        u => u.inventoryLots.expiring,
      ]);
      setCartItems([]);
      setAttachedXml(null);
      setPurchaseError(null);
      setIsFinalizeModalOpen(false);
      stockReceiptMeasurement.finish('success');
      toast.success({
        title: t('toast.success'),
        description: `${variables.items.length} ${t('toast.successDetail')}`,
      });
    },
    onError: onErrorToast(toast, t),
  });

  const draftSummary = getPurchaseCartSummary(cartItems);
  const serialsComplete = hasCompletePurchaseSerials(cartItems);
  const purchases = (purchasesQuery.data?.items ?? []) as Purchase[];
  const providers = ((providersQuery.data?.items ?? []) as Provider[]).filter(
    provider => provider.isActive
  );
  const categories = (categoriesQuery.data?.items ?? []) as Category[];
  const canManageReturns = user?.role === 'admin' || user?.role === 'manager';
  const completedPurchases = purchases.filter(purchase => purchase.status === 'completed');
  const purchaseTotals = {
    recentTotal: sumBy(completedPurchases, purchase => purchase.total),
    providerCount: new Set(completedPurchases.map(purchase => purchase.providerId)).size,
  };

  const handleOpenPurchaseDetails = (purchaseId: string) => {
    setSelectedPurchaseDialog({ purchaseId, initialMode: 'details' });
  };

  const handleOpenPurchaseReturn = (purchaseId: string) => {
    setSelectedPurchaseDialog({ purchaseId, initialMode: 'return' });
  };

  const handleProductSelect = (selection: Parameters<typeof mergePurchaseCartItem>[1]) => {
    setCartItems(currentItems => mergePurchaseCartItem(currentItems, selection));
    setActiveTab('new');
    stockReceiptMeasurement.markFirstProgress();
    setPurchaseError(null);
  };

  const handleOpenProductSearch = () => {
    stockReceiptMeasurement.ensure('receive_stock');
    stockReceiptMeasurement.markUsableControl();
    setIsProductSearchOpen(true);
  };

  const handleOpenInvoiceOcr = () => {
    stockReceiptMeasurement.ensure('receive_stock');
    stockReceiptMeasurement.markUsableControl();
    setIsInvoiceOcrV2Open(true);
  };

  const handleQuantityChange = (itemKey: string, quantity: number) => {
    setCartItems(currentItems =>
      currentItems.map(item =>
        item.key === itemKey ? updatePurchaseCartItem(item, { quantity }) : item
      )
    );
  };

  const handleCostChange = (itemKey: string, costPerUnit: number) => {
    setCartItems(currentItems =>
      currentItems.map(item =>
        item.key === itemKey ? updatePurchaseCartItem(item, { costPerUnit }) : item
      )
    );
  };

  const handleSerialNumbersChange = (itemKey: string, serialNumbers: string) => {
    setCartItems(currentItems =>
      currentItems.map(item =>
        item.key === itemKey ? updatePurchaseCartSerialNumbers(item, serialNumbers) : item
      )
    );
  };

  const handleRemoveItem = (itemKey: string) => {
    stockReceiptMeasurement.recordBacktrack();
    setCartItems(currentItems => currentItems.filter(item => item.key !== itemKey));
  };

  const handleClearCart = () => {
    if (cartItems.length > 0) {
      stockReceiptMeasurement.recordBacktrack();
    }
    setCartItems([]);
    setAttachedXml(null);
  };

  const handleApplySupplierXml = ({ rawXml, parsed }: SupplierXmlImportResult) => {
    const byKey = new Map<string, PurchaseCartItem>();
    for (const line of parsed.lines) {
      if (!line.matchedProduct || !line.matchedUnit) continue;
      const key = `${line.matchedProduct.id}:${line.matchedUnit.id}`;
      const existing = byKey.get(key);
      if (existing) {
        byKey.set(key, {
          ...existing,
          quantity: existing.quantity + line.quantity,
        });
      } else {
        byKey.set(key, {
          key,
          productId: line.matchedProduct.id,
          productName: line.matchedProduct.name,
          productSku: line.matchedProduct.sku ?? '',
          unitId: line.matchedUnit.id,
          unitName: line.matchedUnit.abbreviation || line.matchedUnit.name,
          unitEquivalence: 1,
          quantity: line.quantity,
          costPerUnit: line.netUnitPrice,
          currentStock: 0,
          tracksLots: false,
          tracksSerials: false,
          serialNumbers: '',
        });
      }
    }
    setCartItems(Array.from(byKey.values()));
    setAttachedXml({
      rawXml,
      invoiceNumber: parsed.invoiceNumber,
      providerId: parsed.matchedProvider?.id,
    });
    setActiveTab('new');
    setPurchaseError(null);
  };

  const handleOpenFinalizeModal = () => {
    if (!currentSite || cartItems.length === 0 || !serialsComplete) {
      return;
    }

    setPurchaseError(null);
    setFinalizeModalKey(current => current + 1);
    setIsFinalizeModalOpen(true);
  };

  const handleFinalize = async (values: PurchaseFinalizeValues) => {
    try {
      await createMutation.mutateAsync({
        providerId: values.providerId,
        items: cartItems.map(item => ({
          productId: item.productId,
          unitId: item.unitId,
          quantity: item.quantity,
          costPerUnit: item.costPerUnit,
          ...(item.tracksSerials ? { serialNumbers: parseSerialNumbers(item.serialNumbers) } : {}),
          ...(item.tracksLots ? { lotReceipts: values.lotReceiptsByItemKey[item.key] } : {}),
        })),
        notes: values.notes || undefined,
        documentType: values.documentType === '' ? undefined : values.documentType,
        documentNumber: values.documentNumber.trim() || undefined,
        ...(attachedXml ? { supplierXml: attachedXml.rawXml } : {}),
      });
    } catch {
      stockReceiptMeasurement.recordValidationError();
      setPurchaseError(t('toast.error'));
    }
  };

  return (
    <div
      className="contents"
      data-task-measurement="receive_stock"
      onPointerDownCapture={() => stockReceiptMeasurement.recordInteraction()}
      onKeyDownCapture={event => {
        if (isTaskActivationKey(event.key)) {
          stockReceiptMeasurement.recordInteraction();
        }
      }}
    >
      <div className="space-y-6">
        <div className="flex flex-col gap-4 lg:flex-row lg:items-center lg:justify-between">
          <h1 data-shell-title className="text-2xl font-bold text-secondary-900">
            {t('page.title')}
          </h1>

          <div className="flex flex-wrap items-center gap-3">
            <div
              role="tablist"
              aria-label={t('page.title')}
              className="segmented-control"
              data-testid="purchases-tabs"
            >
              <button
                type="button"
                role="tab"
                id="purchases-tab-history"
                aria-selected={activeTab === 'history'}
                aria-controls="purchases-tabpanel"
                data-testid="purchases-tab-history"
                className={`segmented-tab ${activeTab === 'history' ? 'segmented-tab-active' : ''}`}
                onClick={() => setActiveTab('history')}
              >
                {t('page.tabs.history')}
              </button>
              <button
                type="button"
                role="tab"
                id="purchases-tab-new"
                aria-selected={activeTab === 'new'}
                aria-controls="purchases-tabpanel"
                data-testid="purchases-tab-new"
                className={`segmented-tab flex items-center gap-1.5 ${activeTab === 'new' ? 'segmented-tab-active' : ''}`}
                onClick={() => setActiveTab('new')}
              >
                <span>{t('page.tabs.newPurchase')}</span>
                {cartItems.length > 0 && (
                  <span className="inline-flex min-w-5 items-center justify-center rounded-full bg-primary px-1.5 text-[11px] font-bold text-primary-foreground">
                    {cartItems.length}
                  </span>
                )}
              </button>
            </div>
            <button
              type="button"
              className="btn-primary flex items-center gap-2"
              onClick={handleOpenProductSearch}
            >
              <Search className="h-4 w-4" aria-hidden="true" />
              {t('checkout.addProduct')}
            </button>
            {canManageReturns && (
              <button
                type="button"
                className="btn-outline flex items-center gap-2"
                onClick={() => setIsXmlImportOpen(true)}
                data-testid="purchases-open-xml-import"
              >
                <FileCode2 className="h-4 w-4" aria-hidden="true" />
                <span>{t('purchaseFiscal:xmlImport.triggerButton')}</span>
              </button>
            )}
            {canManageReturns && invoiceOcrV2.enabled && (
              <button
                type="button"
                className="btn-outline flex items-center gap-2"
                onClick={handleOpenInvoiceOcr}
                data-testid="purchases-open-ocr"
              >
                <ScanLine className="h-4 w-4" aria-hidden="true" />
                <span>{t('checkout.openOcr')}</span>
              </button>
            )}
          </div>
        </div>

        <div className="grid gap-4 md:grid-cols-4">
          <div className="card p-4">
            <p className="text-sm text-secondary-500">{t('page.completed')}</p>
            <p className="mt-1 text-2xl font-bold text-secondary-900">
              {completedPurchases.length}
            </p>
          </div>
          <div className="card p-4">
            <p className="text-sm text-secondary-500">{t('page.recentSpend')}</p>
            <p className="mt-1 text-2xl font-bold text-secondary-900">
              {formatCurrency(purchaseTotals.recentTotal)}
            </p>
          </div>
          <div className="card p-4">
            <p className="text-sm text-secondary-500">{t('page.providersUsed')}</p>
            <p className="mt-1 text-2xl font-bold text-secondary-900">
              {purchaseTotals.providerCount}
            </p>
          </div>
          <div className="card p-4">
            <p className="text-sm text-secondary-500">{t('page.draftTotal')}</p>
            <p className="mt-1 text-2xl font-bold text-primary-700">
              {formatCurrency(draftSummary.total)}
            </p>
          </div>
        </div>

        {!currentSite && (
          <div className="rounded-xl border border-warning-300 bg-warning-50 px-4 py-4 text-sm text-warning-700">
            {t('page.noSiteWarning')}
          </div>
        )}

        <div id="purchases-tabpanel" role="tabpanel" aria-labelledby={`purchases-tab-${activeTab}`}>
          {activeTab === 'new' ? (
            <div className="grid gap-6 xl:grid-cols-[minmax(0,2fr)_340px]">
              <div className="card p-6">
                <div className="mb-4 flex items-center justify-between">
                  <div>
                    <h2 className="text-lg font-semibold text-secondary-900">
                      {t('checkout.kicker')}
                    </h2>
                    <p className="text-sm text-secondary-500">{t('checkout.description')}</p>
                  </div>
                  <button
                    type="button"
                    className="btn-ghost"
                    onClick={handleClearCart}
                    disabled={cartItems.length === 0}
                  >
                    {t('checkout.clear')}
                  </button>
                </div>

                {attachedXml && (
                  <div className="mb-4 flex flex-wrap items-center justify-between gap-2 rounded-xl border border-primary-200 bg-primary-50 px-4 py-2.5 text-sm text-primary-800">
                    <span>
                      {t('purchaseFiscal:xmlImport.attachedBanner', {
                        invoice: attachedXml.invoiceNumber,
                      })}
                    </span>
                    <button
                      type="button"
                      className="btn-ghost text-xs"
                      onClick={() => setAttachedXml(null)}
                    >
                      {t('purchaseFiscal:xmlImport.clearAttached')}
                    </button>
                  </div>
                )}

                <PurchaseCartTable
                  items={cartItems}
                  onQuantityChange={handleQuantityChange}
                  onCostChange={handleCostChange}
                  onSerialNumbersChange={handleSerialNumbersChange}
                  onRemove={handleRemoveItem}
                />
                {purchaseError && (
                  <p role="alert" className="mt-4 text-sm text-danger-500">
                    {purchaseError}
                  </p>
                )}
              </div>

              <PurchasesCheckoutPanel
                currentSite={currentSite}
                draftSummary={draftSummary}
                canFinalize={!!currentSite && cartItems.length > 0 && serialsComplete}
                onOpenSearch={handleOpenProductSearch}
                onFinalize={handleOpenFinalizeModal}
              />
            </div>
          ) : (
            <PurchasesHistoryTable
              purchases={purchases}
              isLoading={purchasesQuery.isLoading}
              error={
                purchasesQuery.error
                  ? translateServerError(purchasesQuery.error, t, t('errors:server.unknown'))
                  : null
              }
              onRetry={() => {
                void purchasesQuery.refetch();
              }}
              canManageReturns={canManageReturns}
              fiscalStatusFilter={fiscalStatusFilter}
              onFiscalStatusFilterChange={setFiscalStatusFilter}
              onView={handleOpenPurchaseDetails}
              onReturn={handleOpenPurchaseReturn}
            />
          )}
        </div>
      </div>

      <ProductSearchDialog
        isOpen={isProductSearchOpen}
        onClose={() => setIsProductSearchOpen(false)}
        onSelect={handleProductSelect}
        categories={categories}
        providers={providers}
        title={t('dialog.addProduct')}
        confirmLabel={t('dialog.addButton')}
        stockTrackedOnly
        priceMode="cost"
      />

      <PurchaseFinalizeModal
        key={finalizeModalKey}
        isOpen={isFinalizeModalOpen}
        total={draftSummary.total}
        providers={providers}
        items={cartItems}
        initialProviderId={attachedXml?.providerId}
        initialDocumentType={attachedXml ? 'invoice' : undefined}
        initialDocumentNumber={attachedXml?.invoiceNumber}
        isSaving={createMutation.isPending}
        error={purchaseError}
        onClose={() => setIsFinalizeModalOpen(false)}
        onSubmit={handleFinalize}
        onInvalid={() => stockReceiptMeasurement.recordValidationError()}
      />

      {isXmlImportOpen && (
        <Suspense fallback={null}>
          <LazySupplierXmlImportModal
            isOpen={isXmlImportOpen}
            onClose={() => setIsXmlImportOpen(false)}
            onApply={handleApplySupplierXml}
          />
        </Suspense>
      )}

      <PurchaseDetailsModal
        key={
          selectedPurchaseDialog
            ? `${selectedPurchaseDialog.purchaseId}:${selectedPurchaseDialog.initialMode}`
            : 'purchase-details'
        }
        purchaseId={selectedPurchaseDialog?.purchaseId ?? null}
        isOpen={selectedPurchaseDialog !== null}
        initialMode={selectedPurchaseDialog?.initialMode ?? 'details'}
        onClose={() => setSelectedPurchaseDialog(null)}
      />

      <InvoiceOcrDialog
        open={isInvoiceOcrV2Open}
        providers={providers}
        onClose={() => setIsInvoiceOcrV2Open(false)}
        onConfirmed={() => {
          void purchasesQuery.refetch();
          setIsInvoiceOcrV2Open(false);
          stockReceiptMeasurement.finish('success');
        }}
      />
    </div>
  );
}
