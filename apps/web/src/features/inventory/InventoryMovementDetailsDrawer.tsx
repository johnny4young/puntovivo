/**
 * Inventory Movement detail Drawer.
 *
 * Slide-over holding the Movements-table detail fields, clickable source
 * document link (sale, purchase, transfer, return), and associated lot cards
 * with audited unit-cost adjustment for untouched lots.
 *
 * @module features/inventory/InventoryMovementDetailsDrawer
 */
import { lazy, Suspense, useCallback, useState, type ReactNode } from 'react';
import { useNavigate } from 'react-router';
import { useTranslation } from 'react-i18next';
import { ArrowUpRight } from 'lucide-react';
import { formatSystemNote } from '@/lib/systemNotes';
import { Drawer } from '@/components/feedback/Drawer';
import { Badge } from '@/components/ui';
import { trpc } from '@/lib/trpc';
import { cn, formatCurrency, formatDateTime, formatNumber } from '@/lib/utils';
import type { InventoryMovement } from '@/types';
import { movementBadgeTones } from '@/features/inventory/inventoryMovementColumns';
import { getMovementDelta } from './inventoryMovementDelta';
import type { LotUnitCostTarget } from './LotUnitCostAdjustmentModal';

const LazySaleDetailsModal = lazy(() =>
  import('@/features/sales/SaleDetailsModal').then(m => ({ default: m.SaleDetailsModal }))
);
const LazyPurchaseDetailsModal = lazy(() =>
  import('@/features/purchases/PurchaseDetailsModal').then(m => ({
    default: m.PurchaseDetailsModal,
  }))
);
const LazyInventoryTransferDetailsModal = lazy(() =>
  import('@/features/inventory/InventoryTransferDetailsModal').then(m => ({
    default: m.InventoryTransferDetailsModal,
  }))
);
const LazyLotUnitCostAdjustmentModal = lazy(() =>
  import('@/features/inventory/LotUnitCostAdjustmentModal').then(m => ({
    default: m.LotUnitCostAdjustmentModal,
  }))
);

type ActiveSourceModal =
  | { kind: 'sale'; id: string }
  | { kind: 'purchase'; id: string }
  | { kind: 'transfer'; id: string };

export interface InventoryMovementDetailsDrawerProps {
  /** The movement row to detail. `null` keeps the Drawer closed. */
  item: InventoryMovement | null;
  /** Close the Drawer (ESC / backdrop / close button). */
  onClose: () => void;
}

/** One label/value row in the read-only detail list. */
function DetailField({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="flex items-start justify-between gap-4 border-b border-line/60 py-2 last:border-0">
      <dt className="text-sm text-secondary-500">{label}</dt>
      <dd className="text-right text-sm font-medium text-secondary-900">{value}</dd>
    </div>
  );
}

export function InventoryMovementDetailsDrawer({
  item,
  onClose,
}: InventoryMovementDetailsDrawerProps) {
  const { t } = useTranslation('inventory');
  const navigate = useNavigate();
  const [activeModal, setActiveModal] = useState<ActiveSourceModal | null>(null);
  const [adjustingLot, setAdjustingLot] = useState<LotUnitCostTarget | null>(null);

  const sourceQuery = trpc.inventory.resolveMovementSource.useQuery(
    { movementId: item?.id ?? '' },
    { enabled: Boolean(item) }
  );

  const handleClose = useCallback(() => {
    setActiveModal(null);
    setAdjustingLot(null);
    onClose();
  }, [onClose]);

  const handleExchangeStarted = useCallback(() => {
    setActiveModal(null);
    setAdjustingLot(null);
    onClose();
    navigate('/sales');
  }, [navigate, onClose]);

  const resolvedSource = sourceQuery.data?.source ?? null;
  const resolvedLots = sourceQuery.data?.lots ?? [];

  const handleOpenSource = useCallback(() => {
    if (!resolvedSource || !resolvedSource.canOpen) return;
    if (resolvedSource.kind === 'sale') {
      setActiveModal({ kind: 'sale', id: resolvedSource.id });
    } else if (resolvedSource.kind === 'purchase') {
      setActiveModal({ kind: 'purchase', id: resolvedSource.id });
    } else if (resolvedSource.kind === 'transfer') {
      setActiveModal({ kind: 'transfer', id: resolvedSource.id });
    } else if (resolvedSource.kind === 'return') {
      const targetId = resolvedSource.parentId ?? resolvedSource.id;
      if (resolvedSource.parentKind === 'purchase') {
        setActiveModal({ kind: 'purchase', id: targetId });
      } else {
        setActiveModal({ kind: 'sale', id: targetId });
      }
    }
  }, [resolvedSource]);

  const footer = item ? (
    <div className="flex justify-end">
      <button type="button" className="btn-outline" onClick={handleClose}>
        {t('movements.details.close')}
      </button>
    </div>
  ) : undefined;

  const delta = item ? getMovementDelta(item) : 0;
  const hasNestedModal = activeModal !== null || adjustingLot !== null;

  const referenceContent: ReactNode =
    resolvedSource && resolvedSource.canOpen ? (
      <button
        type="button"
        onClick={handleOpenSource}
        aria-label={t('movements.details.openSourceAria', { label: resolvedSource.label })}
        className="inline-flex items-center gap-1 font-medium text-primary-700 hover:text-primary-800 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary-500 rounded"
        data-testid="movement-source-link"
      >
        <span>{resolvedSource.label}</span>
        <ArrowUpRight className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
      </button>
    ) : (
      resolvedSource?.label || item?.reference || '—'
    );

  return (
    <>
      <Drawer
        isOpen={!!item}
        onClose={handleClose}
        closeOnEsc={!hasNestedModal}
        closeOnBackdrop={!hasNestedModal}
        title={item?.productName ?? t('movements.details.title')}
        size="md"
        testId="inventory-movement-details-drawer"
        footer={footer}
      >
        {item && (
          <div className="space-y-5">
            <dl data-testid="inventory-movement-details-fields">
              <DetailField label={t('table.date')} value={formatDateTime(item.createdAt)} />
              <DetailField
                label={t('table.type')}
                value={
                  <Badge variant={movementBadgeTones[item.type] ?? 'neutral'}>
                    {t(`movements.types.${item.type}`)}
                  </Badge>
                }
              />
              <DetailField
                label={t('table.site')}
                value={item.siteName ?? t('movements.details.unattributedSite')}
              />
              <DetailField
                label={t('table.movement')}
                value={
                  <span className={cn('pv-mv', delta > 0 && 'up', delta < 0 && 'down')}>
                    {delta > 0 ? '+' : ''}
                    {formatNumber(delta)}
                  </span>
                }
              />
              <DetailField label={t('table.stockAfter')} value={formatNumber(item.newStock)} />
              <DetailField label={t('table.reference')} value={referenceContent} />
              <DetailField
                label={t('table.notes')}
                value={item.notes ? formatSystemNote(item.notes, t) : '—'}
              />
            </dl>

            {resolvedLots.length > 0 && (
              <section
                aria-label={t('movements.details.lotsTitle')}
                className="space-y-3"
                data-testid="movement-lots-section"
              >
                <h3 className="text-xs font-semibold uppercase tracking-wide text-secondary-500">
                  {t('movements.details.lotsTitle')}
                </h3>
                <div className="space-y-3">
                  {resolvedLots.map(lot => {
                    const carryingValue =
                      lot.carryingValueCents !== null
                        ? lot.carryingValueCents / 100
                        : lot.onHand * lot.unitCost;
                    return (
                      <div
                        key={lot.id}
                        className="rounded-xl border border-line bg-surface p-3 space-y-3"
                        data-testid={`movement-lot-card-${lot.id}`}
                      >
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-sm font-semibold text-secondary-900">
                            {t('movements.details.lotCode', { code: lot.lotNumber })}
                          </span>
                          {lot.canAdjustUnitCost && (
                            <button
                              type="button"
                              className="btn-outline btn-sm"
                              onClick={() =>
                                setAdjustingLot({
                                  id: lot.id,
                                  lotNumber: lot.lotNumber,
                                  onHand: lot.onHand,
                                  unitCost: lot.unitCost,
                                  carryingValueCents: lot.carryingValueCents,
                                })
                              }
                              data-testid={`adjust-lot-cost-${lot.id}`}
                            >
                              {t('movements.details.adjustUnitCost')}
                            </button>
                          )}
                        </div>

                        <dl className="grid grid-cols-3 gap-2 text-sm">
                          <div>
                            <dt className="text-xs text-secondary-500">
                              {t('movements.details.lotOnHand')}
                            </dt>
                            <dd className="font-medium text-secondary-900">
                              {formatNumber(lot.onHand)}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-xs text-secondary-500">
                              {t('movements.details.lotUnitCost')}
                            </dt>
                            <dd className="font-medium text-secondary-900">
                              {formatCurrency(lot.unitCost)}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-xs text-secondary-500">
                              {t('movements.details.lotCarryingValue')}
                            </dt>
                            <dd className="font-medium text-secondary-900">
                              {formatCurrency(carryingValue)}
                            </dd>
                          </div>
                        </dl>

                        {!lot.canAdjustUnitCost && lot.blockedReason && (
                          <p
                            className="rounded-lg border border-line bg-surface-2/60 px-2.5 py-2 text-xs text-secondary-600"
                            data-testid={`lot-blocked-reason-${lot.id}`}
                          >
                            {t(`movements.details.lotBlocked.${lot.blockedReason}`)}
                          </p>
                        )}
                      </div>
                    );
                  })}
                </div>
              </section>
            )}
          </div>
        )}
      </Drawer>

      {item && activeModal?.kind === 'sale' && (
        <Suspense fallback={null}>
          <LazySaleDetailsModal
            saleId={activeModal.id}
            isOpen
            onClose={() => setActiveModal(null)}
            onExchangeStarted={handleExchangeStarted}
          />
        </Suspense>
      )}

      {item && activeModal?.kind === 'purchase' && (
        <Suspense fallback={null}>
          <LazyPurchaseDetailsModal
            purchaseId={activeModal.id}
            isOpen
            onClose={() => setActiveModal(null)}
          />
        </Suspense>
      )}

      {item && activeModal?.kind === 'transfer' && (
        <Suspense fallback={null}>
          <LazyInventoryTransferDetailsModal
            transferId={activeModal.id}
            isOpen
            onClose={() => setActiveModal(null)}
          />
        </Suspense>
      )}

      {item && adjustingLot && (
        <Suspense fallback={null}>
          <LazyLotUnitCostAdjustmentModal
            key={`${adjustingLot.id}-${adjustingLot.unitCost}`}
            isOpen
            lot={adjustingLot}
            onClose={() => setAdjustingLot(null)}
          />
        </Suspense>
      )}
    </>
  );
}
